package com.limelight.binding.video;

import android.media.MediaCodec;

import com.limelight.LimeLog;

import java.util.concurrent.locks.LockSupport;

/**
 * Cooperative 1:1 frame pacing loop used when the opt-in Fast V-Sync compatibility setting is
 * enabled: locks when stream FPS matches display refresh, sleeps in short {@link LockSupport}
 * slices instead of waiting on {@code Choreographer}, and keeps draining newer decoded outputs
 * during the wait so stale frames are dropped immediately. Allocation-free on the hot path.
 *
 * <p>Ported from derflacco's fork of Moonlight Android (branch {@code Artemide_Experimental_Async},
 * GPL-3.0), {@code app/src/main/java/com/limelight/binding/video/NanoPacer.java}, commit
 * {@code 6796bc6c696520b7ef5124ba605418de50dbdfa3}. Modified for Rubylight/Nightjar
 * (https://github.com/RamazanKara/Rubylight, GPL-3.0-only) on 2026-12-21: added
 * {@link OutputCallbacks#shouldStop()}, forwarded caller {@link MediaCodec.BufferInfo} directly,
 * propagated synchronous {@link MediaCodec#INFO_OUTPUT_FORMAT_CHANGED} sentinels, enforced strict
 * 1:1 refresh matching, bounded drain count/wait/spin, cached common refresh rates, and propagated
 * codec release/callback failures to renderer recovery.
 */
public final class NanoPacer {
    private static final float[] COMMON_RATES = {24f, 30f, 48f, 50f, 60f, 72f, 90f, 100f, 120f, 144f, 165f, 240f};
    private static final long SPIN_MAX_NS = 100_000L;
    private static final long MAX_PARK_SLICE_NS = 2_000_000L;
    private static final float RATE_MATCH_TOLERANCE_HZ = 0.25f;
    private static final int PACE_STABILITY_THRESHOLD = 6;
    private static final float TOLERANCE_PERCENT = 0.15f;
    private static final float EMA_ALPHA = 0.2f;
    private static final float SLIP_CORRECTION_ALPHA = 0.05f;
    private static final long PTS_JUMP_US = 500_000L;

    private final java.util.function.LongSupplier nanoClock;
    private final java.util.function.LongConsumer parker;
    private final Object lock = new Object();

    public NanoPacer() {
        this(null, null);
    }

    NanoPacer(java.util.function.LongSupplier nanoClock, java.util.function.LongConsumer parker) {
        this.nanoClock = nanoClock;
        this.parker = parker;
    }

    private long nowNs() {
        return nanoClock != null ? nanoClock.getAsLong() : System.nanoTime();
    }

    private void parkNanos(long nanos) {
        if (parker != null) {
            parker.accept(nanos);
        } else {
            LockSupport.parkNanos(nanos);
        }
    }

    private volatile boolean oneToOne;
    private volatile long intervalNs;
    private volatile long nextDeadlineNs;

    private long lastFrameTimeNs;
    private long emaIntervalNs;
    private int stableCounter;
    private int unstableCounter;
    private long lastEvaluationNs;

    private long ptsBaseUs = Long.MIN_VALUE;
    private long monoBaseNs;
    private long lastPtsUs = Long.MIN_VALUE;
    private long slipNs;

    /** Callbacks invoked by {@link #waitAndDrainLatest} on the renderer thread. */
    public interface OutputCallbacks {
        int nextOutputIndex(MediaCodec.BufferInfo info, int timeoutUs);
        void releaseOutputBuffer(int index, boolean render);
        void onDequeued(long presentationTimeUs, long dequeueNs);
        default boolean shouldStop() { return false; }
    }

    /** Reusable holder to avoid per-frame allocations on the pacing hot path. */
    public static final class LatestOutput {
        public int index = -1;
        public long ptsUs;
        public int flags;
        public long dequeueNs;
        public boolean formatChanged;
        public boolean paced;
    }

    /** Clears all pacing lock and PTS-mapping state. */
    public void reset() {
        synchronized (lock) {
            oneToOne = false;
            intervalNs = 0L;
            nextDeadlineNs = 0L;
            lastFrameTimeNs = 0L;
            emaIntervalNs = 0L;
            stableCounter = 0;
            unstableCounter = 0;
            lastEvaluationNs = 0L;
            ptsBaseUs = Long.MIN_VALUE;
            monoBaseNs = 0L;
            lastPtsUs = Long.MIN_VALUE;
            slipNs = 0L;
        }
    }

    /**
     * Whether {@code streamTargetFps} and {@code refreshRateHz} represent a valid 1:1 cadence
     * (after snapping common broadcast rates such as 59.94 -> 60 Hz).
     */
    public static boolean matchesOneToOneRate(float streamTargetFps, float refreshRateHz) {
        if (!(refreshRateHz > 1f && refreshRateHz < 1000f)
                || !(streamTargetFps > 1f && streamTargetFps < 1000f)) {
            return false;
        }
        return Math.abs(snapRefreshRateHz(refreshRateHz) - snapRefreshRateHz(streamTargetFps))
                <= RATE_MATCH_TOLERANCE_HZ;
    }

    /** Evaluates whether the stream is currently running steadily at a 1:1 display cadence. */
    public void updatePacingMode(boolean fastVsyncEnabled, float streamTargetFps, float refreshRateHz) {
        updatePacingModeAt(fastVsyncEnabled, streamTargetFps, refreshRateHz, nowNs());
    }

    void updatePacingModeAt(boolean fastVsyncEnabled, float streamTargetFps, float refreshRateHz, long nowNs) {
        synchronized (lock) {
            if (!fastVsyncEnabled || !matchesOneToOneRate(streamTargetFps, refreshRateHz)) {
                reset();
                return;
            }
            float rr = snapRefreshRateHz(refreshRateHz);
            // Use snapped rates for 1:1 eligibility, then pace at the exact negotiated fractional rate.
            float targetHz = streamTargetFps;
            long targetIntervalNs = Math.round(1_000_000_000d / targetHz);
            boolean highHz = targetHz >= 90f;
            int stabilityThreshold = highHz ? 8 : PACE_STABILITY_THRESHOLD;
            int disableThreshold = highHz ? (stabilityThreshold + 4) : (PACE_STABILITY_THRESHOLD + 2);
            float tolerancePercent = highHz ? 0.10f : TOLERANCE_PERCENT;

            if (oneToOne && intervalNs != targetIntervalNs) {
                intervalNs = targetIntervalNs;
                nextDeadlineNs = nowNs + targetIntervalNs;
                LimeLog.info("NanoPacer: pacing retarget (" + String.format(java.util.Locale.US, "%.2f", targetHz)
                        + " fps, rr=" + rr + ", stream=" + streamTargetFps + ")");
            }

            if (lastEvaluationNs != 0L && (nowNs - lastEvaluationNs) < (targetIntervalNs >> 1)) {
                return;
            }
            lastEvaluationNs = nowNs;

            if (lastFrameTimeNs == 0L) {
                lastFrameTimeNs = nowNs;
                emaIntervalNs = targetIntervalNs;
                return;
            }

            long intervalSampleNs = nowNs - lastFrameTimeNs;
            lastFrameTimeNs = nowNs;
            if (intervalSampleNs > targetIntervalNs * 2L) {
                return;
            }

            emaIntervalNs += (long) (EMA_ALPHA * (intervalSampleNs - emaIntervalNs));
            long toleranceNs = (long) (targetIntervalNs * tolerancePercent);
            boolean matching = Math.abs(emaIntervalNs - targetIntervalNs) <= toleranceNs;
            if (matching) {
                if (stableCounter < stabilityThreshold) stableCounter++;
                unstableCounter = 0;
            } else {
                if (unstableCounter < disableThreshold) unstableCounter++;
                stableCounter = 0;
            }

            if (!oneToOne && stableCounter >= stabilityThreshold) {
                oneToOne = true;
                stableCounter = 0;
                intervalNs = targetIntervalNs;
                nextDeadlineNs = nowNs + targetIntervalNs;
                ptsBaseUs = Long.MIN_VALUE;
                monoBaseNs = 0L;
                lastPtsUs = Long.MIN_VALUE;
                slipNs = 0L;
                LimeLog.info("NanoPacer: 1:1 pacing enabled (" + String.format(java.util.Locale.US, "%.2f", targetHz)
                        + " fps, rr=" + rr + ", stream=" + streamTargetFps + ")");
            } else if (oneToOne && unstableCounter >= disableThreshold) {
                oneToOne = false;
                unstableCounter = 0;
                intervalNs = 0L;
                nextDeadlineNs = 0L;
                ptsBaseUs = Long.MIN_VALUE;
                monoBaseNs = 0L;
                lastPtsUs = Long.MIN_VALUE;
                slipNs = 0L;
                LimeLog.info("NanoPacer: 1:1 pacing disabled");
            }
        }
    }

    /**
     * Waits cooperatively until {@code latest}'s target presentation time while non-blockingly
     * draining and dropping stale decoded outputs so the decoder never backs up.
     *
     * @return number of extra newer outputs drained (and older ones dropped) while waiting
     */
    public int waitAndDrainLatest(MediaCodec.BufferInfo info, LatestOutput latest, OutputCallbacks cb) {
        if (info == null || latest == null || cb == null) {
            return 0;
        }
        latest.formatChanged = false;
        latest.paced = false;
        long framePeriodNs = intervalNs;
        if (!oneToOne || framePeriodNs <= 0L) {
            return 0;
        }
        return waitAndDrainLatest(info, latest, cb, FramePacingPolicy.MAX_OUTPUT_DRAIN, framePeriodNs * 2L);
    }

    /**
     * As above, enforcing the caller's remaining drain-count and wall-time budgets for this turn.
     */
    public int waitAndDrainLatest(MediaCodec.BufferInfo info, LatestOutput latest, OutputCallbacks cb,
                                  int maxDrain, long maxTotalWaitNs) {
        if (info == null || latest == null || cb == null) {
            return 0;
        }
        latest.formatChanged = false;
        latest.paced = false;
        long framePeriodNs = intervalNs;
        if (!oneToOne || framePeriodNs <= 0L || maxDrain <= 0 || maxTotalWaitNs <= 0L) {
            return 0;
        }

        int drainedExtra = 0;
        long startNs = nowNs();
        long maxWaitNs = startNs + Math.min(framePeriodNs * 2L, maxTotalWaitNs);
        long targetNs = computeTargetNs(latest.ptsUs, framePeriodNs);
        if (targetNs > maxWaitNs) {
            targetNs = maxWaitNs;
        }
        boolean interrupted = false;
        for (;;) {
            if (!oneToOne || cb.shouldStop()) {
                interrupted = true;
                break;
            }
            long nowNs = nowNs();
            long remainingNs = targetNs - nowNs;
            if (remainingNs <= 0L || nowNs >= maxWaitNs) {
                break;
            }

            boolean gotNew = false;
            while (!cb.shouldStop() && drainedExtra < maxDrain && nowNs() < maxWaitNs) {
                int outIndex = cb.nextOutputIndex(info, 0);
                if (outIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    latest.formatChanged = true;
                    interrupted = true;
                    break;
                }
                if (outIndex < 0) {
                    break;
                }
                long dqNs = nowNs();
                int oldIndex = latest.index;
                if (oldIndex >= 0) {
                    cb.releaseOutputBuffer(oldIndex, false);
                }
                drainedExtra++;
                latest.index = outIndex;
                latest.ptsUs = info.presentationTimeUs;
                latest.flags = info.flags;
                latest.dequeueNs = dqNs;
                cb.onDequeued(latest.ptsUs, dqNs);
                gotNew = true;
            }
            if (latest.formatChanged || cb.shouldStop()) {
                interrupted = true;
                break;
            }
            if (gotNew) {
                targetNs = computeTargetNs(latest.ptsUs, framePeriodNs);
                if (targetNs > maxWaitNs) {
                    targetNs = maxWaitNs;
                }
                continue;
            }

            if (remainingNs > SPIN_MAX_NS) {
                long sliceNs = Math.min(remainingNs - SPIN_MAX_NS, MAX_PARK_SLICE_NS);
                if (sliceNs > 0L) parkNanos(sliceNs);
            } else {
                long spinDeadlineNs = Math.min(targetNs, maxWaitNs);
                while (!cb.shouldStop() && nowNs() < spinDeadlineNs) {
                    // Final fine spin up to SPIN_MAX_NS.
                }
                if (cb.shouldStop()) {
                    interrupted = true;
                }
                break;
            }
        }

        synchronized (lock) {
            if (interrupted) {
                // Reanchor on the next frame instead of advancing the deadline past an aborted wait.
                nextDeadlineNs = 0L;
                ptsBaseUs = Long.MIN_VALUE;
                lastPtsUs = Long.MIN_VALUE;
                slipNs = 0L;
            } else {
                nextDeadlineNs = targetNs + framePeriodNs;
            }
        }
        latest.paced = !interrupted;
        return drainedExtra;
    }

    private long computeTargetNs(long presentationTimeUs, long framePeriodNs) {
        long nowNs = nowNs();
        synchronized (lock) {
            if (ptsBaseUs == Long.MIN_VALUE || lastPtsUs == Long.MIN_VALUE
                    || presentationTimeUs < lastPtsUs || (presentationTimeUs - lastPtsUs) > PTS_JUMP_US) {
                ptsBaseUs = presentationTimeUs;
                monoBaseNs = nowNs;
                lastPtsUs = presentationTimeUs;
                slipNs = 0L;
                if (nextDeadlineNs == 0L) {
                    nextDeadlineNs = nowNs + framePeriodNs;
                }
                return nextDeadlineNs;
            }

            lastPtsUs = presentationTimeUs;
            long idealNs = monoBaseNs + (presentationTimeUs - ptsBaseUs) * 1000L;
            long errorNs = idealNs - nowNs;
            slipNs += (long) (SLIP_CORRECTION_ALPHA * (errorNs - slipNs));
            if (slipNs > framePeriodNs) slipNs = framePeriodNs;
            else if (slipNs < -framePeriodNs) slipNs = -framePeriodNs;

            long targetNs = idealNs - slipNs;
            if (nextDeadlineNs != 0L && nextDeadlineNs > targetNs) {
                targetNs = nextDeadlineNs;
            }
            if ((targetNs - nowNs) <= -framePeriodNs) {
                targetNs = nowNs + framePeriodNs;
            }
            return targetNs;
        }
    }

    private static float snapRefreshRateHz(float rr) {
        for (float c : COMMON_RATES) {
            if (Math.abs(rr - c) <= 0.20f) return c;
            if (Math.abs(rr - (c * (1000f / 1001f))) <= 0.20f) return c;
        }
        return rr;
    }

    boolean isOneToOne() {
        return oneToOne;
    }

    long intervalNs() {
        return intervalNs;
    }
}
