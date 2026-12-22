package com.limelight.binding.video;

import android.app.Application;
import android.media.MediaCodec;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;

/** Unit tests for the opt-in Fast V-Sync cooperative pacing loop ({@link NanoPacer}). */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class)
public class NanoPacerTest {
    private static final long FRAME_60_NS = 16_666_666L;

    private static NanoPacer newDeterministicPacer(long[] clockNs) {
        return new NanoPacer(() -> {
            long now = clockNs[0];
            clockNs[0] += 1_000L;
            return now;
        }, nanos -> clockNs[0] += nanos);
    }

    private static void lockAt60(NanoPacer pacer, long[] clockNs) {
        for (int i = 0; i < 7; i++) {
            pacer.updatePacingModeAt(true, 60f, 59.94f, clockNs[0]);
            clockNs[0] += FRAME_60_NS;
        }
        assertTrue(pacer.isOneToOne());
    }

    @Test
    public void disabledOrMismatchedPacingStaysInactive() {
        long[] clockNs = {1_000_000_000L};
        NanoPacer pacer = newDeterministicPacer(clockNs);
        pacer.updatePacingMode(false, 60f, 60f);
        assertFalse(pacer.isOneToOne());
        pacer.updatePacingMode(true, 60f, 0f);
        assertFalse(pacer.isOneToOne());

        // Real refresh mismatch (60 fps stream on 120 Hz display) must not lock as 1:1.
        for (int i = 0; i < 12; i++) {
            pacer.updatePacingModeAt(true, 60f, 120f, clockNs[0]);
            clockNs[0] += FRAME_60_NS;
        }
        assertFalse(pacer.isOneToOne());

        // Matching fractional cadence (60 fps on 59.94 Hz) locks deterministically.
        lockAt60(pacer, clockNs);
        pacer.reset();
        assertFalse(pacer.isOneToOne());
    }

    @Test
    public void preservesFractionalNegotiatedPeriodAt5994Hz() {
        long[] clockNs = {1_000_000_000L};
        NanoPacer pacer = newDeterministicPacer(clockNs);
        long fractionalPeriod = Math.round(1_000_000_000d / 59.94d);
        for (int i = 0; i < 7; i++) {
            pacer.updatePacingModeAt(true, 59.94f, 59.94f, clockNs[0]);
            clockNs[0] += fractionalPeriod;
        }
        assertTrue(pacer.isOneToOne());
        assertEquals(fractionalPeriod, pacer.intervalNs());
    }

    @Test
    public void stopsPromptlyAndResetsDeadlineWhenInterrupted() {
        long[] clockNs = {1_000_000_000L};
        NanoPacer pacer = newDeterministicPacer(clockNs);
        lockAt60(pacer, clockNs);
        // Back clock up slightly before the deadline so an un-interrupted wait would hold.
        clockNs[0] -= FRAME_60_NS;
        long startNs = clockNs[0];

        NanoPacer.LatestOutput latest = new NanoPacer.LatestOutput();
        latest.index = 7;
        latest.ptsUs = 1_000_000L;
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        AtomicInteger calls = new AtomicInteger();
        List<Integer> dropped = new ArrayList<>();
        int extra = pacer.waitAndDrainLatest(info, latest, new NanoPacer.OutputCallbacks() {
            @Override public int nextOutputIndex(MediaCodec.BufferInfo out, int timeoutUs) {
                calls.incrementAndGet();
                return -1;
            }
            @Override public void releaseOutputBuffer(int index, boolean render) {
                if (!render) dropped.add(index);
            }
            @Override public void onDequeued(long presentationTimeUs, long dequeueNs) { }
            @Override public boolean shouldStop() { return true; }
        });
        assertEquals(0, extra);
        assertEquals(0, calls.get());
        assertFalse(latest.paced);
        assertTrue(dropped.isEmpty());

        // Next frame reanchors from now (+1 frame) instead of keeping the old deadline (~2 frames away).
        latest.ptsUs = 1_016_667L;
        pacer.waitAndDrainLatest(info, latest, new NanoPacer.OutputCallbacks() {
            @Override public int nextOutputIndex(MediaCodec.BufferInfo out, int timeoutUs) { return -1; }
            @Override public void releaseOutputBuffer(int index, boolean render) { }
            @Override public void onDequeued(long presentationTimeUs, long dequeueNs) { }
        });
        assertTrue(latest.paced);
        long waitedNs = clockNs[0] - startNs;
        assertTrue("expected ~1 frame wait after reanchor, got " + waitedNs,
                waitedNs <= FRAME_60_NS + 1_000_000L);
    }

    @Test
    public void replacementBuffersPreserveSuppliedBufferInfoPtsAndFlags() {
        long[] clockNs = {1_000_000_000L};
        NanoPacer pacer = newDeterministicPacer(clockNs);
        lockAt60(pacer, clockNs);
        clockNs[0] -= FRAME_60_NS;

        NanoPacer.LatestOutput latest = new NanoPacer.LatestOutput();
        latest.index = 1;
        latest.ptsUs = 1_000_000L;
        latest.flags = 0;
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        info.presentationTimeUs = 1_000_000L;
        info.flags = 0;

        List<Integer> dropped = new ArrayList<>();
        List<Long> dequeuedPts = new ArrayList<>();
        AtomicInteger polls = new AtomicInteger();
        int extra = pacer.waitAndDrainLatest(info, latest, new NanoPacer.OutputCallbacks() {
            @Override public int nextOutputIndex(MediaCodec.BufferInfo out, int timeoutUs) {
                int p = polls.getAndIncrement();
                if (p == 0) {
                    out.presentationTimeUs = 1_016_667L;
                    out.flags = MediaCodec.BUFFER_FLAG_KEY_FRAME;
                    return 2;
                }
                if (p == 1) {
                    out.presentationTimeUs = 1_033_333L;
                    out.flags = MediaCodec.BUFFER_FLAG_PARTIAL_FRAME;
                    return 3;
                }
                return -1;
            }
            @Override public void releaseOutputBuffer(int index, boolean render) {
                assertFalse(render);
                dropped.add(index);
            }
            @Override public void onDequeued(long presentationTimeUs, long dequeueNs) {
                dequeuedPts.add(presentationTimeUs);
            }
        });

        assertEquals(2, extra);
        assertEquals(List.of(1, 2), dropped);
        assertEquals(List.of(1_016_667L, 1_033_333L), dequeuedPts);
        assertEquals(3, latest.index);
        assertEquals(1_033_333L, latest.ptsUs);
        assertEquals(MediaCodec.BUFFER_FLAG_PARTIAL_FRAME, latest.flags);
        assertFalse(latest.formatChanged);
        assertTrue(latest.paced);
    }

    @Test
    public void formatChangedSentinelStopsDrainingAndMarksUnpaced() {
        long[] clockNs = {1_000_000_000L};
        NanoPacer pacer = newDeterministicPacer(clockNs);
        lockAt60(pacer, clockNs);
        clockNs[0] -= FRAME_60_NS;
        long startNs = clockNs[0];

        NanoPacer.LatestOutput latest = new NanoPacer.LatestOutput();
        latest.index = 5;
        latest.ptsUs = 2_000_000L;
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        AtomicInteger polls = new AtomicInteger();
        List<Integer> dropped = new ArrayList<>();

        int extra = pacer.waitAndDrainLatest(info, latest, new NanoPacer.OutputCallbacks() {
            @Override public int nextOutputIndex(MediaCodec.BufferInfo out, int timeoutUs) {
                int p = polls.getAndIncrement();
                if (p == 0) {
                    return MediaCodec.INFO_OUTPUT_FORMAT_CHANGED;
                }
                out.presentationTimeUs = 2_016_667L;
                return 6;
            }
            @Override public void releaseOutputBuffer(int index, boolean render) {
                dropped.add(index);
            }
            @Override public void onDequeued(long presentationTimeUs, long dequeueNs) { }
        });

        assertEquals(0, extra);
        assertEquals(1, polls.get());
        assertTrue(latest.formatChanged);
        assertFalse(latest.paced);
        assertEquals(5, latest.index);
        assertTrue(dropped.isEmpty());

        // Deadline must be reanchored, not advanced past the aborted wait.
        latest.ptsUs = 2_016_667L;
        pacer.waitAndDrainLatest(info, latest, new NanoPacer.OutputCallbacks() {
            @Override public int nextOutputIndex(MediaCodec.BufferInfo out, int timeoutUs) { return -1; }
            @Override public void releaseOutputBuffer(int index, boolean render) { }
            @Override public void onDequeued(long presentationTimeUs, long dequeueNs) { }
        });
        assertTrue(latest.paced);
        assertTrue((clockNs[0] - startNs) <= FRAME_60_NS + 1_000_000L);
    }

    @Test
    public void releaseAndCallbackFailuresPropagateForRecovery() {
        long[] clockNs = {1_000_000_000L};
        NanoPacer pacer = newDeterministicPacer(clockNs);
        lockAt60(pacer, clockNs);
        clockNs[0] -= FRAME_60_NS;

        NanoPacer.LatestOutput latest = new NanoPacer.LatestOutput();
        latest.index = 10;
        latest.ptsUs = 3_000_000L;
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();

        assertThrows(IllegalStateException.class, () ->
                pacer.waitAndDrainLatest(info, latest, new NanoPacer.OutputCallbacks() {
                    @Override public int nextOutputIndex(MediaCodec.BufferInfo out, int timeoutUs) {
                        out.presentationTimeUs = 3_016_667L;
                        return 11;
                    }
                    @Override public void releaseOutputBuffer(int index, boolean render) {
                        throw new IllegalStateException("codec failed");
                    }
                    @Override public void onDequeued(long presentationTimeUs, long dequeueNs) { }
                }));
        // Old buffer index stays intact when release fails before replacement.
        assertEquals(10, latest.index);

        assertThrows(IllegalStateException.class, () ->
                pacer.waitAndDrainLatest(info, latest, new NanoPacer.OutputCallbacks() {
                    @Override public int nextOutputIndex(MediaCodec.BufferInfo out, int timeoutUs) {
                        out.presentationTimeUs = 3_016_667L;
                        return 12;
                    }
                    @Override public void releaseOutputBuffer(int index, boolean render) { }
                    @Override public void onDequeued(long presentationTimeUs, long dequeueNs) {
                        throw new IllegalStateException("bookkeeping failed");
                    }
                }));
    }

    @Test
    public void drainCountAndElapsedTimeEnforceCallerBudget() {
        long[] clockNs = {1_000_000_000L};
        NanoPacer pacer = newDeterministicPacer(clockNs);
        lockAt60(pacer, clockNs);
        clockNs[0] -= FRAME_60_NS;

        NanoPacer.LatestOutput latest = new NanoPacer.LatestOutput();
        latest.index = 0;
        latest.ptsUs = 4_000_000L;
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        AtomicInteger nextIndex = new AtomicInteger(1);
        AtomicInteger polls = new AtomicInteger();

        // Caller passes remaining count budget of 10 (e.g., 54 already drained earlier in the turn).
        int extra = pacer.waitAndDrainLatest(info, latest, new NanoPacer.OutputCallbacks() {
            @Override public int nextOutputIndex(MediaCodec.BufferInfo out, int timeoutUs) {
                polls.incrementAndGet();
                int idx = nextIndex.getAndIncrement();
                out.presentationTimeUs = 4_000_000L + idx * 16_667L;
                return idx;
            }
            @Override public void releaseOutputBuffer(int index, boolean render) { }
            @Override public void onDequeued(long presentationTimeUs, long dequeueNs) { }
        }, 10, FRAME_60_NS * 2L);

        assertEquals(10, extra);
        assertEquals(10, polls.get());
        assertEquals(10, latest.index);
        assertTrue(latest.paced);

        // Elapsed time reaching maxWaitNs stops inner drain loop even before maxDrain is reached.
        long[] clock2 = {2_000_000_000L};
        NanoPacer pacer2 = newDeterministicPacer(clock2);
        lockAt60(pacer2, clock2);
        clock2[0] -= FRAME_60_NS;
        AtomicInteger polls2 = new AtomicInteger();
        int extra2 = pacer2.waitAndDrainLatest(info, latest, new NanoPacer.OutputCallbacks() {
            @Override public int nextOutputIndex(MediaCodec.BufferInfo out, int timeoutUs) {
                int p = polls2.incrementAndGet();
                clock2[0] += 5_000_000L; // 5 ms per poll -> exceeds 10 ms budget on 2nd poll
                out.presentationTimeUs = 5_000_000L + p * 16_667L;
                return 20 + p;
            }
            @Override public void releaseOutputBuffer(int index, boolean render) { }
            @Override public void onDequeued(long presentationTimeUs, long dequeueNs) { }
        }, 64, 10_000_000L);

        assertEquals(2, extra2);
        assertEquals(2, polls2.get());
    }
}
