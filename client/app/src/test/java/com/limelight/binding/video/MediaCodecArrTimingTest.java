package com.limelight.binding.video;

import android.app.Activity;
import android.app.Application;
import android.hardware.display.DisplayManager;
import android.os.Handler;
import android.os.Looper;
import android.view.Display;

import com.limelight.nvstream.jni.MoonBridge;
import com.limelight.preferences.PreferenceConfiguration;

import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.Implementation;
import org.robolectric.annotation.Implements;
import org.robolectric.annotation.LooperMode;
import org.robolectric.shadow.api.Shadow;
import org.robolectric.shadows.ShadowDisplay;
import org.robolectric.util.ReflectionHelpers;

import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

@RunWith(org.robolectric.RobolectricTestRunner.class)
@Config(sdk = 36, application = Application.class,
        shadows = {MediaCodecArrTimingTest.ArrDisplay.class, MediaCodecArrTimingTest.SlackBridge.class},
        instrumentedPackages = "com.limelight.nvstream.jni")
@LooperMode(LooperMode.Mode.PAUSED)
public class MediaCodecArrTimingTest {
    @Before public void resetBridge() {
        SlackBridge.reports = SlackBridge.flushes = 0;
        SlackBridge.reportReady = false;
        SlackBridge.onFlush = null;
    }

    @Test public void completedReportsUseOneDeferredFlushForTheLatestMailboxValue() {
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create()) {
            Display display = controller.get().getWindowManager().getDefaultDisplay();
            MediaCodecDecoderRenderer renderer = renderer(controller.get(), display, false);
            ReflectionHelpers.setField(renderer, "latencyHandler", new Handler(Looper.getMainLooper()));
            samplePhase(renderer);
            report(renderer);
            shadowOf(Looper.getMainLooper()).idle();
            assertEquals(0, SlackBridge.flushes); // Ordinary frame samples do not post work.

            SlackBridge.reportReady = true;
            for (int i = 0; i < 20; i++) report(renderer);
            assertEquals(0, SlackBridge.flushes); // Never send synchronously from rendering.
            shadowOf(Looper.getMainLooper()).idle();
            assertEquals(1, SlackBridge.flushes);
        }
    }

    @Test public void aBlockedFlushAllowsOnlyOneSuccessor() {
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create()) {
            Display display = controller.get().getWindowManager().getDefaultDisplay();
            MediaCodecDecoderRenderer renderer = renderer(controller.get(), display, false);
            ReflectionHelpers.setField(renderer, "latencyHandler", new Handler(Looper.getMainLooper()));
            samplePhase(renderer);
            SlackBridge.reportReady = true;
            SlackBridge.onFlush = () -> {
                // Simulate new windows completing while the current native send is in flight.
                for (int i = 0; i < 20; i++) report(renderer);
                assertEquals(1, SlackBridge.flushes);
            };
            report(renderer);
            shadowOf(Looper.getMainLooper()).idle();
            assertEquals(2, SlackBridge.flushes);
        }
    }

    @Test public void stoppedRendererDiscardsQueuedFlushAndDoesNotCollectAgain() {
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create()) {
            Display display = controller.get().getWindowManager().getDefaultDisplay();
            MediaCodecDecoderRenderer renderer = renderer(controller.get(), display, false);
            ReflectionHelpers.setField(renderer, "latencyHandler", new Handler(Looper.getMainLooper()));
            samplePhase(renderer);
            SlackBridge.reportReady = true;
            report(renderer);
            renderer.prepareForStop();
            shadowOf(Looper.getMainLooper()).idle();
            assertEquals(0, SlackBridge.flushes);
            report(renderer);
            assertEquals(1, SlackBridge.reports);
        }
    }

    @Test public void activeModeChangesSuppressFixedLatchReportsOnlyWhenVrrUsesArrAndRequireANewPhaseOnReturn() {
        for (boolean vrr : new boolean[] {false, true}) {
            try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create()) {
                Activity activity = controller.get();
                Display display = activity.getWindowManager().getDefaultDisplay();
                ArrDisplay capability = Shadow.extract(display);
                capability.supported = false;
                MediaCodecDecoderRenderer renderer = renderer(activity, display, vrr);
                ReflectionHelpers.setField(renderer, "streamDisplay", display);
                DisplayManager.DisplayListener listener = ReflectionHelpers.getField(renderer, "displayListener");
                SlackBridge.reports = 0;
                samplePhase(renderer);
                report(renderer);
                assertEquals(1, SlackBridge.reports);

                capability.supported = true;
                listener.onDisplayChanged(display.getDisplayId() + 1);
                report(renderer);
                assertEquals(2, SlackBridge.reports); // Unrelated output does not reset our timing.

                listener.onDisplayChanged(display.getDisplayId());
                report(renderer);
                assertEquals(2, SlackBridge.reports); // Any mode change clears the old phase first.
                samplePhase(renderer);
                report(renderer);
                if (vrr) {
                    assertEquals(2, SlackBridge.reports); // Active ARR (VRR on) has no fixed latch deadline.
                } else {
                    assertEquals(3, SlackBridge.reports); // VRR off pins a fixed mode even on an ARR panel (nightjar#382).
                }

                capability.supported = false;
                listener.onDisplayChanged(display.getDisplayId());
                int beforeReturn = SlackBridge.reports;
                report(renderer);
                assertEquals(beforeReturn, SlackBridge.reports); // Discard the old mode's phase.
                samplePhase(renderer);
                report(renderer);
                assertEquals(beforeReturn + 1, SlackBridge.reports);
            }
        }
    }

    @Test public void arrAtConstructionReportsPhaseSlackWithVrrOffAndSuppressesWithVrrOn() {
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create()) {
            Display display = controller.get().getWindowManager().getDefaultDisplay();
            ((ArrDisplay) Shadow.extract(display)).supported = true;

            MediaCodecDecoderRenderer vrrOff = renderer(controller.get(), display, false);
            SlackBridge.reports = 0;
            samplePhase(vrrOff);
            report(vrrOff);
            assertEquals("VRR off pins a fixed refresh on ARR screens (nightjar#382)", 1, SlackBridge.reports);
            assertNull(vrrOff.telemetry.phaseLockOff);

            MediaCodecDecoderRenderer vrrOn = renderer(controller.get(), display, true);
            SlackBridge.reports = 0;
            samplePhase(vrrOn);
            report(vrrOn);
            assertEquals("VRR on runs ARR adaptive timing without fixed-latch phase reports", 0, SlackBridge.reports);
            assertEquals("adaptive screen", vrrOn.telemetry.phaseLockOff);
        }
    }

    @Test @Config(sdk = 35)
    public void olderAndroidDoesNotCallTheNewCapabilityApi() {
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create()) {
            Display display = controller.get().getWindowManager().getDefaultDisplay();
            ArrDisplay capability = Shadow.extract(display);
            capability.supported = true;
            MediaCodecDecoderRenderer renderer = renderer(controller.get(), display, true);
            ReflectionHelpers.setField(renderer, "streamDisplay", display);
            ReflectionHelpers.callInstanceMethod(renderer, "updateDisplayTiming");
            SlackBridge.reports = 0;
            samplePhase(renderer);
            report(renderer);
            assertEquals(1, SlackBridge.reports);
            assertEquals(0, capability.queries);
        }
    }

    @Test public void theFrameTimelineSetsTheVsyncAndTheLatchDeadline() {
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create()) {
            Display display = controller.get().getWindowManager().getDefaultDisplay();
            MediaCodecDecoderRenderer renderer = renderer(controller.get(), display, false);
            long interval = 16_666_667L;
            ReflectionHelpers.setField(renderer, "vsyncIntervalNs", interval);
            ReflectionHelpers.setField(renderer, "vsyncPresentationDeadlineNs", 20_000_000L);
            ReflectionHelpers.setField(renderer, "appVsyncOffsetNs", 1_000_000L);
            long frame = 1_000_000_000L;
            long present = frame + 2 * interval + 3_000_000L;
            renderer.onFrameTimeline(frame, present, present - 10_600_000L);
            long vsync = ReflectionHelpers.getField(renderer, "vsyncTimeNs");
            assertEquals(VsyncTimeline.anchorNs(present, frame, interval), vsync);
            assertEquals(10_600_000L, (long) ReflectionHelpers.getField(renderer, "vsyncPresentationDeadlineNs"));

            // A deadline after its presentation time keeps the last good deadline.
            renderer.onFrameTimeline(frame, present, present + 1);
            assertEquals(vsync, (long) ReflectionHelpers.getField(renderer, "vsyncTimeNs"));
            assertEquals(10_600_000L, (long) ReflectionHelpers.getField(renderer, "vsyncPresentationDeadlineNs"));
            // A presentation before the frame time: the fixed app vsync offset, and no deadline.
            renderer.onFrameTimeline(frame, frame - 5_000_000L, frame - 15_000_000L);
            assertEquals(frame - 1_000_000L, (long) ReflectionHelpers.getField(renderer, "vsyncTimeNs"));
            assertEquals(10_600_000L, (long) ReflectionHelpers.getField(renderer, "vsyncPresentationDeadlineNs"));
        }
    }

    @Test @Config(sdk = 34)
    public void android14UnlockedFpsAboveReportedDisplayUsesAdaptiveHostFrameClockWhileVrrStaysHidden() {
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create()) {
            Activity activity = controller.get();
            Display display = activity.getWindowManager().getDefaultDisplay();
            ArrDisplay shadow = Shadow.extract(display);
            shadow.supported = true;
            shadow.setRefreshRate(60f);

            assertFalse("Android 14 must never offer OS VRR", DisplayFrameRatePolicy.vrrOffered(activity));
            assertFalse("Android 14 display must never offer OS VRR",
                    DisplayFrameRatePolicy.vrrOfferedForDisplay(display));

            MediaCodecDecoderRenderer renderer = renderer(activity, display, false);
            renderer.prefs.unlockFps = true;
            renderer.prefs.fps = 90;
            renderer.refreshRate = 90;
            renderer.streamFrameRateMilliHz = 90_000;
            RecordingClockBridge bridge = attachClockBridge(renderer);

            renderer.startHostFrameClock(false, false);

            assertTrue("Unlocked 90 fps on 60 Hz-reporting TV uses HostFrameClock (nightjar#379)",
                    renderer.hostFrameTimes);
            assertEquals(1, bridge.starts);
            assertTrue("HostFrameClock uses Wi-Fi-tolerant adaptive jitter bounds", bridge.adaptive);
            assertEquals("minIntervalUs follows 90 fps stream, not 60 Hz UI mode",
                    11_111, bridge.minIntervalUs);
        }
    }

    @Test @Config(sdk = 34)
    public void android14LockedOrMatchingRefreshStreamsKeepStandardVsyncPacerUnchanged() {
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create()) {
            Activity activity = controller.get();
            Display display = activity.getWindowManager().getDefaultDisplay();
            ArrDisplay shadow = Shadow.extract(display);
            shadow.setRefreshRate(60f);

            // Unlock FPS off, even at 90 fps on 60 Hz -> unchanged standard vsync pacer.
            MediaCodecDecoderRenderer locked = renderer(activity, display, false);
            locked.prefs.unlockFps = false;
            locked.streamFrameRateMilliHz = 90_000;
            RecordingClockBridge lockedBridge = attachClockBridge(locked);
            locked.startHostFrameClock(false, false);
            assertFalse(locked.hostFrameTimes);
            assertEquals(0, lockedBridge.starts);

            // Unlock FPS on, 60 fps on 60 Hz -> unchanged standard vsync pacer.
            MediaCodecDecoderRenderer matched60 = renderer(activity, display, false);
            matched60.prefs.unlockFps = true;
            matched60.streamFrameRateMilliHz = 60_000;
            RecordingClockBridge matched60Bridge = attachClockBridge(matched60);
            matched60.startHostFrameClock(false, false);
            assertFalse(matched60.hostFrameTimes);
            assertEquals(0, matched60Bridge.starts);

            // Unlock FPS on, 120 fps on 120 Hz -> unchanged standard vsync pacer.
            shadow.setRefreshRate(120f);
            MediaCodecDecoderRenderer matched120 = renderer(activity, display, false);
            matched120.prefs.unlockFps = true;
            matched120.streamFrameRateMilliHz = 120_000;
            RecordingClockBridge matched120Bridge = attachClockBridge(matched120);
            matched120.startHostFrameClock(false, false);
            assertFalse(matched120.hostFrameTimes);
            assertEquals(0, matched120Bridge.starts);
        }
    }

    @Test
    public void android16ArrWithVrrKeepsAdaptiveHostFrameClockUnchanged() {
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create()) {
            Activity activity = controller.get();
            Display display = activity.getWindowManager().getDefaultDisplay();
            ArrDisplay shadow = Shadow.extract(display);
            shadow.supported = true;
            shadow.setRefreshRate(120f);
            Display dmDisplay = activity.getSystemService(DisplayManager.class).getDisplay(Display.DEFAULT_DISPLAY);
            if (dmDisplay != null) {
                ArrDisplay dmShadow = Shadow.extract(dmDisplay);
                dmShadow.supported = true;
                dmShadow.setRefreshRate(120f);
            }

            assertTrue("Android 16 ARR display offers VRR", DisplayFrameRatePolicy.vrrOfferedForDisplay(display));
            assertTrue("Android 16 ARR activity offers VRR", DisplayFrameRatePolicy.vrrOffered(activity));

            MediaCodecDecoderRenderer renderer = renderer(activity, display, true);
            renderer.prefs.unlockFps = false;
            renderer.streamFrameRateMilliHz = 60_000;
            RecordingClockBridge bridge = attachClockBridge(renderer);

            renderer.startHostFrameClock(false, false);

            assertTrue(renderer.hostFrameTimes);
            assertEquals(1, bridge.starts);
            assertTrue(bridge.adaptive);
            assertEquals(8_333, bridge.minIntervalUs);
        }
    }

    @Test @Config(sdk = 34)
    public void liveUnlockedRateStopsSchedulingEntirelyWithoutClockSyncOrContentTracking() {
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create()) {
            Activity activity = controller.get();
            Display display = activity.getWindowManager().getDefaultDisplay();
            ((ArrDisplay) Shadow.extract(display)).setRefreshRate(60f);
            MediaCodecDecoderRenderer renderer = renderer(activity, display, false);
            renderer.prefs.unlockFps = true;
            RecordingClockBridge bridge = attachClockBridge(renderer);
            renderer.setFrameRate(60);
            renderer.startHostFrameClock(false, false);
            assertEquals(0, bridge.starts);
            renderer.setFrameRate(120);
            assertTrue(renderer.hostFrameTimes);
            assertTrue(bridge.adaptive);
            renderer.setFrameRate(60);
            assertFalse(renderer.hostFrameTimes);
            assertEquals(1, bridge.starts);
            assertEquals(1, bridge.stops);
            assertFalse((boolean) ReflectionHelpers.getField(renderer.hostFrameClock, "scheduling"));
            assertNull(ReflectionHelpers.getField(renderer.hostFrameClock, "prober"));
        }
    }

    @Test @Config(sdk = 34)
    public void liveUnlockedRateCrossesTvRefreshAndReturnsWithoutLeakingProbes() {
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create()) {
            Activity activity = controller.get();
            Display display = activity.getWindowManager().getDefaultDisplay();
            ((ArrDisplay) Shadow.extract(display)).setRefreshRate(60f);
            MediaCodecDecoderRenderer renderer = renderer(activity, display, false);
            renderer.prefs.unlockFps = true;
            RecordingClockBridge bridge = attachClockBridge(renderer);
            renderer.setFrameRate(60);
            assertEquals(0, bridge.starts);
            renderer.startHostFrameClock(true, true);
            try {
                assertFalse(renderer.hostFrameTimes);
                java.util.concurrent.ExecutorService first =
                        ReflectionHelpers.getField(renderer.hostFrameClock, "prober");
                renderer.setFrameRate(120);
                assertTrue(first.isShutdown());
                assertTrue(renderer.hostFrameTimes);
                assertTrue(bridge.adaptive);
                assertEquals(8333, bridge.minIntervalUs);
                java.util.concurrent.ExecutorService second =
                        ReflectionHelpers.getField(renderer.hostFrameClock, "prober");
                renderer.setFrameRate(60);
                assertTrue(second.isShutdown());
                assertFalse(renderer.hostFrameTimes);
                assertFalse(bridge.adaptive);
                assertEquals(0, bridge.minIntervalUs);
                assertEquals(3, bridge.starts);
                assertEquals(2, bridge.stops);
                assertTrue((boolean) ReflectionHelpers.getField(renderer.hostFrameClock, "trackingRate"));
                assertNotNull(ReflectionHelpers.getField(renderer.hostFrameClock, "prober"));
            } finally {
                renderer.hostFrameClock.stop();
            }
        }
    }

    private static RecordingClockBridge attachClockBridge(MediaCodecDecoderRenderer renderer) {
        RecordingClockBridge bridge = new RecordingClockBridge();
        ReflectionHelpers.setField(renderer.hostFrameClock, "bridge", bridge);
        return bridge;
    }

    private static final class RecordingClockBridge implements HostFrameClock.Bridge {
        int starts, stops;
        int minIntervalUs;
        boolean adaptive;

        @Override public void start(int minIntervalUs, boolean adaptive) {
            this.starts++;
            this.minIntervalUs = minIntervalUs;
            this.adaptive = adaptive;
        }
        @Override public void stop() { stops++; }
        @Override public void reset() { }
        @Override public boolean schedule(long hostUs, long readyNs, long[] out) { return false; }
        @Override public boolean stats(long[] out) { return false; }
        @Override public boolean offset(long[] out) { return false; }
        @Override public void probe() { }
        @Override public boolean scheduleOnGrid(long hostUs, long readyNs, long anchorNs, long intervalNs,
                long leadNs, long slackNs, long[] out) { return false; }
        @Override public void observe(long hostUs) { }
        @Override public int contentRate() { return 0; }
    }

    private static MediaCodecDecoderRenderer renderer(Activity activity, Display display, boolean vrr) {
        ReflectionHelpers.setStaticField(MediaCodecHelper.class, "initialized", true);
        PreferenceConfiguration prefs = new PreferenceConfiguration();
        prefs.vrr = vrr;
        prefs.videoFormat = PreferenceConfiguration.FormatOption.AUTO;
        prefs.upscalingMode = UpscalingPolicy.Mode.OFF;
        MediaCodecDecoderRenderer renderer = new MediaCodecDecoderRenderer(activity, prefs, null, 0, false, false, "", null, display);
        // The stream setup reads whether the host takes the phase lock; reports are skipped without it.
        ReflectionHelpers.setField(renderer, "hostPhaseLock", true);
        return renderer;
    }

    private static void samplePhase(MediaCodecDecoderRenderer renderer) {
        ReflectionHelpers.setField(renderer, "vsyncTimeNs", 1_000_000_000L);
        ReflectionHelpers.setField(renderer, "vsyncIntervalNs", 10_000_000L);
        ReflectionHelpers.setField(renderer, "vsyncPresentationDeadlineNs", 2_000_000L);
    }

    private static void report(MediaCodecDecoderRenderer renderer) {
        ReflectionHelpers.callInstanceMethod(renderer, "reportPhaseSlack",
                ReflectionHelpers.ClassParameter.from(long.class, 1_005_000_000L));
    }

    @Implements(Display.class)
    public static class ArrDisplay extends ShadowDisplay {
        boolean supported;
        int queries;

        @Implementation protected boolean hasArrSupport() {
            queries++;
            return supported;
        }
    }

    @Implements(value = MoonBridge.class, isInAndroidSdk = false)
    public static class SlackBridge {
        static int reports, flushes;
        static boolean reportReady;
        static Runnable onFlush;
        @Implementation protected static void __staticInitializer__() { }
        @Implementation protected static void resetPhaseLock() { }
        @Implementation protected static boolean reportFrameSlack(long slackNs, long intervalNs) {
            reports++;
            assertEquals(3_000_000L, slackNs);
            assertEquals(10_000_000L, intervalNs);
            return reportReady;
        }
        @Implementation protected static void flushPhaseLockReport() {
            flushes++;
            Runnable action = onFlush;
            onFlush = null;
            if (action != null) action.run();
        }
    }
}
