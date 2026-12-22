package com.limelight.binding.video;

import org.junit.Test;

import static org.junit.Assert.*;

public class VsyncTimelineTest {
    private static final long SIXTY = 16_666_667;

    @Test public void onlyNearRateOutputsWithLiveDeadlinesCanBuildUpConflicts() {
        long period = 8_333_333;
        for (long frame : new long[] {period, 8_341_675, 8_500_000, 2 * period}) {
            VsyncTimeline.LatchConflicts watch = new VsyncTimeline.LatchConflicts();
            for (int k = 0; k < 120; k++) {
                long anchor = 1_000_000_000L + k * period;
                long release = anchor + 6_000_000L - (k % 2 == 0 ? 100_000 : 800_000);
                long lead = watch.recoveryLeadNs(release, anchor, period, period - 6_000_000L, frame);
                assertEquals(k >= 33 && frame <= 8_341_675, lead > 0);
            }
            // An obsolete callback or a missing deadline cancels the history.
            long anchor = 1_000_000_000L + 120 * period;
            assertEquals(0, watch.recoveryLeadNs(anchor + 6_000_000, anchor - 3 * period, period, 2_000_000, frame));
            assertEquals(0, watch.recoveryLeadNs(anchor + period, anchor, period, 0, frame));
            assertEquals(0, watch.recoveryLeadNs(anchor + period + 1, 0, period, 2_000_000, frame));
        }
    }

    private static long release120Hz(VsyncTimeline.LatchConflicts watch, int index, boolean late) {
        long period = 8_333_333L;
        long sync = 1_000_000_000L + index * period;
        // A late output followed by an early one targets the same refresh.
        long ready = sync + period - (late ? 100_000 : 700_000);
        return watch.recoveryLeadNs(ready, sync, period, period, period);
    }

    @Test public void shortBurstsAndSparseCrossingsStayImmediateAt120Hz() {
        // Swipes straddle the deadline at full frame rate. Even a burst with eight
        // collisions should stay immediate if the rest of the stream is healthy.
        for (int burst : new int[] {4, 16, 32}) {
            VsyncTimeline.LatchConflicts watch = new VsyncTimeline.LatchConflicts();
            for (int i = 0; i < 600; i++) {
                int frame = i % 120;
                // Include one isolated crossing after the burst, before the
                // 250 ms quiet timeout for a stream already in recovery.
                boolean late = (frame < burst && frame % 2 == 0) || frame == burst + 20;
                assertEquals("burst " + burst + ", frame " + i, 0,
                        release120Hz(watch, i, late));
            }
        }

        VsyncTimeline.LatchConflicts watch = new VsyncTimeline.LatchConflicts();
        for (int i = 0; i < 600; i++) {
            assertEquals("infrequent crossings at frame " + i, 0, release120Hz(watch, i, i % 10 == 0));
        }
    }

    @Test public void aPauseOrQuietPeriodRequiresFreshEvidenceBeforeHoldingAgain() {
        for (boolean pause : new boolean[] {true, false}) {
            VsyncTimeline.LatchConflicts watch = new VsyncTimeline.LatchConflicts();
            for (int i = 0; i < 40; i++) {
                assertEquals(i >= 33, release120Hz(watch, i, i % 2 == 0) > 0);
            }
            if (!pause) {
                for (int i = 40; i < 72; i++) release120Hz(watch, i, false);
            }
            int restart = pause ? 44 : 72;
            for (int i = 0; i < 40; i++) {
                assertEquals("restart frame " + i, i >= 33, release120Hz(watch, restart + i, i % 2 == 0) > 0);
            }
        }
    }

    @Test public void occasionalCrossingsCannotProlongRecoveryIndefinitely() {
        VsyncTimeline.LatchConflicts watch = new VsyncTimeline.LatchConflicts();
        for (int i = 0; i < 300; i++) {
            // Enough conflicts to start, then one every 20 frames. Each is within
            // the quiet timeout, but too few remain to keep recovery active.
            boolean late = i < 40 ? i % 2 == 0 : i % 20 == 0;
            assertEquals("frame " + i, i >= 33 && i < 105, release120Hz(watch, i, late) > 0);
        }
    }

    @Test public void cleanFramesIsolatedHitchesAndDecoderDrainsStayImmediate() {
        long period = 10_000_000L;
        VsyncTimeline.LatchConflicts watch = new VsyncTimeline.LatchConflicts();
        for (int i = 0; i < 300; i++) {
            // An occasional late keyframe crosses the latch once a second.
            long sync = 1_000_000_000L + i * period;
            long release = sync + (i % 100 == 0 ? 7_900_000L : 7_000_000L);
            assertEquals(0, watch.recoveryLeadNs(release, sync, period, 2_000_000, period));
        }
        // Two buffers handed off together are catch-up, not a phase crossing.
        for (int i = 0; i < 100; i++) {
            long sync = 5_000_000_000L + 2 * i * period;
            assertEquals(0, watch.recoveryLeadNs(sync + 2_000_000, sync, period, 2_000_000, period));
            assertEquals(0, watch.recoveryLeadNs(sync + 3_000_000, sync, period, 2_000_000, period));
        }
    }

    @Test public void theAnchorIsTheLatestVsyncNotAfterTheFrameTime() {
        long frame = 1_000_000_000L;
        // Presented two refreshes and a bit after the callback's frame time.
        long present = frame + 2 * SIXTY + 3_000_000;
        long anchor = VsyncTimeline.anchorNs(present, frame, SIXTY);
        assertTrue(anchor <= frame);
        assertTrue(frame - anchor < SIXTY);
        assertEquals(0, (present - anchor) % SIXTY);
        // A presentation time on the frame time is that vsync.
        assertEquals(frame, VsyncTimeline.anchorNs(frame + 3 * SIXTY, frame, SIXTY));
        assertEquals(frame, VsyncTimeline.anchorNs(frame, frame, SIXTY));
    }

    @Test public void anImpossibleTimelineHasNoAnchor() {
        assertEquals(0, VsyncTimeline.anchorNs(5_000, 10_000, SIXTY));
        assertEquals(0, VsyncTimeline.anchorNs(50_000_000, 10_000, 0));
        assertEquals(0, VsyncTimeline.anchorNs(0, 10_000, SIXTY));
    }

    @Test public void theLeadIsThePresentationTimeLessTheDeadline() {
        long present = 2_000_000_000L;
        assertEquals(10_600_000, VsyncTimeline.deadlineLeadNs(present, present - 10_600_000, SIXTY));
        assertEquals(0, VsyncTimeline.deadlineLeadNs(present, present, SIXTY));
        // A deadline after the presentation time, or many refreshes before it, is rejected.
        assertEquals(-1, VsyncTimeline.deadlineLeadNs(present, present + 1, SIXTY));
        assertEquals(-1, VsyncTimeline.deadlineLeadNs(present, present - 4 * SIXTY, SIXTY));
        assertEquals(-1, VsyncTimeline.deadlineLeadNs(present, 0, SIXTY));
    }

    @Test public void onlyAChangedLeadIsLoggedAgain() {
        assertTrue(VsyncTimeline.worthLogging(-1, 10_000_000));
        assertFalse(VsyncTimeline.worthLogging(10_000_000, 10_400_000));
        assertTrue(VsyncTimeline.worthLogging(10_000_000, 11_000_000));
    }
}
