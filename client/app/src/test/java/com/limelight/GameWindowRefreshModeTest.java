package com.limelight;

import android.app.Application;
import android.content.pm.PackageManager;
import android.graphics.SurfaceTexture;
import android.media.MediaFormat;
import android.os.Looper;
import android.view.Display;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.View;
import android.view.WindowManager;

import com.limelight.binding.video.MediaCodecDecoderRenderer;
import com.limelight.binding.video.MediaCodecHelper;
import com.limelight.binding.video.RefreshSwitchDiagnosis;
import com.limelight.binding.video.RefreshSwitchMonitorTest;
import com.limelight.preferences.PreferenceConfiguration;
import com.limelight.ui.StreamView;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.Shadows;
import org.robolectric.annotation.Config;
import org.robolectric.shadow.api.Shadow;
import org.robolectric.shadows.ShadowSurfaceView;
import org.robolectric.shadows.ShadowSystemClock;
import org.robolectric.util.ReflectionHelpers;

import java.time.Duration;

import static org.junit.Assert.*;

/**
 * Window-level display mode pinning, Android 15 frame-rate power-savings opt-out and video view
 * requested frame rate across phones, Android TV, seamless content-rate steps, Android 16 ARR and
 * foldable panel switches.
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 35, application = Application.class, shadows = GameFrameRateTest.ReconfigureBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class GameWindowRefreshModeTest {
    @Test
    @Config(sdk = 35, shadows = {GameFrameRateTest.FrameRateSurface.class, RefreshSwitchMonitorTest.FakePanel.class})
    public void android15PhonePinsWindowModeAndDisablesPowerSavingsThrottleEvenWhenAlreadyAt120Hz() {
        // Issue #168: realme RMX3867 (API 35, 60/120.00001 Hz) starts at mode 2 (120 Hz) from touch
        // boost; leaving preferredDisplayModeId=0 and power-savings balanced=true let the panel drop
        // back to 60 Hz 1 s after UI views went idle.
        Display.Mode m60 = RefreshSwitchMonitorTest.mode(1, 60f, 120.00001f);
        Display.Mode m120 = RefreshSwitchMonitorTest.mode(2, 120.00001f, 60f);
        for (Display.Mode initial : new Display.Mode[] {m120, m60}) {
            PreferenceConfiguration prefs = new PreferenceConfiguration();
            prefs.width = 2400;
            prefs.height = 1080;
            prefs.fps = 120;
            prefs.framePacing = PreferenceConfiguration.FRAME_PACING_MIN_LATENCY;
            try (PanelFixture fx = PanelFixture.open(prefs, initial, m60, m120)) {
                fx.prepareDisplay();
                WindowManager.LayoutParams attrs = fx.activity.getWindow().getAttributes();
                assertEquals("initial mode " + initial.getModeId(), 2, attrs.preferredDisplayModeId);
                assertEquals("initial mode " + initial.getModeId(), 120.00001f, attrs.preferredRefreshRate, 0f);
                assertFalse("initial mode " + initial.getModeId(), attrs.isFrameRatePowerSavingsBalanced());

                GameFrameRateTest.FrameRateSurface vote = Shadow.extract(fx.surface);
                fx.vote();
                assertEquals(120.00001f, vote.frameRate, 0f);
                assertEquals(Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE, vote.compatibility);
                assertEquals(Surface.CHANGE_FRAME_RATE_ALWAYS, vote.strategy);
                assertEquals(2, fx.activity.getWindow().getAttributes().preferredDisplayModeId);
                assertEquals(120.00001f, fx.activity.getWindow().getAttributes().preferredRefreshRate, 0f);
                assertEquals(120.00001f, fx.streamView.getChildAt(0).getRequestedFrameRate(), 0f);
                assertEquals(120.00001f, fx.streamView.getRequestedFrameRate(), 0f);
                assertEquals(120.00001f, fx.activity.getWindow().getDecorView().getRequestedFrameRate(), 0f);
            }
        }
    }

    @Test
    @Config(sdk = 35, shadows = {GameFrameRateTest.FrameRateSurface.class, RefreshSwitchMonitorTest.FakePanel.class})
    public void seamlessContentRateVotesUpdateThePinnedWindowModeWithoutBlankingNonSeamlessPanels() {
        Display.Mode m60 = RefreshSwitchMonitorTest.mode(1, 60f, 90f, 120f);
        Display.Mode m90 = RefreshSwitchMonitorTest.mode(2, 90f, 60f, 120f);
        Display.Mode m120 = RefreshSwitchMonitorTest.mode(3, 120f, 60f, 90f);
        PreferenceConfiguration prefs = new PreferenceConfiguration();
        prefs.videoFormat = PreferenceConfiguration.FormatOption.AUTO;
        prefs.width = 2400;
        prefs.height = 1080;
        prefs.fps = 120;
        prefs.vrr = true;
        try (PanelFixture fx = PanelFixture.open(prefs, m120, m60, m90, m120)) {
            ReflectionHelpers.setStaticField(MediaCodecHelper.class, "initialized", true);
            ContentRateRenderer renderer = new ContentRateRenderer(fx.activity, prefs);
            ReflectionHelpers.setField(fx.activity, "decoderRenderer", renderer);
            ReflectionHelpers.setField(fx.activity, "panelMaxRefreshRate", 120f);
            fx.prepareDisplay();
            assertEquals(3, fx.activity.getWindow().getAttributes().preferredDisplayModeId);

            fx.attachSurface();
            fx.vote();
            assertEquals(3, fx.activity.getWindow().getAttributes().preferredDisplayModeId);

            // VRR without ARR steps down seamlessly to 90 Hz: the window pin moves with it.
            renderer.contentMilliHz = 90_000;
            ReflectionHelpers.callInstanceMethod(fx.activity.videoOutput, "voteContentRate");
            assertEquals(2, fx.activity.getWindow().getAttributes().preferredDisplayModeId);
            assertEquals(90f, fx.activity.getWindow().getAttributes().preferredRefreshRate, 0f);
            assertEquals(90f, fx.streamView.getChildAt(0).getRequestedFrameRate(), 0f);

            // Withdrawing returns seamlessly to 120 Hz.
            RefreshSwitchMonitorTest.FakePanel.set(m90, m60, m90, m120);
            ShadowSystemClock.advanceBy(Duration.ofSeconds(3));
            renderer.contentMilliHz = 0;
            ReflectionHelpers.callInstanceMethod(fx.activity.videoOutput, "voteContentRate");
            assertEquals(3, fx.activity.getWindow().getAttributes().preferredDisplayModeId);
            assertEquals(120f, fx.activity.getWindow().getAttributes().preferredRefreshRate, 0f);
            assertEquals(120f, fx.streamView.getChildAt(0).getRequestedFrameRate(), 0f);

            // Non-seamless panel: Lower refresh rate content vote must not force a blanking mode pin.
            Display.Mode ns60 = RefreshSwitchMonitorTest.mode(1, 60f);
            Display.Mode ns120 = RefreshSwitchMonitorTest.mode(2, 120f);
            RefreshSwitchMonitorTest.FakePanel.set(ns120, ns60, ns120);
            prefs.vrr = false;
            prefs.reduceRefreshRate = true;
            prefs.contentRateFrameRate = true;
            fx.vote();
            assertEquals(2, fx.activity.getWindow().getAttributes().preferredDisplayModeId);
            ShadowSystemClock.advanceBy(Duration.ofSeconds(3));
            renderer.contentMilliHz = 60_000;
            ReflectionHelpers.callInstanceMethod(fx.activity.videoOutput, "voteContentRate");
            assertEquals(2, fx.activity.getWindow().getAttributes().preferredDisplayModeId);
        }
    }

    @Test
    @Config(sdk = 35, shadows = {GameFrameRateTest.FrameRateSurface.class, RefreshSwitchMonitorTest.FakePanel.class})
    public void androidTvKeepsSetFrameRateOnlyForSameResolutionRefreshSwitches() {
        Shadows.shadowOf(RuntimeEnvironment.getApplication().getPackageManager())
                .setSystemFeature(PackageManager.FEATURE_LEANBACK, true);
        Display.Mode m60 = RefreshSwitchMonitorTest.mode(1, 60f);
        Display.Mode m120 = RefreshSwitchMonitorTest.mode(2, 120f);
        PreferenceConfiguration prefs = new PreferenceConfiguration();
        prefs.width = 1920;
        prefs.height = 1080;
        prefs.fps = 120;
        try (PanelFixture fx = PanelFixture.openWithFakeHolder(prefs, m60, m60, m120)) {
            fx.prepareDisplay();
            assertEquals(0, fx.activity.getWindow().getAttributes().preferredDisplayModeId);
            assertEquals(0f, fx.activity.getWindow().getAttributes().preferredRefreshRate, 0f);

            fx.vote();
            assertEquals(0, fx.activity.getWindow().getAttributes().preferredDisplayModeId);
        }
    }

    @Test
    @Config(sdk = 36, shadows = {GameFrameRateTest.FrameRateSurface.class, RefreshSwitchMonitorTest.FakePanel.class})
    public void android16ArrClearsPinnedWindowModeAndKeepsPowerSavingsBalanced() {
        Display.Mode m60 = RefreshSwitchMonitorTest.mode(1, 60f, 120f);
        Display.Mode m120 = RefreshSwitchMonitorTest.mode(2, 120f, 60f);
        PreferenceConfiguration prefs = new PreferenceConfiguration();
        prefs.vrr = true;
        prefs.fps = 120;
        try (PanelFixture fx = PanelFixture.open(prefs, m120, m60, m120)) {
            ReflectionHelpers.setField(fx.activity, "panelMaxRefreshRate", 120f);
            // Non-ARR vote first pins the window mode and disables power-savings throttling.
            fx.vote();
            assertEquals(2, fx.activity.getWindow().getAttributes().preferredDisplayModeId);
            assertFalse(fx.activity.getWindow().getAttributes().isFrameRatePowerSavingsBalanced());
            assertEquals(120f, fx.streamView.getChildAt(0).getRequestedFrameRate(), 0f);

            // Switching to ARR clears the window pin while keeping power-savings frame-rate
            // balancing disabled so One UI / Android 16 ARR does not throttle active game streams.
            ReflectionHelpers.setField(fx.activity, "useArr", true);
            fx.vote();
            assertEquals(0, fx.activity.getWindow().getAttributes().preferredDisplayModeId);
            assertEquals(0f, fx.activity.getWindow().getAttributes().preferredRefreshRate, 0f);
            assertFalse(fx.activity.getWindow().getAttributes().isFrameRatePowerSavingsBalanced());
            assertEquals(View.REQUESTED_FRAME_RATE_CATEGORY_DEFAULT,
                    fx.streamView.getChildAt(0).getRequestedFrameRate(), 0f);
            assertEquals(View.REQUESTED_FRAME_RATE_CATEGORY_DEFAULT, fx.streamView.getRequestedFrameRate(), 0f);
            assertEquals(View.REQUESTED_FRAME_RATE_CATEGORY_DEFAULT,
                    fx.activity.getWindow().getDecorView().getRequestedFrameRate(), 0f);
        }
    }

    @Test
    @Config(sdk = 35, shadows = {GameFrameRateTest.FrameRateSurface.class, RefreshSwitchMonitorTest.FakePanel.class})
    public void panelChangeClearsStalePinnedModeIdWhenTheNewPanelLacksTheVotedRate() {
        Display.Mode inner60 = RefreshSwitchMonitorTest.mode(1, 60f, 120f);
        Display.Mode inner120 = RefreshSwitchMonitorTest.mode(2, 120f, 60f);
        PreferenceConfiguration prefs = new PreferenceConfiguration();
        prefs.width = 1920;
        prefs.height = 1080;
        prefs.fps = 120;
        try (PanelFixture fx = PanelFixture.openWithFakeHolder(prefs, inner120, inner60, inner120)) {
            fx.prepareDisplay();
            fx.vote();
            assertEquals(2, fx.activity.getWindow().getAttributes().preferredDisplayModeId);

            // Fold to a 60 Hz-only cover screen whose mode list has only id=1 (no mode 2).
            Display.Mode cover60 = RefreshSwitchMonitorTest.mode(1, 60f);
            RefreshSwitchMonitorTest.FakePanel.set(cover60, cover60);
            ReflectionHelpers.callInstanceMethod(fx.activity.videoOutput, "onDisplayModesChanged");
            assertEquals(0, fx.activity.getWindow().getAttributes().preferredDisplayModeId);
            assertEquals(0f, fx.activity.getWindow().getAttributes().preferredRefreshRate, 0f);
        }
    }

    @Test
    @Config(sdk = 35, shadows = {GameFrameRateTest.FrameRateSurface.class, RefreshSwitchMonitorTest.FakePanel.class})
    public void foldingFrom120HzTo60HzWithVrrLowersVrrRefreshRateAndVote() {
        Display.Mode inner60 = RefreshSwitchMonitorTest.mode(1, 60f, 120f);
        Display.Mode inner120 = RefreshSwitchMonitorTest.mode(2, 120f, 60f);
        PreferenceConfiguration prefs = new PreferenceConfiguration();
        prefs.width = 1920;
        prefs.height = 1080;
        prefs.fps = 120;
        prefs.vrr = true;
        try (PanelFixture fx = PanelFixture.openWithFakeHolder(prefs, inner120, inner60, inner120)) {
            ReflectionHelpers.setField(fx.activity, "requestedFrameRate", 120);
            ReflectionHelpers.setField(fx.activity, "panelMaxRefreshRate", 120f);
            fx.prepareDisplay();
            fx.attachSurface();
            GameFrameRateTest.FrameRateSurface vote = Shadow.extract(fx.surface);
            fx.vote();
            assertEquals(120f, (float) ReflectionHelpers.getField(fx.activity, "vrrRefreshRate"), 0f);
            assertEquals(120f, vote.frameRate, 0f);

            // Fold to a 60 Hz-only cover screen: vrrRefreshRate must drop to 60 Hz, not stay pinned at 120 Hz.
            Display.Mode cover60 = RefreshSwitchMonitorTest.mode(1, 60f);
            RefreshSwitchMonitorTest.FakePanel.set(cover60, cover60);
            ReflectionHelpers.callInstanceMethod(fx.activity.videoOutput, "onDisplayModesChanged");
            assertEquals(60f, (float) ReflectionHelpers.getField(fx.activity, "vrrRefreshRate"), 0f);
            assertEquals(60f, vote.frameRate, 0f);
        }
    }

    @Test
    @Config(sdk = 35, shadows = {GameFrameRateTest.FrameRateSurface.class, RefreshSwitchMonitorTest.FakePanel.class})
    public void pinnedPhoneRefreshDropReappliesPinThenStartsFallbackHeartbeatAndStopsOnTeardown() {
        // Issue #168: OriginOS AMOLED (e.g. iQOO 11s, 60/144 Hz without seamless alternatives) drops
        // to 60 Hz after UI views go idle; stage 1 re-applies the pin, stage 2 starts a UI heartbeat.
        Display.Mode m60 = RefreshSwitchMonitorTest.mode(1, 60f);
        Display.Mode m144 = RefreshSwitchMonitorTest.mode(2, 144f);
        try (PanelFixture fx = PanelFixture.openForRecovery(120, 144f, m144, m60, m144)) {
            fx.prepareDisplay();
            fx.attachSurface();
            fx.vote();
            ReflectionHelpers.callInstanceMethod(fx.activity.videoOutput, "startRefreshSwitchPolling");

            // Display drops to 60 Hz while idle.
            RefreshSwitchMonitorTest.FakePanel.set(m60, m60, m144);
            GameFrameRateTest.FrameRateSurface voteShadow = Shadow.extract(fx.surface);
            voteShadow.frameRate = 0f;
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            assertNull("Not settled yet", fx.activity.videoOutput.refresh.refreshHeartbeat);

            // After settle window: stage 1 re-applies window mode pin and frame rate vote (no heartbeat yet).
            ShadowSystemClock.advanceBy(Duration.ofMillis(RefreshSwitchDiagnosis.Watcher.SETTLE_MS));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            assertEquals(144f, voteShadow.frameRate, 0f);
            assertEquals(2, fx.activity.getWindow().getAttributes().preferredDisplayModeId);
            assertNull(fx.activity.videoOutput.refresh.refreshHeartbeat);

            // Still stuck at 60 Hz after another settle window: stage 2 starts fallback UI heartbeat.
            ShadowSystemClock.advanceBy(Duration.ofMillis(RefreshSwitchDiagnosis.Watcher.SETTLE_MS));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            assertNotNull(fx.activity.videoOutput.refresh.refreshHeartbeat);
            assertTrue(fx.activity.videoOutput.refresh.refreshHeartbeat.running());
            assertEquals(144f, fx.activity.videoOutput.refresh.refreshHeartbeat.dot().getRequestedFrameRate(), 0f);
            assertEquals(3, fx.holder.getChildCount());

            // Teardown removes the fallback heartbeat dot cleanly.
            ReflectionHelpers.callInstanceMethod(fx.activity.videoOutput, "stopRefreshSwitchPolling");
            assertNull(fx.activity.videoOutput.refresh.refreshHeartbeat);
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertEquals(2, fx.holder.getChildCount());
        }
    }

    @Test
    @Config(sdk = 35, shadows = {GameFrameRateTest.FrameRateSurface.class, RefreshSwitchMonitorTest.FakePanel.class})
    public void refreshDropRecoveryStartsHeartbeatImmediatelyOnSecondDropAfterReapplyAndStopsInBackground() {
        Display.Mode m60 = RefreshSwitchMonitorTest.mode(1, 60f);
        Display.Mode m144 = RefreshSwitchMonitorTest.mode(2, 144f);
        try (PanelFixture fx = PanelFixture.openForRecovery(120, 144f, m144, m60, m144)) {
            fx.prepareDisplay();
            fx.attachSurface();
            fx.vote();
            ReflectionHelpers.callInstanceMethod(fx.activity.videoOutput, "startRefreshSwitchPolling");

            // First drop settles -> stage 1 re-applies pin.
            RefreshSwitchMonitorTest.FakePanel.set(m60, m60, m144);
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            ShadowSystemClock.advanceBy(Duration.ofMillis(RefreshSwitchDiagnosis.Watcher.SETTLE_MS));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            assertNull(fx.activity.videoOutput.refresh.refreshHeartbeat);

            // Re-apply temporarily restores 144 Hz, then idle drops it to 60 Hz a second time.
            RefreshSwitchMonitorTest.FakePanel.set(m144, m60, m144);
            ShadowSystemClock.advanceBy(Duration.ofSeconds(1));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            RefreshSwitchMonitorTest.FakePanel.set(m60, m60, m144);
            ShadowSystemClock.advanceBy(Duration.ofSeconds(1));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            ShadowSystemClock.advanceBy(Duration.ofMillis(RefreshSwitchDiagnosis.Watcher.SETTLE_MS));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            assertNotNull(fx.activity.videoOutput.refresh.refreshHeartbeat);
            assertTrue(fx.activity.videoOutput.refresh.refreshHeartbeat.running());
            assertEquals(144f, fx.activity.videoOutput.refresh.refreshHeartbeat.dot().getRequestedFrameRate(), 0f);

            // Moving out of foreground stops the fallback heartbeat on the next tick.
            ReflectionHelpers.setField(fx.activity, "foreground", false);
            ShadowSystemClock.advanceBy(Duration.ofSeconds(1));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            assertNull(fx.activity.videoOutput.refresh.refreshHeartbeat);
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertEquals(2, fx.holder.getChildCount());

            // Returning to foreground does not stay wedged at stage 2: a subsequent drop restarts
            // the fallback heartbeat cleanly (and even a transient missing parent does not wedge it).
            fx.holder.removeView(fx.streamView);
            ReflectionHelpers.setField(fx.activity, "foreground", true);
            ShadowSystemClock.advanceBy(Duration.ofSeconds(1));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            assertNull("No parent holder yet; must stay retryable", fx.activity.videoOutput.refresh.refreshHeartbeat);

            fx.holder.addView(fx.streamView);
            ShadowSystemClock.advanceBy(Duration.ofSeconds(1));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            assertNotNull(fx.activity.videoOutput.refresh.refreshHeartbeat);
            assertTrue(fx.activity.videoOutput.refresh.refreshHeartbeat.running());
            assertEquals(3, fx.holder.getChildCount());

            // Pausing stops the fallback heartbeat immediately via updateCompositorHeartbeat().
            ReflectionHelpers.setField(fx.activity, "foreground", false);
            fx.activity.videoOutput.updateCompositorHeartbeat();
            assertNull(fx.activity.videoOutput.refresh.refreshHeartbeat);
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertEquals(2, fx.holder.getChildCount());
        }
    }

    @Test
    @Config(sdk = 35, shadows = {GameFrameRateTest.FrameRateSurface.class, RefreshSwitchMonitorTest.FakePanel.class})
    public void refreshDropRecoveryDoesNotEngageOnAndroidTvOrBatterySaver() {
        Display.Mode m60 = RefreshSwitchMonitorTest.mode(1, 60f);
        Display.Mode m120 = RefreshSwitchMonitorTest.mode(2, 120f);
        try {
            // Case 1: Battery saver caps the display to 60 Hz; Case 2: Android TV does not pin window modes.
            for (boolean tv : new boolean[] {false, true}) {
                Shadows.shadowOf((android.os.PowerManager) RuntimeEnvironment.getApplication()
                        .getSystemService(android.content.Context.POWER_SERVICE)).setIsPowerSaveMode(!tv);
                Shadows.shadowOf(RuntimeEnvironment.getApplication().getPackageManager())
                        .setSystemFeature(PackageManager.FEATURE_LEANBACK, tv);
                try (PanelFixture fx = PanelFixture.openForRecovery(120, 0f, m60, m60, m120)) {
                    ReflectionHelpers.setField(fx.activity, "desiredRefreshRate", 120f);
                    fx.attachSurface();
                    fx.vote();
                    ReflectionHelpers.callInstanceMethod(fx.activity.videoOutput, "startRefreshSwitchPolling");
                    fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
                    ShadowSystemClock.advanceBy(Duration.ofMillis(RefreshSwitchDiagnosis.Watcher.SETTLE_MS * 2));
                    fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
                    ShadowSystemClock.advanceBy(Duration.ofMillis(RefreshSwitchDiagnosis.Watcher.SETTLE_MS * 2));
                    fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
                    assertNull(tv ? "Android TV" : "Battery saver", fx.activity.videoOutput.refresh.refreshHeartbeat);
                }
            }
        } finally {
            Shadows.shadowOf((android.os.PowerManager) RuntimeEnvironment.getApplication()
                    .getSystemService(android.content.Context.POWER_SERVICE)).setIsPowerSaveMode(false);
            Shadows.shadowOf(RuntimeEnvironment.getApplication().getPackageManager())
                    .setSystemFeature(PackageManager.FEATURE_LEANBACK, false);
        }
    }

    @Test
    @Config(sdk = 35, shadows = {GameFrameRateTest.FrameRateSurface.class, RefreshSwitchMonitorTest.FakePanel.class})
    public void refreshHeartbeatTakesPrecedenceOverKeepaliveAndRestoresKeepaliveOnStop() {
        Display.Mode m60 = RefreshSwitchMonitorTest.mode(1, 60f);
        Display.Mode m144 = RefreshSwitchMonitorTest.mode(2, 144f);
        try (PanelFixture fx = PanelFixture.openForRecovery(120, 144f, m144, m60, m144)) {
            fx.stopKeepaliveOnClose = true;
            fx.prepareDisplay();
            fx.attachSurface();
            fx.vote();
            fx.activity.videoOutput.setAutoCompositorKeepalive(true);
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertNotNull("TV keepalive starts before #168 activates", fx.activity.videoOutput.compositorHeartbeat);
            assertTrue(fx.activity.videoOutput.compositorHeartbeat.running());

            ReflectionHelpers.callInstanceMethod(fx.activity.videoOutput, "startRefreshSwitchPolling");
            RefreshSwitchMonitorTest.FakePanel.set(m60, m60, m144);
            GameFrameRateTest.FrameRateSurface voteShadow = Shadow.extract(fx.surface);
            voteShadow.frameRate = 0f;
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            ShadowSystemClock.advanceBy(Duration.ofMillis(RefreshSwitchDiagnosis.Watcher.SETTLE_MS));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            ShadowSystemClock.advanceBy(Duration.ofMillis(RefreshSwitchDiagnosis.Watcher.SETTLE_MS));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();

            assertNotNull("#168 refreshHeartbeat should start cleanly even with keepalive enabled",
                    fx.activity.videoOutput.refresh.refreshHeartbeat);
            assertTrue(fx.activity.videoOutput.refresh.refreshHeartbeat.running());
            assertNull("Keepalive should yield while #168 refreshHeartbeat owns the workaround",
                    fx.activity.videoOutput.compositorHeartbeat);

            // If the OS stays locked at 60 Hz for another settle window despite the heartbeat,
            // recovery pauses the heartbeat instead of burning CPU/oscillating forever (nightjar#168),
            // then re-arms after the bounded cooldown if the drop persists.
            ShadowSystemClock.advanceBy(Duration.ofMillis(RefreshSwitchDiagnosis.Watcher.SETTLE_MS));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertNull("Ineffective #168 refreshHeartbeat should stop after another settle window",
                    fx.activity.videoOutput.refresh.refreshHeartbeat);
            assertEquals(3, (int) ReflectionHelpers.getField(fx.activity.videoOutput.refresh, "refreshRecoveryStage"));
            assertNotNull("Keepalive should resume once #168 refreshHeartbeat stops",
                    fx.activity.videoOutput.compositorHeartbeat);
            assertTrue(fx.activity.videoOutput.compositorHeartbeat.running());

            ShadowSystemClock.advanceBy(Duration.ofMillis(18_000L));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertEquals("Recovery should re-arm after cooldown on a persistent drop",
                    1, (int) ReflectionHelpers.getField(fx.activity.videoOutput.refresh, "refreshRecoveryStage"));

            ReflectionHelpers.callInstanceMethod(fx.activity.videoOutput, "stopRefreshSwitchPolling");
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertNull(fx.activity.videoOutput.refresh.refreshHeartbeat);
        }
    }

    @Test
    @Config(sdk = 35, shadows = {GameFrameRateTest.FrameRateSurface.class, RefreshSwitchMonitorTest.FakePanel.class})
    public void refreshRecoveryDoesNotFight60HzStepDownOn60FpsStream() {
        // Issue #168 (vivo iQOO Z7): a 60 fps stream votes 120 Hz by default, and OriginOS steps
        // the panel down to 60 Hz. Fighting it back to 120 Hz caused 120<->60 Hz oscillation.
        Display.Mode m60 = RefreshSwitchMonitorTest.mode(3, 60f, 120.00001f);
        Display.Mode m120 = RefreshSwitchMonitorTest.mode(1, 120.00001f, 60f);
        try (PanelFixture fx = PanelFixture.openForRecovery(60, 0f, m120, m120, m60)) {
            fx.prepareDisplay();
            fx.attachSurface();
            fx.vote();
            ReflectionHelpers.callInstanceMethod(fx.activity.videoOutput, "startRefreshSwitchPolling");
            RefreshSwitchMonitorTest.FakePanel.set(m60, m120, m60);
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            ShadowSystemClock.advanceBy(Duration.ofMillis(RefreshSwitchDiagnosis.Watcher.SETTLE_MS * 2));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();
            ShadowSystemClock.advanceBy(Duration.ofMillis(RefreshSwitchDiagnosis.Watcher.SETTLE_MS * 2));
            fx.activity.videoOutput.refresh.pollRefreshSwitchTick();

            assertNull("60 Hz already matches a 60 fps stream; recovery must not start heartbeat",
                    fx.activity.videoOutput.refresh.refreshHeartbeat);
            assertEquals(0, (int) ReflectionHelpers.getField(fx.activity.videoOutput.refresh, "refreshRecoveryStage"));
        }
    }

    @Test
    public void fractionalLaunchRefreshRateIsPreservedInClientRefreshRateX100() {
        // Issue #119: explicit fractional stream rate (e.g. 120.04 on nominal 120.0 Hz Fold7)
        // must survive into RTSP clientRefreshRateX100 instead of being overwritten with 12000.
        assertEquals(12004, GameStreamUiSetup.clientRefreshRateX100(12004, 120, 120.0f));
        assertEquals(11988, GameStreamUiSetup.clientRefreshRateX100(11988, 120, 120.0f));
        assertEquals(5994, GameStreamUiSetup.clientRefreshRateX100(5994, 60, 120.0f));
        // Unset launchRefreshRateX100 or a stream clamped to a different integer rate keeps desiredRefreshRate.
        assertEquals(12000, GameStreamUiSetup.clientRefreshRateX100(0, 120, 120.0f));
        assertEquals(5994, GameStreamUiSetup.clientRefreshRateX100(0, 60, 59.94f));
        assertEquals(6000, GameStreamUiSetup.clientRefreshRateX100(12004, 60, 60.0f));
    }

    @Test
    @Config(sdk = 36, shadows = {GameFrameRateTest.FrameRateSurface.class, RefreshSwitchMonitorTest.FakePanel.class})
    public void passiveHudOverlaysOptOutOfFrameRateVotingAcrossPinnedAndArrModes() {
        Display.Mode m60 = RefreshSwitchMonitorTest.mode(1, 60f, 120f);
        Display.Mode m120 = RefreshSwitchMonitorTest.mode(2, 120f, 60f);
        PreferenceConfiguration prefs = new PreferenceConfiguration();
        prefs.width = 2400;
        prefs.height = 1080;
        prefs.fps = 120;
        prefs.vrr = true;
        try (PanelFixture fx = PanelFixture.openWithGameLayout(prefs, m120, m60, m120)) {
            ReflectionHelpers.setField(fx.activity, "panelMaxRefreshRate", 120f);
            // Pinned non-ARR 120 Hz mode: video view votes 120 Hz, passive HUD views vote NO_PREFERENCE.
            fx.vote();
            assertEquals(120f, fx.streamView.getChildAt(0).getRequestedFrameRate(), 0f);
            assertPassiveOverlaysNoPreference(fx.activity);

            // Android 16 ARR mode: video view resets to DEFAULT while passive HUD views stay NO_PREFERENCE.
            ReflectionHelpers.setField(fx.activity, "useArr", true);
            fx.vote();
            assertEquals(View.REQUESTED_FRAME_RATE_CATEGORY_DEFAULT, fx.streamView.getChildAt(0).getRequestedFrameRate(), 0f);
            assertPassiveOverlaysNoPreference(fx.activity);
        }
    }

    /** Scoped Game + FakePanel + SurfaceTexture/Surface fixture owning teardown across all panel tests. */
    private static final class PanelFixture implements AutoCloseable {
        final Game activity;
        final StreamView streamView;
        final android.widget.FrameLayout holder;
        final SurfaceTexture texture;
        final Surface surface;
        final boolean stopPolling;
        boolean stopKeepaliveOnClose;

        private PanelFixture(Game activity, StreamView streamView, android.widget.FrameLayout holder,
                             boolean stopPolling) {
            this.activity = activity;
            this.streamView = streamView;
            this.holder = holder;
            this.stopPolling = stopPolling;
            this.texture = new SurfaceTexture(0);
            this.surface = new Surface(texture);
        }

        static PanelFixture open(PreferenceConfiguration prefs, Display.Mode current, Display.Mode... modes) {
            RefreshSwitchMonitorTest.FakePanel.set(current, modes);
            Game activity = Robolectric.buildActivity(Game.class).get();
            StreamView view = new StreamView(activity);
            view.initializeSurface(false);
            ReflectionHelpers.setField(activity, "prefConfig", prefs);
            ReflectionHelpers.setField(activity, "streamView", view);
            ReflectionHelpers.setField(activity, "renderView", view);
            return new PanelFixture(activity, view, null, false);
        }

        static PanelFixture openWithFakeHolder(PreferenceConfiguration prefs, Display.Mode current,
                                               Display.Mode... modes) {
            RefreshSwitchMonitorTest.FakePanel.set(current, modes);
            Game activity = Robolectric.buildActivity(Game.class).get();
            ReflectionHelpers.setField(activity, "prefConfig", prefs);
            SurfaceHolder fakeHolder = new ShadowSurfaceView.FakeSurfaceHolder();
            StreamView view = new StreamView(activity) {
                @Override public SurfaceHolder getHolder() { return fakeHolder; }
            };
            ReflectionHelpers.setField(activity, "streamView", view);
            ReflectionHelpers.setField(activity, "renderView", view);
            return new PanelFixture(activity, view, null, false);
        }

        static PanelFixture openForRecovery(int fps, float panelMaxHz, Display.Mode current, Display.Mode... modes) {
            RefreshSwitchMonitorTest.FakePanel.set(current, modes);
            Game activity = Robolectric.buildActivity(Game.class).get();
            PreferenceConfiguration prefs = new PreferenceConfiguration();
            prefs.width = 2400;
            prefs.height = 1080;
            prefs.fps = fps;
            android.widget.FrameLayout holder = new android.widget.FrameLayout(activity);
            StreamView view = new StreamView(activity);
            view.initializeSurface(false);
            holder.addView(view);
            attachOverlayViews(activity, holder);
            ReflectionHelpers.setField(activity, "prefConfig", prefs);
            ReflectionHelpers.setField(activity, "streamView", view);
            ReflectionHelpers.setField(activity, "renderView", view);
            ReflectionHelpers.setField(activity, "connected", true);
            ReflectionHelpers.setField(activity, "foreground", true);
            if (panelMaxHz > 0f) {
                ReflectionHelpers.setField(activity, "panelMaxRefreshRate", panelMaxHz);
            }
            return new PanelFixture(activity, view, holder, true);
        }

        static PanelFixture openWithGameLayout(PreferenceConfiguration prefs, Display.Mode current,
                                               Display.Mode... modes) {
            RefreshSwitchMonitorTest.FakePanel.set(current, modes);
            Game activity = Robolectric.buildActivity(Game.class).get();
            activity.setContentView(R.layout.activity_game);
            StreamView view = activity.findViewById(R.id.surfaceView);
            view.initializeSurface(false);
            ReflectionHelpers.setField(activity, "prefConfig", prefs);
            ReflectionHelpers.setField(activity, "streamView", view);
            ReflectionHelpers.setField(activity, "renderView", view);
            ReflectionHelpers.setField(activity, "performanceOverlayView", activity.findViewById(R.id.performanceOverlay));
            ReflectionHelpers.setField(activity, "performanceOverlayScroll", activity.findViewById(R.id.performanceOverlayScroll));
            ReflectionHelpers.setField(activity, "streamMenuHint", activity.findViewById(R.id.streamMenuHint));
            ReflectionHelpers.setField(activity, "notificationOverlayView", activity.findViewById(R.id.notificationOverlay));
            return new PanelFixture(activity, view, null, false);
        }

        void prepareDisplay() {
            ReflectionHelpers.callInstanceMethod(activity.videoOutput, "prepareDisplayForRendering");
        }

        void attachSurface() {
            ReflectionHelpers.setField(activity, "videoSurface", surface);
            ReflectionHelpers.setField(activity, "surfaceCreated", true);
        }

        void vote() {
            ReflectionHelpers.callInstanceMethod(activity.videoOutput, "voteSurfaceFrameRate",
                    ReflectionHelpers.ClassParameter.from(Surface.class, surface));
        }

        @Override
        public void close() {
            if (stopKeepaliveOnClose) {
                ReflectionHelpers.setField(activity, "connected", false);
                activity.videoOutput.updateCompositorHeartbeat();
            }
            if (stopPolling) {
                ReflectionHelpers.callInstanceMethod(activity.videoOutput, "stopRefreshSwitchPolling");
                Shadows.shadowOf(Looper.getMainLooper()).idle();
            }
            RefreshSwitchMonitorTest.FakePanel.clear();
            surface.release();
            texture.release();
        }
    }

    private static void assertPassiveOverlaysNoPreference(Game activity) {
        float none = View.REQUESTED_FRAME_RATE_CATEGORY_NO_PREFERENCE;
        assertEquals(none, ((View) activity.findViewById(R.id.performanceOverlayScroll)).getRequestedFrameRate(), 0f);
        assertEquals(none, ((View) activity.findViewById(R.id.performanceOverlay)).getRequestedFrameRate(), 0f);
        assertEquals(none, ((View) activity.findViewById(R.id.performanceOverlayColumn2)).getRequestedFrameRate(), 0f);
        assertEquals(none, ((View) activity.findViewById(R.id.streamMenuHint)).getRequestedFrameRate(), 0f);
        assertEquals(none, ((View) activity.findViewById(R.id.notificationOverlay)).getRequestedFrameRate(), 0f);
        assertEquals(none, ((View) activity.findViewById(R.id.backgroundTouchView)).getRequestedFrameRate(), 0f);
        assertEquals(none, ((View) activity.findViewById(R.id.localCursor)).getRequestedFrameRate(), 0f);
        assertEquals(none, ((View) activity.findViewById(R.id.overlaySnapGuides)).getRequestedFrameRate(), 0f);
        assertEquals(none, ((View) activity.findViewById(R.id.inputOnlyStatus)).getRequestedFrameRate(), 0f);
    }

    private static void attachOverlayViews(Game activity, android.widget.FrameLayout holder) {
        android.widget.ScrollView scroll = new android.widget.ScrollView(activity);
        android.widget.LinearLayout row = new android.widget.LinearLayout(activity);
        android.widget.TextView col1 = new android.widget.TextView(activity);
        android.widget.TextView col2 = new android.widget.TextView(activity);
        col2.setId(R.id.performanceOverlayColumn2);
        row.addView(col1);
        row.addView(col2);
        scroll.addView(row);
        holder.addView(scroll);
        ReflectionHelpers.setField(activity, "performanceOverlayView", col1);
        ReflectionHelpers.setField(activity, "performanceOverlayScroll", scroll);
    }

    private static final class ContentRateRenderer extends MediaCodecDecoderRenderer {
        int contentMilliHz;

        ContentRateRenderer(Game activity, PreferenceConfiguration prefs) {
            super(activity, prefs, null, 0, false, false, "", null);
            ReflectionHelpers.setField(this, "refreshRate", prefs.fps);
            ReflectionHelpers.setField(this, "configuredFormat", MediaFormat.createVideoFormat("video/avc", 1280, 720));
        }

        @Override public int getContentRateMilliHz() {
            return contentMilliHz;
        }
    }
}
