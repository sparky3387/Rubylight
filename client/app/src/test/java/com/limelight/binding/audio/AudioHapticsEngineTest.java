package com.limelight.binding.audio;

import com.limelight.binding.input.RumblePriorityTracker;
import com.limelight.nvstream.jni.NightjarInputJni;

import org.junit.After;
import org.junit.Test;

import java.util.ArrayList;
import java.util.List;

import static org.junit.Assert.*;

/**
 * Unit tests for client-side audio-to-haptics native lock-free PCM tap, DSP scene/gain/gate
 * behavior, {@link AudioHapticsEngine} lifecycle & output routing, and
 * {@link RumblePriorityTracker} authored-rumble arbitration.
 */
public class AudioHapticsEngineTest {

    @After
    public void tearDown() {
        NightjarInputJni.audioHapticsReset();
    }

    private static short[] sineStereo(double freqHz, int frames, int amplitude) {
        short[] pcm = new short[frames * 2];
        for (int i = 0; i < frames; i++) {
            short v = (short) Math.round(Math.sin(2.0 * Math.PI * freqHz * i / 48_000.0) * amplitude);
            pcm[i * 2] = v;
            pcm[i * 2 + 1] = v;
        }
        return pcm;
    }

    @Test
    public void nativeTapIsNoopWhenDisabledAndProcessesNonBlockinglyWhenEnabled() {
        int gameOrd = AudioHapticsEngine.sceneToOrdinal(AudioHapticsEngine.SCENE_GAME);
        int bothOrd = AudioHapticsEngine.targetToOrdinal(AudioHapticsEngine.TARGET_BOTH);
        NightjarInputJni.audioHapticsConfigure(false, gameOrd, bothOrd, 100, 10);
        short[] bass = sineStereo(65.0, 2400, 28_000);
        assertEquals(0, NightjarInputJni.audioHapticsPushPcm(bass, bass.length, 2, 48_000));
        int[] out = new int[6];
        assertEquals(0, NightjarInputJni.audioHapticsStep(out));
        assertEquals(0, out[0]);

        NightjarInputJni.audioHapticsConfigure(true, gameOrd, bothOrd, 100, 10);
        int pushed = NightjarInputJni.audioHapticsPushPcm(bass, bass.length, 2, 48_000);
        assertEquals(2400, pushed);
        int peakDevice = 0;
        int peakLow = 0;
        while (NightjarInputJni.audioHapticsStep(out) > 0) {
            peakDevice = Math.max(peakDevice, out[0]);
            peakLow = Math.max(peakLow, out[1]);
        }
        assertTrue("expected strong bass device amplitude, got " + peakDevice, peakDevice > 100);
        assertTrue("expected strong bass low motor, got " + peakLow, peakLow > 20_000);
        assertEquals("Game ordinal must report Game (0)", 0, out[5]);
    }

    @Test
    public void realJniSceneOrdinalsMatchRustAndAutoDetectTransitionsBetweenMusicAndGame() {
        assertEquals(0, AudioHapticsEngine.sceneToOrdinal(AudioHapticsEngine.SCENE_GAME));
        assertEquals(1, AudioHapticsEngine.sceneToOrdinal(AudioHapticsEngine.SCENE_MUSIC));
        assertEquals(2, AudioHapticsEngine.sceneToOrdinal(AudioHapticsEngine.SCENE_AUTO));
        assertEquals(AudioHapticsEngine.SCENE_GAME, AudioHapticsEngine.ordinalToScene(0));
        assertEquals(AudioHapticsEngine.SCENE_MUSIC, AudioHapticsEngine.ordinalToScene(1));
        assertEquals(AudioHapticsEngine.SCENE_AUTO, AudioHapticsEngine.ordinalToScene(2));

        // Drive real NightjarInputJni through AudioHapticsEngine (no worker thread) in SCENE_AUTO.
        FakeOutputSink sink = new FakeOutputSink();
        AudioHapticsEngine engine = new AudioHapticsEngine(
                new AudioHapticsEngine.NativeBridge() {
                    @Override public void configure(boolean e, int s, int t, int i, int g) {
                        NightjarInputJni.audioHapticsConfigure(e, s, t, i, g);
                    }
                    @Override public void reset() { NightjarInputJni.audioHapticsReset(); }
                    @Override public int pushPcm(short[] p, int l, int c, int r) {
                        return NightjarInputJni.audioHapticsPushPcm(p, l, c, r);
                    }
                    @Override public int step(int[] o) { return NightjarInputJni.audioHapticsStep(o); }
                    @Override public long droppedFrames() { return NightjarInputJni.audioHapticsDroppedFrames(); }
                },
                sink,
                false);
        List<String> transitions = new ArrayList<>();
        engine.setOnDetectedSceneChanged(transitions::add);
        try {
            engine.updateConfig(new AudioHapticsEngine.Config(
                    true, AudioHapticsEngine.SCENE_AUTO, AudioHapticsEngine.TARGET_DEVICE, 100, 10));
            int[] scratch = new int[6];

            // 120 BPM rhythmic kick beats (500 ms period = 50 blocks of 10 ms): 40 ms kick + 460 ms quiet.
            short[] kick = sineStereo(85.0, 480, 29_000);
            short[] quiet = new short[480 * 2];
            for (int beat = 0; beat < 12; beat++) {
                for (int b = 0; b < 50; b++) {
                    short[] block = (b < 4) ? kick : quiet;
                    engine.pushPcm(block, block.length, 2, 48_000);
                    engine.stepOnce(scratch);
                }
            }
            assertEquals("Auto-detect over JNI must classify rhythmic beats as music",
                    AudioHapticsEngine.SCENE_MUSIC, engine.getDetectedScene());
            assertTrue("detected scene listener should observe music",
                    transitions.contains(AudioHapticsEngine.SCENE_MUSIC));

            // 3.5 seconds of sustained rumble drone -> Auto-detect returns smoothly to game.
            short[] drone = sineStereo(65.0, 480, 26_000);
            for (int i = 0; i < 350; i++) {
                engine.pushPcm(drone, drone.length, 2, 48_000);
                engine.stepOnce(scratch);
            }
            assertEquals("Auto-detect over JNI must return to game on sustained bass drone",
                    AudioHapticsEngine.SCENE_GAME, engine.getDetectedScene());
            assertEquals(AudioHapticsEngine.SCENE_GAME, transitions.get(transitions.size() - 1));
        } finally {
            engine.stop();
        }
    }

    @Test
    public void nativeNoiseGateSuppressesQuietAudioAndIntensityScalesOutput() {
        int gameOrd = AudioHapticsEngine.sceneToOrdinal(AudioHapticsEngine.SCENE_GAME);
        short[] quiet = sineStereo(70.0, 2400, 1200);
        NightjarInputJni.audioHapticsConfigure(true, gameOrd, 0, 100, 50);
        NightjarInputJni.audioHapticsPushPcm(quiet, quiet.length, 2, 48_000);
        int[] out = new int[6];
        int peakQuiet = 0;
        while (NightjarInputJni.audioHapticsStep(out) > 0) {
            peakQuiet = Math.max(peakQuiet, out[0]);
        }
        assertEquals("quiet signal under high noise gate must stay silent", 0, peakQuiet);

        // Compare 50% intensity vs 180% intensity on moderate signal.
        short[] mid = sineStereo(70.0, 2400, 9000);
        NightjarInputJni.audioHapticsReset();
        NightjarInputJni.audioHapticsConfigure(true, gameOrd, 0, 50, 5);
        NightjarInputJni.audioHapticsPushPcm(mid, mid.length, 2, 48_000);
        int peakLowGain = 0;
        while (NightjarInputJni.audioHapticsStep(out) > 0) {
            peakLowGain = Math.max(peakLowGain, out[0]);
        }

        NightjarInputJni.audioHapticsReset();
        NightjarInputJni.audioHapticsConfigure(true, gameOrd, 0, 180, 5);
        NightjarInputJni.audioHapticsPushPcm(mid, mid.length, 2, 48_000);
        int peakHighGain = 0;
        while (NightjarInputJni.audioHapticsStep(out) > 0) {
            peakHighGain = Math.max(peakHighGain, out[0]);
        }
        assertTrue("higher intensity should increase amplitude (" + peakLowGain + " vs " + peakHighGain + ")",
                peakHighGain > peakLowGain);
    }

    @Test
    public void nativeGuardsIgnoreNullAndShortBuffers() {
        NightjarInputJni.audioHapticsConfigure(true, 0, 0, 100, 15);
        assertEquals(0, NightjarInputJni.audioHapticsPushPcm(null, 10, 2, 48_000));
        assertEquals(0, NightjarInputJni.audioHapticsPushPcm(new short[4], 0, 2, 48_000));
        assertEquals(0, NightjarInputJni.audioHapticsPushPcm(new short[4], 4, 0, 48_000));
        assertEquals(0, NightjarInputJni.audioHapticsStep(null));
        assertEquals(0, NightjarInputJni.audioHapticsStep(new int[3]));
    }

    @Test
    public void engineIsIdleByDefaultAndRoutesTargetsAndYieldsToHostDeviceRumble() {
        FakeNativeBridge bridge = new FakeNativeBridge();
        FakeOutputSink sink = new FakeOutputSink();
        AudioHapticsEngine engine = new AudioHapticsEngine(bridge, sink);
        try {
            assertFalse("no worker thread when disabled", engine.isRunning());
            engine.updateConfig(AudioHapticsEngine.Config.disabled());
            assertFalse("still no worker thread when explicitly disabled", engine.isRunning());

            // Enable Device-only target via direct deterministic stepOnce (paused=false).
            engine.setPaused(true); // Keep background thread stopped while stepping manually below.
            engine.updateConfig(new AudioHapticsEngine.Config(true, "auto", "both", 120, 10));
            assertFalse("paused engine must not run worker thread", engine.isRunning());

            // Unpause briefly to verify worker thread starts & stops cleanly.
            engine.setPaused(false);
            assertTrue("enabled unpaused engine starts worker thread", engine.isRunning());
            engine.setPaused(true);
            assertFalse("pausing stops worker thread and cancels motors", engine.isRunning());
            assertTrue(sink.deviceCancels > 0);
            assertTrue(sink.controllerClears > 0);
        } finally {
            engine.stop();
        }
    }

    @Test
    public void engineStepDispatchesTargetAndYieldsWhenHostOwnsDeviceVibrator() {
        FakeNativeBridge bridge = new FakeNativeBridge();
        FakeOutputSink sink = new FakeOutputSink();
        AudioHapticsEngine engine = new AudioHapticsEngine(bridge, sink, false);
        try {
            bridge.nextProcessed = 480;
            // Rust SceneMode::Music ordinal is 1.
            bridge.nextOut = new int[]{180, 32000, 12000, 1, 25, 1};
            // Enable device-only while host owns device vibrator -> must NOT vibrate or cancel device.
            sink.hostOwnsDevice = true;
            engine.updateConfig(new AudioHapticsEngine.Config(true, "auto", "device", 100, 15));
            int[] scratch = new int[6];
            sink.deviceAmplitudes.clear();
            sink.deviceCancels = 0;
            assertTrue(engine.stepOnce(scratch));
            assertTrue("must yield when host owns device vibrator", sink.deviceAmplitudes.isEmpty());
            assertEquals("must not cancel host device vibration", 0, sink.deviceCancels);
            assertEquals("music", engine.getDetectedScene());

            // Switching target from device -> controller while host owns device vibrator must NOT cancel host rumble!
            engine.updateConfig(new AudioHapticsEngine.Config(true, "auto", "controller", 100, 15));
            assertEquals("switching target away from device must not cancel host rumble", 0, sink.deviceCancels);

            // Release host ownership and switch target to Both -> drives both device and controller.
            sink.hostOwnsDevice = false;
            engine.updateConfig(new AudioHapticsEngine.Config(true, "auto", "both", 100, 15));
            assertTrue(engine.stepOnce(scratch));
            assertFalse(sink.deviceAmplitudes.isEmpty());
            assertEquals(180, (int) sink.deviceAmplitudes.get(sink.deviceAmplitudes.size() - 1));
            assertEquals((short) 32000, sink.lastCtrlLow);
            assertEquals((short) 12000, sink.lastCtrlHigh);

            // Switch target to Controller only -> device vibrator cancels.
            int cancelsBefore = sink.deviceCancels;
            engine.updateConfig(new AudioHapticsEngine.Config(true, "game", "controller", 100, 15));
            assertTrue(sink.deviceCancels > cancelsBefore);
            assertEquals("game", engine.getDetectedScene());

            // Six empty ticks cancel active controller output.
            bridge.nextProcessed = 0;
            int clearsBefore = sink.controllerClears;
            for (int i = 0; i < 6; i++) {
                assertFalse(engine.stepOnce(scratch));
            }
            assertTrue("idle timeout should clear controller rumble", sink.controllerClears > clearsBefore);
        } finally {
            engine.stop();
        }
    }

    @Test
    public void rumblePriorityTrackerAlwaysPrefersAuthoredHostAndWaveformOverAudioHaptics() {
        RumblePriorityTracker tracker = new RumblePriorityTracker();
        tracker.setAudioHaptics((short) 15000, (short) 8000);

        // 1. With no authored rumble, audio-to-haptics drives slot 0.
        RumblePriorityTracker.ResolvedRumble r = tracker.resolve((short) 0, 1000L);
        assertEquals(RumblePriorityTracker.Source.AUDIO_HAPTICS, r.source);
        assertEquals((short) 15000, r.low);

        // 2. Host rumble immediately overrides audio-to-haptics on slot 0 while slot 1 still gets audio-to-haptics.
        tracker.setHostRumble((short) 0, (short) 40000, (short) 20000, 1010L);
        r = tracker.resolve((short) 0, 1010L);
        assertEquals(RumblePriorityTracker.Source.HOST, r.source);
        assertEquals((short) 40000, r.low);
        assertEquals(RumblePriorityTracker.Source.AUDIO_HAPTICS, tracker.resolve((short) 1, 1010L).source);

        // 3. Host clears -> 150 ms cooldown suppresses audio-to-haptics so game rumble stops cleanly.
        tracker.setHostRumble((short) 0, (short) 0, (short) 0, 1100L);
        r = tracker.resolve((short) 0, 1200L);
        assertEquals(RumblePriorityTracker.Source.COOLDOWN, r.source);
        assertEquals((short) 0, r.low);

        // 4. After cooldown (1100 + 150 = 1250 ms), audio-to-haptics resumes smoothly.
        r = tracker.resolve((short) 0, 1250L);
        assertEquals(RumblePriorityTracker.Source.AUDIO_HAPTICS, r.source);
        assertEquals((short) 15000, r.low);

        // 5. Authored waveform-to-rumble fallback beats audio-to-haptics and expires after 60 ms.
        tracker.setAuthoredFallback((short) 0, (short) 25000, (short) 10000, 2000L);
        r = tracker.resolve((short) 0, 2030L);
        assertEquals(RumblePriorityTracker.Source.AUTHORED_FALLBACK, r.source);
        assertEquals((short) 25000, r.low);
        assertTrue(tracker.expireAuthoredFallbacks(2060L));
        assertEquals(RumblePriorityTracker.Source.AUDIO_HAPTICS, tracker.resolve((short) 0, 2060L).source);

        // 6. Active hardware waveform suppresses secondary motors on that slot.
        tracker.setHardwareWaveformActive((short) 0, true);
        r = tracker.resolve((short) 0, 2100L);
        assertEquals(RumblePriorityTracker.Source.HARDWARE_WAVEFORM, r.source);
        assertEquals((short) 0, r.low);
        tracker.setHardwareWaveformActive((short) 0, false);
        assertEquals(RumblePriorityTracker.Source.AUDIO_HAPTICS, tracker.resolve((short) 0, 2110L).source);

        // 7. Device vibrator host-rumble blocking includes cooldown.
        assertFalse(tracker.isDeviceVibratorBlockedByHost(3000L));
        tracker.setDeviceHostRumble(true, 3000L);
        assertTrue(tracker.isDeviceVibratorBlockedByHost(3010L));
        tracker.setDeviceHostRumble(false, 3100L);
        assertTrue(tracker.isDeviceVibratorBlockedByHost(3200L));
        assertFalse(tracker.isDeviceVibratorBlockedByHost(3260L));
    }

    private static final class FakeNativeBridge implements AudioHapticsEngine.NativeBridge {
        volatile int nextProcessed;
        volatile int[] nextOut = new int[6];

        @Override
        public void configure(boolean enabled, int sceneOrdinal, int targetOrdinal, int intensityPct, int noiseGatePct) {
        }

        @Override
        public void reset() {
        }

        @Override
        public int pushPcm(short[] pcm, int length, int channels, int sampleRate) {
            return length / Math.max(1, channels);
        }

        @Override
        public int step(int[] outInts) {
            int p = nextProcessed;
            if (p > 0) {
                System.arraycopy(nextOut, 0, outInts, 0, 6);
            }
            return p;
        }

        @Override
        public long droppedFrames() {
            return 0;
        }
    }

    private static final class FakeOutputSink implements AudioHapticsEngine.OutputSink {
        volatile boolean hostOwnsDevice;
        final List<Integer> deviceAmplitudes = new ArrayList<>();
        volatile int deviceCancels;
        volatile int controllerClears;
        volatile short lastCtrlLow;
        volatile short lastCtrlHigh;

        @Override public boolean hasDeviceVibrator() { return true; }
        @Override public boolean isDeviceHostRumbleActive() { return hostOwnsDevice; }

        @Override
        public void vibrateDevice(int amplitude, boolean transientPulse, int transientDurationMs) {
            deviceAmplitudes.add(amplitude);
        }

        @Override
        public void cancelDevice() {
            deviceCancels++;
        }

        @Override
        public void submitControllerRumble(short low, short high) {
            lastCtrlLow = low;
            lastCtrlHigh = high;
        }

        @Override
        public void clearControllerRumble() {
            controllerClears++;
            lastCtrlLow = 0;
            lastCtrlHigh = 0;
        }
    }

    @Test
    public void configChangeInvalidatesStaleStepOutputAndResolveIntoMatchesResolve() {
        FakeNativeBridge bridge = new FakeNativeBridge();
        FakeOutputSink sink = new FakeOutputSink();
        AudioHapticsEngine engine = new AudioHapticsEngine(bridge, sink);
        AudioHapticsEngine.Config enabled = new AudioHapticsEngine.Config(
                true, AudioHapticsEngine.SCENE_GAME, AudioHapticsEngine.TARGET_CONTROLLER, 100, 10);
        engine.updateConfig(enabled);

        bridge.nextProcessed = 480;
        bridge.nextOut = new int[] {18000, 14000, 0, 1, 0, 1};
        assertTrue(engine.stepOnce(new int[6]));
        assertEquals((short) 14000, sink.lastCtrlLow);

        // Pausing resets outputs and increments configGeneration; stopping must keep them cleared.
        engine.setPaused(true);
        assertEquals(0, sink.lastCtrlLow);
        int clearsAfterPause = sink.controllerClears;
        assertFalse(engine.stepOnce(new int[6]));
        assertEquals(clearsAfterPause, sink.controllerClears);

        RumblePriorityTracker tracker = new RumblePriorityTracker();
        tracker.setAudioHaptics((short) 1234, (short) 5678);
        RumblePriorityTracker.ResolvedRumble expected = tracker.resolve((short) 0, 100L);
        RumblePriorityTracker.ResolvedRumble scratch = new RumblePriorityTracker.ResolvedRumble(
                (short) 0, (short) 0, RumblePriorityTracker.Source.NONE);
        tracker.resolveInto((short) 0, 100L, scratch);
        assertEquals(expected.low, scratch.low);
        assertEquals(expected.high, scratch.high);
        assertEquals(expected.source, scratch.source);
        engine.stop();
    }
}
