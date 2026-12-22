package com.limelight;

import android.app.Application;
import android.content.ComponentName;
import android.graphics.drawable.ColorDrawable;
import android.os.Looper;
import android.preference.PreferenceManager;
import android.view.View;
import android.view.ViewGroup;

import com.limelight.binding.input.ControllerHandler;
import com.limelight.binding.video.MediaCodecDecoderRenderer;
import com.limelight.binding.video.MediaCodecHelper;
import com.limelight.nvstream.NvConnection;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.preferences.PreferenceConfiguration;
import com.limelight.ui.CompositorHeartbeat;
import com.limelight.ui.StreamView;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.util.concurrent.TimeUnit;

import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

/**
 * Automatic TV compositor keepalive in the stream: the dot runs in the window that holds the video while
 * keepalive is active during a stream, and stops on pause, at the stream's end and with the screen;
 * picture-in-picture and an inactive keepalive have none.
 */
@RunWith(org.robolectric.RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class,
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class GameTvDisplayCompatibilityTest {
    @After
    public void clear() {
        PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication()).edit().clear().commit();
    }

    /** A stream screen whose stream is connecting; the start is the caller's. */
    private Game connecting() {
        Game game = Robolectric.buildActivity(Game.class).get();
        game.setTheme(R.style.StreamTheme);
        game.setContentView(R.layout.activity_game);
        StreamView stream = game.findViewById(R.id.surfaceView);
        game.streamView = stream;
        game.renderView = stream;
        game.prefConfig = PreferenceConfiguration.readPreferences(game);
        NvApp app = new NvApp("Desktop", 73, false);
        ReflectionHelpers.setField(game, "app", app);
        NvConnection conn = new NvConnection(null, new ComputerDetails.AddressTuple("192.0.2.1", 47989),
                47984, "test", new StreamConfiguration.Builder().setApp(app).build(), null, null) {
            @Override public void stop() {}
        };
        ReflectionHelpers.setField(game, "conn", conn);
        // The start announces the controllers again, of which this screen has none, and starts the
        // bitrate from the decoder's format. No Shield controller service answers here.
        shadowOf(game.getApplication()).declareComponentUnbindable(
                new ComponentName("com.nvidia.blakepairing", "com.nvidia.blakepairing.AccessoryService"));
        game.controllerHandler = new ControllerHandler(game, conn, game, game.prefConfig) {
            @Override public synchronized void resendControllerArrivals() {}
        };
        ReflectionHelpers.setStaticField(MediaCodecHelper.class, "initialized", true);
        game.decoderRenderer = new MediaCodecDecoderRenderer(game, game.prefConfig, null, 0, false, false, "", null);
        // As on a real start, the screen is resumed before the stream connects.
        game.foreground = true;
        game.videoOutput.updateCompositorHeartbeat();
        assertNull("nothing before the stream", game.videoOutput.compositorHeartbeat);
        return game;
    }

    /** The real start: GameConnection.connectionStarted, as the engine calls it. Whatever it throws fails the test. */
    private static void start(Game game) {
        game.connecting = true;
        game.streamConnection.connectionStarted();
        assertFalse("the start ran past its checks", game.connecting);
        shadowOf(Looper.getMainLooper()).idle();
    }

    private Game streaming(boolean keepaliveOn) {
        Game game = connecting();
        start(game);
        assertTrue(game.connected);
        if (keepaliveOn) {
            game.videoOutput.surfaceControlKeepaliveTried = true;
            game.videoOutput.setAutoCompositorKeepalive(true);
            shadowOf(Looper.getMainLooper()).idle();
        }
        return game;
    }

    private static void idle(long ms) {
        shadowOf(Looper.getMainLooper()).idleFor(ms, TimeUnit.MILLISECONDS);
    }

    private static int color(View dot) {
        return ((ColorDrawable) dot.getBackground()).getColor();
    }

    private static View dot(Game game) {
        CompositorHeartbeat heartbeat = game.videoOutput.compositorHeartbeat;
        return heartbeat == null ? null : heartbeat.dot();
    }

    @Test
    public void cpuWarmupFollowsVisiblePlaybackIndependentlyOfCompositorPulses() {
        org.junit.Assume.assumeTrue(Runtime.getRuntime().availableProcessors() >= 2);
        Game game = connecting();
        // On Android 10 ContextCompat uses the signature permission in the merged manifest.
        shadowOf(game.getApplication()).grantPermissions(
                game.getPackageName() + ".DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION");
        game.prefConfig.decoderCpuWarmup = "light";
        try {
            start(game);
            Object warmup = ReflectionHelpers.getField(game.videoOutput, "decoderWarmup");
            Object session = ReflectionHelpers.getField(warmup, "session");
            assertFalse("waiting for video", ReflectionHelpers.getField(session, "active"));
            game.surfaceCreated = true;
            game.videoOutput.updatePlaybackState();
            assertTrue("visible stream", ReflectionHelpers.getField(session, "active"));
            game.lifecycle.onScreenOff();
            game.videoOutput.pulseCompositorKeepalive(100);
            assertFalse("screen off", ReflectionHelpers.getField(session, "active"));
            game.lifecycle.onUserPresent();
            assertTrue("unlocked", ReflectionHelpers.getField(session, "active"));
            game.onPause();
            assertFalse("paused", ReflectionHelpers.getField(session, "active"));
            game.onResume();
            assertTrue("resumed", ReflectionHelpers.getField(session, "active"));
            game.enterPictureInPictureMode(new android.app.PictureInPictureParams.Builder().build());
            game.videoOutput.updatePlaybackState();
            assertFalse("picture in picture", ReflectionHelpers.getField(session, "active"));
            game.streamConnection.stopConnection();
            assertNull(ReflectionHelpers.getField(game.videoOutput, "decoderWarmup"));
        } finally {
            game.videoOutput.stopDecoderWarmup();
        }
    }

    @Test
    public void onTheDotShowsOverTheVideoAndAlternatesEvery100Ms() {
        Game game = streaming(true);
        View dot = dot(game);
        assertNotNull("running during the stream", dot);
        assertSame("in the window that holds the video", game.renderView.getParent(), dot.getParent());
        assertEquals(View.VISIBLE, dot.getVisibility());
        int first = color(dot);
        assertEquals("escalated keepalive must use opaque VIEW_BLACK phase 1",
                CompositorHeartbeat.COLOR_PHASE_ONE, first);
        idle(CompositorHeartbeat.INTERVAL_MS);
        int second = color(dot);
        assertEquals("escalated keepalive must alternate to opaque VIEW_BLACK phase 2",
                CompositorHeartbeat.COLOR_PHASE_TWO, second);
        idle(CompositorHeartbeat.INTERVAL_MS);
        assertEquals(first, color(dot));
        assertFalse(dot.isFocusable());
        assertFalse(dot.isClickable());
        assertEquals(View.IMPORTANT_FOR_ACCESSIBILITY_NO, dot.getImportantForAccessibility());
    }

    @Test
    public void pauseStopsAndRemovesItAndResumeKeepsUnlockedKeepaliveCleared() {
        Game game = streaming(true);
        View dot = dot(game);
        game.onPause();
        assertNull(game.videoOutput.compositorHeartbeat);
        assertEquals(View.GONE, dot.getVisibility());
        shadowOf(Looper.getMainLooper()).idle();
        assertNull("gone on pause", dot.getParent());
        int paused = color(dot);
        idle(300);
        assertEquals("no tick while paused", paused, color(dot));
        game.onResume();
        assertNull("unlocked keepalive stays off after pause until re-triggered", game.videoOutput.compositorHeartbeat);
        game.videoOutput.setAutoCompositorKeepalive(true);
        shadowOf(Looper.getMainLooper()).idle();
        assertNotNull("back when auto keepalive re-engages", dot(game));
    }

    @Test
    public void inPictureInPictureThereIsNoDot() {
        Game game = connecting();
        game.enterPictureInPictureMode(new android.app.PictureInPictureParams.Builder().build());
        assertTrue(game.isInPictureInPictureMode());
        start(game);
        assertTrue(game.connected);
        game.videoOutput.setAutoCompositorKeepalive(true);
        shadowOf(Looper.getMainLooper()).idle();
        assertNull("not while the stream is in picture-in-picture", game.videoOutput.compositorHeartbeat);
        game.videoOutput.updateCompositorHeartbeat();
        assertNull(game.videoOutput.compositorHeartbeat);
    }

    @Test
    public void offOnATvThereIsNoDot() {
        shadowOf(RuntimeEnvironment.getApplication().getPackageManager())
                .setSystemFeature(android.content.pm.PackageManager.FEATURE_LEANBACK, true);
        Game game = connecting();
        ViewGroup window = (ViewGroup) game.renderView.getParent();
        int children = window.getChildCount();
        start(game);
        assertTrue(game.connected);
        assertNull(game.videoOutput.compositorHeartbeat);
        idle(300);
        assertEquals(children, window.getChildCount());
    }

    @Test
    public void theStreamsEndStopsAndRemovesIt() {
        Game game = streaming(true);
        View dot = dot(game);
        ReflectionHelpers.callInstanceMethod(game.streamConnection, "stopConnection");
        assertNull(game.videoOutput.compositorHeartbeat);
        assertEquals(View.GONE, dot.getVisibility());
        shadowOf(Looper.getMainLooper()).idle();
        assertNull("gone at the stream's end", dot.getParent());
        int ended = color(dot);
        idle(300);
        assertEquals(ended, color(dot));
    }

    @Test
    public void nothingIsLeftWhenTheScreenGoes() {
        Game game = streaming(true);
        View dot = dot(game);
        game.onDestroy();
        assertNull(game.videoOutput.compositorHeartbeat);
        assertEquals(View.GONE, dot.getVisibility());
        shadowOf(Looper.getMainLooper()).idle();
        assertNull(dot.getParent());
    }

    @Test
    public void offThereIsNoDotAndNoTicking() {
        Game game = connecting();
        ViewGroup window = (ViewGroup) game.renderView.getParent();
        int children = window.getChildCount();
        start(game);
        assertNull(game.videoOutput.compositorHeartbeat);
        idle(300);
        assertEquals(children, window.getChildCount());
        assertNull(game.videoOutput.compositorHeartbeat);
    }

    @Test
    public void autoPulseShowsBrieflyAndAutoKeepaliveHoldsUntilStopped() {
        Game game = connecting();
        start(game);
        assertNull(game.videoOutput.compositorHeartbeat);

        game.videoOutput.pulseCompositorKeepalive(500L);
        shadowOf(Looper.getMainLooper()).idle();
        assertNotNull("500 ms pulse starts keepalive", dot(game));
        idle(500);
        assertNull("pulse clears after 500 ms", game.videoOutput.compositorHeartbeat);

        game.videoOutput.setAutoCompositorKeepalive(true);
        shadowOf(Looper.getMainLooper()).idle();
        assertNotNull("auto keepalive holds on", dot(game));
        idle(2000);
        assertNotNull("auto keepalive stays active beyond pulse duration", dot(game));

        game.videoOutput.setAutoCompositorKeepalive(false);
        shadowOf(Looper.getMainLooper()).idle();
        assertNull("auto keepalive stops cleanly", game.videoOutput.compositorHeartbeat);
    }

    @Test
    public void surfaceViewTargetWaitsForSurfaceCreatedAndStopsOnDestroy() {
        Game game = connecting();
        game.streamView.initializeSurface(false);
        assertFalse(game.surfaceCreated);
        start(game);
        game.videoOutput.setAutoCompositorKeepalive(true);
        shadowOf(Looper.getMainLooper()).idle();
        assertNull("must wait until SurfaceView surfaceCreated before attaching keepalive",
                game.videoOutput.compositorHeartbeat);

        game.surfaceCreated = true;
        game.videoOutput.setAutoCompositorKeepalive(true);
        shadowOf(Looper.getMainLooper()).idle();
        assertNotNull("keepalive starts once surfaceCreated is true", game.videoOutput.compositorHeartbeat);
        assertTrue(game.videoOutput.compositorHeartbeat.running());

        game.surfaceCreated = false;
        game.videoOutput.updateCompositorHeartbeat();
        assertNull("keepalive stops cleanly when SurfaceView surface destroys",
                game.videoOutput.compositorHeartbeat);
    }

    @Test
    public void textureViewWaitsForSurfaceCreatedAndPauseClearsUnlockedAutoKeepalive() {
        Game game = connecting();
        game.streamView.initializeSurface(true);
        start(game);
        game.videoOutput.setAutoCompositorKeepalive(true);
        shadowOf(Looper.getMainLooper()).idle();
        assertNull("TextureView must wait until surfaceCreated is true",
                game.videoOutput.compositorHeartbeat);

        game.surfaceCreated = true;
        game.videoOutput.setAutoCompositorKeepalive(true);
        shadowOf(Looper.getMainLooper()).idle();
        assertNotNull(game.videoOutput.compositorHeartbeat);

        game.surfaceCreated = false;
        game.videoOutput.updateCompositorHeartbeat();
        assertNull(game.videoOutput.compositorHeartbeat);

        game.surfaceCreated = true;
        game.videoOutput.setAutoCompositorKeepalive(true);
        shadowOf(Looper.getMainLooper()).idle();
        assertNotNull(game.videoOutput.compositorHeartbeat);

        game.onPause();
        assertNull("pause clears unlocked keepalive synchronously", game.videoOutput.compositorHeartbeat);
        assertFalse("pause resets surfaceControlKeepaliveTried for unlocked probe",
                game.videoOutput.surfaceControlKeepaliveTried);
        game.onResume();
        assertNull("unlocked keepalive does not resume after pause", game.videoOutput.compositorHeartbeat);

        // Next Stage 2 probe after pause/resume must still try the silent stream keepalive first.
        game.videoOutput.setAutoCompositorKeepalive(true);
        shadowOf(Looper.getMainLooper()).idle();
        assertFalse("pause must not cause premature escalation to 100 ms View fallback",
                game.videoOutput.autoCompositorViewFallback);
    }

    @Test
    public void rememberedTargetRequiresADirectCallbackListenerAndMatchesTheStream() {
        Game game = connecting();
        MediaCodecDecoderRenderer renderer = game.decoderRenderer;
        ReflectionHelpers.setField(renderer, "activeDecoderName", "c2.test.hevc");
        assertNull(renderer.directCompositorTarget());
        Object session = ReflectionHelpers.getField(renderer, "session");
        ReflectionHelpers.setField(session, "frameRenderedListenerSet", true);
        String hevc = renderer.directCompositorTarget();
        assertNotNull(hevc);
        ReflectionHelpers.setField(renderer, "initialWidth", 1920);
        assertNotEquals(hevc, renderer.directCompositorTarget());
        String fullHd = renderer.directCompositorTarget();
        ReflectionHelpers.setField(renderer, "activeDecoderName", "c2.test.avc");
        assertNotEquals(fullHd, renderer.directCompositorTarget());
        ReflectionHelpers.setField(renderer, "streamFrameRateMilliHz", 120000);
        ReflectionHelpers.setField(renderer, "vsyncIntervalNs", 16_666_667L);
        assertNull("above display refresh", renderer.directCompositorTarget());
    }

    @Test
    public void failedRememberedLayerClearsItsRecordAndLeavesTheNormalFirstAttemptAvailable() {
        Game game = connecting();
        game.streamView.initializeSurface(false);
        game.surfaceCreated = true;
        game.tombstonePrefs = game.getSharedPreferences("DecoderTombstone", 0);
        start(game);
        long now = System.currentTimeMillis();
        TvCompositorHistory.recordRecovery(game.tombstonePrefs, "target", now - 2);
        TvCompositorHistory.recordRecovery(game.tombstonePrefs, "target", now - 1);
        assertTrue(TvCompositorHistory.proven(game.tombstonePrefs, "target", now));
        // An unattached SurfaceView cannot sustain a transparent child layer.
        game.videoOutput.setAutoCompositorKeepalive(true);
        GameVideoRefresh refresh = game.videoOutput.refresh;
        ReflectionHelpers.setField(refresh, "callbackProbeTarget", "target");
        ReflectionHelpers.setField(refresh, "rememberedProbe", true);
        ReflectionHelpers.callInstanceMethod(refresh, "checkCompositorWatch");
        assertFalse(TvCompositorHistory.proven(game.tombstonePrefs, "target", now));
        assertNull(game.videoOutput.compositorHeartbeat);
        game.videoOutput.setAutoCompositorKeepalive(true);
        assertFalse(game.videoOutput.autoCompositorViewFallback);
        game.videoOutput.clearAutoCompositorKeepalive();
    }

    @Test
    @SuppressWarnings({"unchecked", "rawtypes"})
    public void stopThenSecondKeepOnEscalatesFromSurfaceControlTo100MsViewBlack() throws Exception {
        Game game = connecting();
        game.streamView.initializeSurface(false);
        game.surfaceCreated = true;
        start(game);

        // First auto keepalive attempt starts in stream mode (SurfaceControl on Android TV 14+).
        game.videoOutput.setAutoCompositorKeepalive(true);
        shadowOf(Looper.getMainLooper()).idle();
        CompositorHeartbeat first = game.videoOutput.compositorHeartbeat;
        assertNotNull("first auto KeepOn starts keepalive", first);
        assertFalse("first attempt does not start in escalated 100 ms View fallback",
                game.videoOutput.autoCompositorViewFallback);

        // Simulate Android TV 14+ where the first auto keepalive succeeded in SurfaceControl mode.
        Class<?> modeClass = Class.forName("com.limelight.ui.CompositorHeartbeat$Mode");
        Object scMode = Enum.valueOf((Class<Enum>) modeClass, "SURFACE_CONTROL_CLEAR");
        ReflectionHelpers.setField(first, "mode", scMode);
        assertTrue(first.usesSurfaceControl());

        // CompositorWatch emits Stop when SurfaceControl keepalive fails to prevent HWC freezes.
        game.videoOutput.setAutoCompositorKeepalive(false);
        shadowOf(Looper.getMainLooper()).idle();
        assertNull("Stop tears down first keepalive", game.videoOutput.compositorHeartbeat);
        assertTrue("surfaceControlKeepaliveTried must survive setAutoCompositorKeepalive(false)",
                game.videoOutput.surfaceControlKeepaliveTried);

        // Second KeepOn retry must escalate to the 100 ms opaque 1 dp VIEW_BLACK keepalive.
        game.videoOutput.setAutoCompositorKeepalive(true);
        shadowOf(Looper.getMainLooper()).idle();
        CompositorHeartbeat second = game.videoOutput.compositorHeartbeat;
        assertNotNull("second KeepOn starts escalated keepalive", second);
        assertTrue("second KeepOn sets autoCompositorViewFallback",
                game.videoOutput.autoCompositorViewFallback);
        assertFalse("escalated keepalive must use View fallback instead of SurfaceControl",
                second.usesSurfaceControl());
        ViewGroup holder = (ViewGroup) game.renderView.getParent();
        assertTrue("escalated keepalive must be 100 ms VIEW_BLACK",
                second.matchesStreamTarget(holder, game.renderView.getSurfaceView(), true));
        View escalatedDot = dot(game);
        assertNotNull("escalated View keepalive attaches opaque dot", escalatedDot);
        assertEquals("escalated View keepalive must use opaque VIEW_BLACK phase 1",
                CompositorHeartbeat.COLOR_PHASE_ONE, color(escalatedDot));
        idle(CompositorHeartbeat.INTERVAL_MS);
        assertEquals("escalated View keepalive ticks every 100 ms to VIEW_BLACK phase 2",
                CompositorHeartbeat.COLOR_PHASE_TWO, color(escalatedDot));

        // Full session clear resets escalation state for the next stream.
        game.videoOutput.clearAutoCompositorKeepalive();
        shadowOf(Looper.getMainLooper()).idle();
        assertNull(game.videoOutput.compositorHeartbeat);
        assertFalse(game.videoOutput.surfaceControlKeepaliveTried);
        assertFalse(game.videoOutput.autoCompositorViewFallback);
    }

    @Test
    public void debugCompositorPropertyForcesOffSc10AndView10() {
        try {
            org.robolectric.shadows.ShadowSystemProperties.override("debug.nightjar.compositor", "off");
            Game offGame = streaming(false);
            offGame.videoOutput.setAutoCompositorKeepalive(true);
            shadowOf(Looper.getMainLooper()).idle();
            assertEquals("off", offGame.videoOutput.compositorDebugMode());
            assertNull("debug.nightjar.compositor=off must suppress keepalive",
                    offGame.videoOutput.compositorHeartbeat);

            org.robolectric.shadows.ShadowSystemProperties.override("debug.nightjar.compositor", "sc10");
            Game sc10Game = streaming(false);
            sc10Game.videoOutput.updateCompositorHeartbeat();
            shadowOf(Looper.getMainLooper()).idle();
            assertEquals("sc10", sc10Game.videoOutput.compositorDebugMode());
            assertNotNull(sc10Game.videoOutput.compositorHeartbeat);
            assertTrue(sc10Game.videoOutput.compositorHeartbeat.describe().contains("100 ms"));

            org.robolectric.shadows.ShadowSystemProperties.override("debug.nightjar.compositor", "view10");
            Game view10Game = streaming(false);
            view10Game.videoOutput.updateCompositorHeartbeat();
            shadowOf(Looper.getMainLooper()).idle();
            assertEquals("view10", view10Game.videoOutput.compositorDebugMode());
            assertNotNull(view10Game.videoOutput.compositorHeartbeat);
            assertTrue(view10Game.videoOutput.compositorHeartbeat.describe().startsWith("view_black"));
            assertTrue(view10Game.videoOutput.compositorHeartbeat.describe().contains("100 ms"));
        } finally {
            org.robolectric.shadows.ShadowSystemProperties.reset();
        }
    }
}
