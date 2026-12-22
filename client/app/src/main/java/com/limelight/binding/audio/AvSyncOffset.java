package com.limelight.binding.audio;

/**
 * Bluetooth A/V-sync compensation: how far video presentation is delayed so it stays in step with
 * audio whose output route adds codec/link delay (Bluetooth A2DP/LE, typically far above wired).
 *
 * <p>The audio renderer recomputes the candidate offset on stream start and route change
 * ({@link AndroidAudioRenderer#refreshRoute}) from the routed device kind and the measured output
 * latency, and stores it here; the MediaCodec presentation seam
 * ({@code MediaCodecFramePresenter.releaseOutputFrame}) adds the <em>applied</em> offset to a shown
 * frame's SurfaceFlinger timestamp. The applied offset latches at the first presented (non-epoch-0)
 * frame and then holds for the rest of the stream: route updates before that frame still settle it,
 * but a mid-stream route change cannot re-time video (a 130&nbsp;ms&nbsp;&rarr;&nbsp;0 drop would release
 * frames out of order, a 0&nbsp;&rarr;&nbsp;130 rise would freeze it), and the next stream re-derives it
 * when setup/teardown clears the latch. It is 0 for wired routes and whenever no latency is measured,
 * which is every route today: aaudio_output.c answers 0 (unknown) because there is no AAudio latency
 * query with a published NDK prototype to call, so the seam is inert (timestamps unchanged) until a
 * target NDK declares one.
 *
 * <p>Not covered: the Vulkan and PyroWave presenters, which present on their own clocks outside the
 * MediaCodec seam, and the GlesUpscaler draw path when it is actively upscaling (its timestamp is
 * not the release timestamp). Those need their own clock-aware offsets, not a constant shift here.
 */
public final class AvSyncOffset {
    /** Tunable: wired output latency the existing pipeline already absorbs; only the excess delays video. */
    static final int WIRED_BASELINE_MS = 20;
    /** Tunable bound: never delay video by more than this, however large a latency a route reports. */
    static final int MAX_OFFSET_MS = 350;

    private static volatile int currentOffsetMs;
    // The offset the presentation seam actually applies: latched from currentOffsetMs by the first
    // presented frame of a stream, held until clearAvOffset() (stream setup/teardown), so a
    // mid-stream route change never re-times shown frames.
    private static volatile int latchedOffsetMs;
    private static volatile boolean offsetLatched;

    private AvSyncOffset() {
    }

    /** clamp(measured - baseline, 0, max) for Bluetooth routes; 0 when not Bluetooth or unmeasured. */
    public static int avOffsetMsForRoute(boolean isBluetooth, int measuredLatencyMs) {
        if (!isBluetooth || measuredLatencyMs <= 0) return 0;
        int offset = measuredLatencyMs - WIRED_BASELINE_MS;
        if (offset <= 0) return 0;
        return Math.min(offset, MAX_OFFSET_MS);
    }

    /**
     * Replaces the current candidate offset with the one for this route/latency and returns it.
     * Once a frame has latched the applied offset this no longer changes what is applied, only
     * what the next stream (after {@link #clearAvOffset()}) will latch.
     */
    public static int updateAvOffset(boolean isBluetooth, int measuredLatencyMs) {
        int offset = avOffsetMsForRoute(isBluetooth, measuredLatencyMs);
        currentOffsetMs = offset;
        return offset;
    }

    public static int currentOffsetMs() {
        return currentOffsetMs;
    }

    /**
     * The offset the presentation seam applies now: the latched one once a frame has been
     * presented, otherwise the current candidate (which route resolution can still settle).
     * Presentation goes through {@link #shiftedPresentationNs(long)}, which is what latches.
     */
    public static int appliedOffsetMs() {
        return offsetLatched ? latchedOffsetMs : currentOffsetMs;
    }

    /** Drops any offset and the latch, e.g. at stream setup/teardown, so a stale Bluetooth delay cannot leak sessions. */
    public static synchronized void clearAvOffset() {
        currentOffsetMs = 0;
        latchedOffsetMs = 0;
        offsetLatched = false;
    }

    /**
     * The applied offset applied to a shown frame's presentation timestamp. The first non-epoch-0
     * timestamp latches the then-current offset for the rest of the stream; later route updates
     * change only the candidate, never what shown frames get, until {@link #clearAvOffset()}.
     */
    public static long shiftedPresentationNs(long presentationTimeNs) {
        if (presentationTimeNs == 0L) return presentationTimeNs;
        int offset;
        if (offsetLatched) {
            offset = latchedOffsetMs;
        } else {
            synchronized (AvSyncOffset.class) {
                if (!offsetLatched) {
                    latchedOffsetMs = currentOffsetMs;
                    offsetLatched = true;
                }
                offset = latchedOffsetMs;
            }
        }
        return shiftedPresentationNs(presentationTimeNs, offset);
    }

    /**
     * presentationTimeNs plus offsetMs, unchanged when the offset is 0. An epoch-0 timestamp (0)
     * is never shifted: passing a small positive value instead would stamp near-epoch-0 and break
     * the Qualcomm C2 fallback that releases such frames without a timestamp.
     */
    static long shiftedPresentationNs(long presentationTimeNs, int offsetMs) {
        if (presentationTimeNs == 0L || offsetMs <= 0) return presentationTimeNs;
        return presentationTimeNs + offsetMs * 1_000_000L;
    }
}
