package com.limelight.binding.audio;

import android.app.Application;
import android.content.Context;
import android.content.ContextWrapper;
import android.media.AudioAttributes;
import android.media.AudioDeviceInfo;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioTrack;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.util.ArrayList;
import java.util.List;

import static org.junit.Assert.*;

/**
 * Unit tests for {@link AndroidAudioRenderer} AudioTrack setup, equalizer session reattachment,
 * surround buffer floors, route diagnostics, and AC3/E-AC3 passthrough playback.
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class,
        shadows = com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class AndroidAudioOutputTest {
    // A real renderer whose output can be made to refuse new tracks, as during a route change.
    private static final class UnavailableOutput extends AndroidAudioRenderer {
        int refusedTracks;
        int rateReads, rate = 44100, routedType = -1, pendingMs;
        int perfMode = AudioBufferPolicy.PERF_NONE, burst = 192;
        long now = 1000;
        int[][] attached = new int[0][];

        @Override int nativeOutputRate() {
            rateReads++;
            return rate;
        }

        @Override int routedTrackType() {
            return routedType;
        }

        @Override int[][] attachedOutputs() {
            return attached;
        }

        int measuredLatencyMs;

        @Override int measuredLatencyMillis() {
            return measuredLatencyMs;
        }

        // Thrown once a track exists, as when the framework fails it before it plays.
        RuntimeException trackFailure;

        @Override int trackPerformanceMode() {
            if (trackFailure != null) throw trackFailure;
            return perfMode;
        }

        @Override int outputFramesPerBuffer() {
            return burst;
        }

        @Override int pendingAudioMs() {
            return pendingMs;
        }

        // The framework minimum in bytes; negative asks the platform.
        int minBytes = -1;
        boolean passthroughPcm;

        @Override int minBufferBytes() {
            return minBytes >= 0 ? minBytes : super.minBufferBytes();
        }

        @Override boolean isPassthroughPcm() {
            return passthroughPcm;
        }

        @Override long uptimeMillis() {
            return now;
        }

        UnavailableOutput(Context context) {
            super(context, true, null);
        }

        @Override AudioTrack createAudioTrack(int channelConfig, int sampleRate, int bufferSize, boolean lowLatency) {
            if (refusedTracks > 0) {
                refusedTracks--;
                throw new UnsupportedOperationException("No audio output available");
            }
            return super.createAudioTrack(channelConfig, sampleRate, bufferSize, lowLatency);
        }
    }

    private static String audioReport() {
        return ReflectionHelpers.getStaticField(com.limelight.utils.ProblemReport.class, "audioDiagnostics");
    }

    private static final com.limelight.nvstream.jni.MoonBridge.AudioConfiguration STEREO =
            new com.limelight.nvstream.jni.MoonBridge.AudioConfiguration(2, 0x3);

    @Test public void equalizersReattachAfterARecreationThatFirstFailed() {
        List<String> effectSessions = new ArrayList<>();
        Context context = new ContextWrapper(RuntimeEnvironment.getApplication()) {
            @Override public void sendBroadcast(android.content.Intent intent) {
                effectSessions.add(intent.getAction().endsWith("OPEN_AUDIO_EFFECT_CONTROL_SESSION") ? "open" : "close");
            }
        };
        UnavailableOutput renderer = new UnavailableOutput(context);
        assertEquals(0, renderer.setup(new com.limelight.nvstream.jni.MoonBridge.AudioConfiguration(2, 0x3), 48000, 240));
        renderer.start();
        assertEquals(List.of("open"), effectSessions);

        // The output is gone: every attempt to build a new track fails, so audio stays down for now.
        renderer.refusedTracks = Integer.MAX_VALUE;
        assertFalse(renderer.recreateAudioTrack());
        assertEquals(List.of("open", "close"), effectSessions);
        // A second later the output is back.
        renderer.refusedTracks = 0;
        assertTrue(renderer.recreateAudioTrack());
        assertEquals("The equalizer session must follow the replacement track",
                List.of("open", "close", "open"), effectSessions);

        // A stopped stream does not ask for effects again.
        renderer.stop();
        assertTrue(renderer.recreateAudioTrack());
        assertEquals(List.of("open", "close", "open", "close"), effectSessions);
        renderer.cleanup();
    }

    @Test public void noTrackLeavesNoReserveForTheLateBound() {
        UnavailableOutput renderer = new UnavailableOutput(RuntimeEnvironment.getApplication());
        assertEquals(0, renderer.setup(STEREO, 48000, 240));
        assertTrue((int) ReflectionHelpers.getField(renderer, "reserveFrames") > 0);
        // Every track is built and sized, then fails before it plays: the reserve it was given goes too.
        renderer.trackFailure = new IllegalStateException("track died");
        assertFalse(renderer.recreateAudioTrack());
        assertEquals(0, (int) ReflectionHelpers.getField(renderer, "reserveFrames"));
        renderer.cleanup();
    }

    @Test public void reportReadsTheNativeRateOnceAndFollowsTheRecreatedOutput() {
        UnavailableOutput renderer = new UnavailableOutput(RuntimeEnvironment.getApplication());
        renderer.routedType = AudioDeviceInfo.TYPE_BLUETOOTH_A2DP;
        renderer.attached = new int[][] {{1, AudioDeviceInfo.TYPE_BUILTIN_SPEAKER}, {7, AudioDeviceInfo.TYPE_BLUETOOTH_A2DP}};
        assertEquals(0, renderer.setup(STEREO, 48000, 240));
        // One read for the AAudio decision, reused by the track; reports must not ask again.
        assertEquals(1, renderer.rateReads);
        for (int i = 0; i < 3; i++) renderer.outputDetails();
        assertEquals(1, renderer.rateReads);
        assertTrue(audioReport(), audioReport().contains("nativeRate=44100"));
        assertTrue(audioReport(), audioReport().contains("route=bluetooth-a2dp"));
        assertFalse("only the routed device is named", audioReport().contains("speaker"));

        // The output moved and the track was rebuilt: both values are read again.
        renderer.rate = 48000;
        renderer.routedType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER;
        assertTrue(renderer.recreateAudioTrack());
        assertEquals(2, renderer.rateReads);
        assertTrue(audioReport(), audioReport().contains("nativeRate=48000"));
        assertTrue(audioReport(), audioReport().contains("route=speaker"));
        renderer.cleanup();
    }

    @Test public void reportNamesTheGrantedPathAndTheBufferFloor() {
        // #15: the fast path was denied, so the track runs on the normal mixer at the framework minimum.
        UnavailableOutput renderer = new UnavailableOutput(RuntimeEnvironment.getApplication());
        renderer.rate = 48000;
        int minFrames = AudioTrack.getMinBufferSize(48000, android.media.AudioFormat.CHANNEL_OUT_STEREO,
                android.media.AudioFormat.ENCODING_PCM_16BIT) / 4;
        assertEquals(0, renderer.setup(STEREO, 48000, 240));
        assertTrue(audioReport(), audioReport().contains("perfMode=none"));
        assertTrue(audioReport(), audioReport().contains("outputBurst=192"));
        assertTrue(audioReport(), audioReport().contains("minBufferFrames=" + minFrames));
        assertTrue(audioReport(), audioReport().contains("floorFrames=" + Math.max(480, minFrames)));
        renderer.cleanup();

        // A granted fast path keeps the two-packet floor.
        renderer = new UnavailableOutput(RuntimeEnvironment.getApplication());
        renderer.rate = 48000;
        renderer.perfMode = AudioBufferPolicy.PERF_LOW_LATENCY;
        assertEquals(0, renderer.setup(STEREO, 48000, 240));
        assertTrue(audioReport(), audioReport().contains("perfMode=lowLatency"));
        assertTrue(audioReport(), audioReport().contains("floorFrames=480"));
        renderer.cleanup();
    }

    // With effects on (or before Android 12L), surround takes AudioTrack. Multichannel tracks never
    // request PERFORMANCE_MODE_LOW_LATENCY, allocate at max(bufferSize, minBufferBytes) aligned to
    // frame size without inflating capacity, and never shrink below capacity via setBufferSizeInFrames().
    @Test public void surroundTracksRefusedTheFastPathKeepTheirMinimumAndSizeBytesPerChannel() {
        int[][] layouts = {{6, 0x3F}, {8, 0x63F}};
        for (int[] layout : layouts) {
            int channels = layout[0];
            UnavailableOutput renderer = new UnavailableOutput(RuntimeEnvironment.getApplication());
            renderer.rate = 48000;
            renderer.minBytes = 3844 * channels * 2;
            assertEquals(0, renderer.setup(new com.limelight.nvstream.jni.MoonBridge.AudioConfiguration(channels, layout[1]),
                    48000, 240));
            String report = audioReport();
            assertTrue(report, report.contains("channels=" + channels + ","));
            assertTrue(report, report.contains("bufferBytes=" + 3844 * channels * 2 + ","));
            assertTrue(report, report.contains("lowLatency=false"));
            assertTrue(report, report.contains("perfMode=none"));
            assertTrue(report, report.contains("minBufferFrames=3844"));
            assertTrue(report, report.contains("floorFrames=3844"));
            assertTrue(report, report.contains("nativeRate=48000"));
            assertNull("multichannel tracks disable dynamic buffer shrinking",
                    ReflectionHelpers.getField(renderer, "bufferPolicy"));

            renderer.cleanup();
        }
    }

    private static final class RecordingTrack extends AudioTrack {
        final int capacityFrames;
        int setBufferSizeCalls;
        int playbackHead;
        int writes;

        RecordingTrack(int channelConfig, int sampleRate, int bufferBytes, int channels) {
            super(AudioOutputSupport.pcmAttributes(false, false),
                    new AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(sampleRate)
                            .setChannelMask(channelConfig)
                            .build(),
                    bufferBytes,
                    AudioTrack.MODE_STREAM,
                    AudioManager.AUDIO_SESSION_ID_GENERATE);
            this.capacityFrames = bufferBytes / (channels * 2);
        }

        @Override public int setBufferSizeInFrames(int bufferSizeInFrames) {
            setBufferSizeCalls++;
            return bufferSizeInFrames;
        }

        @Override public int getBufferSizeInFrames() {
            return capacityFrames;
        }

        @Override public int getBufferCapacityInFrames() {
            return capacityFrames;
        }

        @Override public int getPlaybackHeadPosition() {
            return playbackHead;
        }

        @Override public int getUnderrunCount() {
            return 0;
        }

        @Override public int write(short[] audioData, int offsetInShorts, int sizeInShorts) {
            writes++;
            return sizeInShorts;
        }
    }

    private static final class MultichannelProbeRenderer extends AndroidAudioRenderer {
        final List<Boolean> requestedLowLatency = new ArrayList<>();
        final List<Integer> requestedBufferBytes = new ArrayList<>();
        final List<RecordingTrack> createdTracks = new ArrayList<>();
        int rate = 48000;
        int minBytes = 3844 * 6 * 2;
        int burst = 864;
        int pendingMs;
        long now = 1000;
        int recreations;

        MultichannelProbeRenderer(Context context) {
            super(context, false, null);
        }

        @Override int nativeOutputRate() { return rate; }
        @Override int minBufferBytes() { return minBytes; }
        @Override int outputFramesPerBuffer() { return burst; }
        @Override int pendingAudioMs() { return pendingMs; }
        @Override long uptimeMillis() { return now; }
        @Override int trackPerformanceMode() { return AudioBufferPolicy.PERF_LOW_LATENCY; }

        @Override AudioTrack createAudioTrack(int channelConfig, int sampleRate, int bufferSize, boolean lowLatency) {
            requestedLowLatency.add(lowLatency);
            requestedBufferBytes.add(bufferSize);
            RecordingTrack created = new RecordingTrack(channelConfig, sampleRate, bufferSize, channels);
            createdTracks.add(created);
            return created;
        }

        @Override boolean recreateAudioTrack() {
            recreations++;
            return super.recreateAudioTrack();
        }
    }

    @Test public void multichannelTrackNeverRequestsLowLatencyNeverInflatesAndNeverShrinks() {
        MultichannelProbeRenderer renderer = new MultichannelProbeRenderer(RuntimeEnvironment.getApplication());
        assertEquals(0, renderer.setup(SURROUND_51, 48000, 240));
        assertEquals("never tries lowLatency on 5.1 even with native rate match and effects off",
                List.of(false), renderer.requestedLowLatency);
        assertEquals("allocates minBufferBytes aligned to frame size without inflating to 150-250 ms",
                List.of(3844 * 6 * 2), renderer.requestedBufferBytes);
        assertEquals(1, renderer.createdTracks.size());
        RecordingTrack track = renderer.createdTracks.get(0);
        assertEquals("must never call setBufferSizeInFrames() on multichannel setup", 0, track.setBufferSizeCalls);
        assertEquals(3844, (int) ReflectionHelpers.getField(renderer, "reserveFrames"));
        assertNull(ReflectionHelpers.getField(renderer, "bufferPolicy"));

        // Advancing well past the 30 s tuneBuffer shrink interval must never shrink a multichannel track.
        track.playbackHead = 240;
        short[] packet = new short[240 * 6];
        for (int i = 0; i < 65; i++) {
            renderer.now += 1000;
            renderer.playDecodedAudio(packet, packet.length);
        }
        assertEquals("tuneBuffer() must never shrink multichannel tracks", 0, track.setBufferSizeCalls);
        renderer.cleanup();
    }

    @Test public void passthroughPcmUsesMediaMovieAttributesMatchingProbing() {
        AudioAttributes passthrough = AudioOutputSupport.pcmAttributes(true, false);
        assertEquals(AudioAttributes.USAGE_MEDIA, passthrough.getUsage());
        assertEquals(AudioAttributes.CONTENT_TYPE_MOVIE, passthrough.getContentType());
        AudioAttributes normal = AudioOutputSupport.pcmAttributes(false, false);
        assertEquals(AudioAttributes.USAGE_GAME, normal.getUsage());

        UnavailableOutput renderer = new UnavailableOutput(RuntimeEnvironment.getApplication());
        renderer.rate = 48000;
        renderer.minBytes = 3844 * 6 * 2;
        renderer.passthroughPcm = true;
        assertEquals(0, renderer.setup(SURROUND_51, 48000, 96));
        assertTrue(Boolean.TRUE.equals(ReflectionHelpers.getField(renderer, "passthroughPcm")));
        assertTrue(audioReport(), audioReport().contains("passthroughPcm=true"));
        assertTrue(audioReport(), audioReport().contains("lowLatency=false"));
        renderer.cleanup();
    }

    @Test public void stalledPlaybackHeadAtZeroDoesNotLatchSilenceAndRecreatesOnce() {
        MultichannelProbeRenderer renderer = new MultichannelProbeRenderer(RuntimeEnvironment.getApplication());
        assertEquals(0, renderer.setup(SURROUND_51, 48000, 240));
        RecordingTrack firstTrack = renderer.createdTracks.get(0);
        short[] packet = new short[240 * 6];

        // 148 packets (740 ms) written while getPlaybackHeadPosition() stays frozen at 0 (AVR re-locking).
        // Total written (35,520 frames = 740 ms) far exceeds reserveFrames (3844) + 40 ms, yet dropLate
        // must never latch silence while pendingMs is small.
        for (int i = 0; i < 148; i++) {
            renderer.playDecodedAudio(packet, packet.length);
            renderer.now += 5;
        }
        assertEquals(148, firstTrack.writes);
        assertEquals(Long.valueOf(0), ReflectionHelpers.<Long>getField(renderer, "lateDropped"));
        assertEquals(0, renderer.recreations);

        // At >= 750 ms with head still 0, recreate the stalled Direct HDMI track once.
        renderer.now = 1000 + AudioTrackBackend.STALLED_HEAD_RECREATE_MS;
        renderer.playDecodedAudio(packet, packet.length);
        assertEquals(1, renderer.recreations);
        assertEquals(2, renderer.createdTracks.size());
        RecordingTrack secondTrack = renderer.createdTracks.get(1);
        assertEquals(1, secondTrack.writes);
        assertEquals(Long.valueOf(0), ReflectionHelpers.<Long>getField(renderer, "lateDropped"));

        // If the recreated track also stays at head 0, do not recreate in a loop and still keep writing.
        renderer.now += 2000;
        renderer.playDecodedAudio(packet, packet.length);
        assertEquals("stalled-head recreation triggers at most once without head progress", 1, renderer.recreations);
        assertEquals(2, secondTrack.writes);
        assertEquals(Long.valueOf(0), ReflectionHelpers.<Long>getField(renderer, "lateDropped"));

        // Once the AVR locks and head advances, queuedFrames > reserveFrames still does not drop when
        // pendingMs == 0, while genuine late network packets (>= 40 ms pending on a full track) drop.
        for (int i = 0; i < 16; i++) {
            renderer.playDecodedAudio(packet, packet.length);
        }
        secondTrack.playbackHead = 240;
        renderer.pendingMs = 0;
        renderer.playDecodedAudio(packet, packet.length);
        assertEquals(19, secondTrack.writes);
        assertEquals(Long.valueOf(0), ReflectionHelpers.<Long>getField(renderer, "lateDropped"));

        renderer.pendingMs = 45;
        renderer.playDecodedAudio(packet, packet.length);
        assertEquals(19, secondTrack.writes);
        assertEquals(Long.valueOf(1), ReflectionHelpers.<Long>getField(renderer, "lateDropped"));
        renderer.cleanup();
    }

    @Test public void unroutedOutputListsEveryAttachedOutputUntilTheTrackIsRouted() {
        UnavailableOutput renderer = new UnavailableOutput(RuntimeEnvironment.getApplication());
        renderer.attached = new int[][] {{1, AudioDeviceInfo.TYPE_BUILTIN_SPEAKER}, {7, AudioDeviceInfo.TYPE_BLUETOOTH_A2DP}};
        assertEquals(0, renderer.setup(STEREO, 48000, 240));
        assertTrue(audioReport(), audioReport().contains("route=unknown (attached: speaker+bluetooth-a2dp)"));

        // The next periodic report finds the track routed.
        renderer.routedType = AudioDeviceInfo.TYPE_BLUETOOTH_A2DP;
        // Late beyond the track's buffer too.
        renderer.pendingMs = 1000;
        renderer.playDecodedAudio(new short[6], 6);
        assertTrue(audioReport(), audioReport().contains("route=bluetooth-a2dp"));
        assertTrue(audioReport(), audioReport().contains("lateDropped=1"));
        renderer.cleanup();
    }

    @Test public void aaudioRouteComesFromTheStreamDeviceId() {
        UnavailableOutput renderer = new UnavailableOutput(RuntimeEnvironment.getApplication());
        renderer.attached = new int[][] {{1, AudioDeviceInfo.TYPE_BUILTIN_SPEAKER}, {7, AudioDeviceInfo.TYPE_USB_HEADSET}};
        // With a stream open the track is irrelevant, whatever it reports.
        renderer.routedType = AudioDeviceInfo.TYPE_BLUETOOTH_A2DP;
        ReflectionHelpers.setField(renderer, "nativeAudio", 1L);
        renderer.refreshRoute(7);
        assertEquals("usb-headset", ReflectionHelpers.getField(renderer, "routes"));
        renderer.refreshRoute(0);
        assertEquals("unknown (attached: speaker+usb-headset)", ReflectionHelpers.getField(renderer, "routes"));
        ReflectionHelpers.setField(renderer, "nativeAudio", 0L);
    }

    @Test public void bluetoothRoutePushesItsMeasuredAvOffsetAndWiredAndCleanupClearIt() {
        UnavailableOutput renderer = new UnavailableOutput(RuntimeEnvironment.getApplication());
        renderer.attached = new int[][] {{1, AudioDeviceInfo.TYPE_BUILTIN_SPEAKER},
                {7, AudioDeviceInfo.TYPE_BLUETOOTH_A2DP}, {9, AudioDeviceInfo.TYPE_WIRED_HEADPHONES}};
        ReflectionHelpers.setField(renderer, "nativeAudio", 1L);
        renderer.measuredLatencyMs = 150;
        renderer.refreshRoute(7);
        assertEquals(130, AvSyncOffset.currentOffsetMs());

        // A wired route pushes no delay, whatever was measured there.
        renderer.refreshRoute(9);
        assertEquals(0, AvSyncOffset.currentOffsetMs());

        // Unmeasured Bluetooth (the fallback answer today) also pushes none.
        renderer.measuredLatencyMs = 0;
        renderer.refreshRoute(7);
        assertEquals(0, AvSyncOffset.currentOffsetMs());

        renderer.refreshRoute(9);
        renderer.measuredLatencyMs = 150;
        renderer.refreshRoute(7);
        assertEquals(130, AvSyncOffset.currentOffsetMs());
        // The fake native handle must go before cleanup closes a stream that never opened.
        ReflectionHelpers.setField(renderer, "nativeAudio", 0L);
        renderer.cleanup();
        assertEquals(0, AvSyncOffset.currentOffsetMs());
    }

    private static final class EncodedRenderer extends AndroidAudioRenderer {
        final List<int[]> tracks = new ArrayList<>();
        final List<Integer> writes = new ArrayList<>();
        int writeResult = Integer.MIN_VALUE;
        boolean refuse;
        long now = 1000;
        int pendingMs;

        EncodedRenderer() {
            super(null, false, null);
        }

        @Override AudioTrack createEncodedTrack(int encoding, int channelMask, int bufferBytes) {
            tracks.add(new int[] {encoding, channelMask, bufferBytes});
            if (refuse) throw new UnsupportedOperationException("Cannot create AudioTrack");
            return null;
        }

        @Override int writeEncoded(byte[] frame, int length) {
            writes.add(length);
            return writeResult == Integer.MIN_VALUE ? length : writeResult;
        }

        @Override long uptimeMillis() {
            return now;
        }

        @Override int pendingAudioMs() {
            return pendingMs;
        }
    }

    private static final com.limelight.nvstream.jni.MoonBridge.AudioConfiguration SURROUND_51 =
            new com.limelight.nvstream.jni.MoonBridge.AudioConfiguration(6, 0x3F);

    @Test public void passthroughOpensACompressedTrackOfTheStreamsCodecAndLayout() {
        EncodedRenderer renderer = new EncodedRenderer();
        assertEquals(0, renderer.setupEncoded(SURROUND_51, AudioPassthrough.CODEC_EAC3));
        assertEquals(1, renderer.tracks.size());
        assertEquals(android.media.AudioFormat.ENCODING_E_AC3, renderer.tracks.get(0)[0]);
        assertEquals(android.media.AudioFormat.CHANNEL_OUT_5POINT1, renderer.tracks.get(0)[1]);
        // Room for two of the largest frames at least, so a blocking write never splits one.
        assertTrue(renderer.tracks.get(0)[2] >= 2 * AudioPassthrough.MAX_FRAME_BYTES);
        renderer.playEncodedAudio(new byte[2560], 2560);
        assertEquals(List.of(2560), renderer.writes);
    }

    @Test public void passthroughRefusesWhatItCannotPlayInsteadOfPlayingSilence() {
        EncodedRenderer renderer = new EncodedRenderer();
        // PCM is not a compressed format, and AC3 has no 4.0 layout here.
        assertEquals(-1, renderer.setupEncoded(SURROUND_51, AudioPassthrough.CODEC_PCM));
        assertEquals(-1, renderer.setupEncoded(
                new com.limelight.nvstream.jni.MoonBridge.AudioConfiguration(4, 0x33), AudioPassthrough.CODEC_AC3));
        assertTrue(renderer.tracks.isEmpty());
        // The output refuses the format.
        renderer.refuse = true;
        assertEquals(-1, renderer.setupEncoded(SURROUND_51, AudioPassthrough.CODEC_AC3));
        assertEquals(1, renderer.tracks.size());
    }

    @Test public void deadPassthroughTrackIsRebuiltAtMostOnceASecondAndFailedFramesAreCounted() {
        EncodedRenderer renderer = new EncodedRenderer();
        assertEquals(0, renderer.setupEncoded(SURROUND_51, AudioPassthrough.CODEC_AC3));
        renderer.writeResult = AudioTrack.ERROR_DEAD_OBJECT;
        renderer.playEncodedAudio(new byte[2560], 2560);
        assertEquals(2, renderer.tracks.size());
        renderer.playEncodedAudio(new byte[2560], 2560);
        assertEquals(2, renderer.tracks.size());
        renderer.now += 1000;
        renderer.playEncodedAudio(new byte[2560], 2560);
        assertEquals(3, renderer.tracks.size());
        // A partial write is a broken frame too.
        renderer.writeResult = 100;
        renderer.playEncodedAudio(new byte[2560], 2560);
        assertEquals(3, renderer.tracks.size());
        assertEquals(Long.valueOf(4), ReflectionHelpers.<Long>getField(renderer, "droppedWrites"));
    }

    @Test public void passthroughFramesKeepTheBoundOnPendingAudioAndStopWithTheStream() {
        assertTrue("AC3/E-AC3 threshold must cover at least 3 x 32 ms frames",
                AudioEncodedOutput.LATE_BOUND_MS >= 96 && AudioEncodedOutput.LATE_BOUND_MS >= 100);
        for (int codec : new int[] {AudioPassthrough.CODEC_AC3, AudioPassthrough.CODEC_EAC3}) {
            EncodedRenderer renderer = new EncodedRenderer();
            assertEquals(0, renderer.setupEncoded(SURROUND_51, codec));
            // 2 queued AC3/E-AC3 frames (64 ms) and 3 queued frames (96 ms) must not drop.
            renderer.pendingMs = 64;
            renderer.playEncodedAudio(new byte[2560], 2560);
            renderer.pendingMs = 96;
            renderer.playEncodedAudio(new byte[2560], 2560);
            assertEquals(List.of(2560, 2560), renderer.writes);
            assertEquals(Long.valueOf(0), ReflectionHelpers.<Long>getField(renderer, "lateDropped"));

            renderer.pendingMs = AudioEncodedOutput.LATE_BOUND_MS;
            renderer.playEncodedAudio(new byte[2560], 2560);
            assertEquals(2, renderer.writes.size());
            assertEquals(Long.valueOf(1), ReflectionHelpers.<Long>getField(renderer, "lateDropped"));

            renderer.pendingMs = 0;
            renderer.stop();
            renderer.playEncodedAudio(new byte[2560], 2560);
            assertEquals(2, renderer.writes.size());
        }
    }

    @Test public void aaudioPositionalMasksShiftDownFromAndroidChannelConfigs() {
        assertEquals(0x3, AudioOutputSupport.channelConfig(2) >>> 2);
        assertEquals(0x33, AudioOutputSupport.channelConfig(4) >>> 2);
        assertEquals(0x3F, AudioOutputSupport.channelConfig(6) >>> 2);
        assertEquals(0x63F, AudioOutputSupport.channelConfig(8) >>> 2);
    }

    @Test
    @Config(sdk = 32)
    public void aaudioPositionalMaskIncludesSevenOneFourFromApi32() {
        assertEquals(0x2D63F, AudioOutputSupport.channelConfig(Surround714.CHANNELS) >>> 2);
    }

    @Test public void passthroughTrackIsReleasedWhenPlayThrows() {
        boolean[] released = {false};
        AudioTrack failing = new AudioTrack(
                AudioPassthrough.attributes(),
                AudioPassthrough.format(android.media.AudioFormat.ENCODING_AC3,
                        android.media.AudioFormat.CHANNEL_OUT_5POINT1),
                2 * AudioPassthrough.MAX_FRAME_BYTES,
                AudioTrack.MODE_STREAM,
                android.media.AudioManager.AUDIO_SESSION_ID_GENERATE) {
            @Override public void play() {
                throw new IllegalStateException("HDMI route changed");
            }

            @Override public void release() {
                released[0] = true;
                super.release();
            }
        };
        try {
            AudioEncodedOutput.startTrack(failing);
            fail("Expected play() failure to propagate");
        } catch (IllegalStateException expected) {
            assertEquals("HDMI route changed", expected.getMessage());
        }
        assertTrue("Exclusive passthrough AudioTrack must be released when play() throws", released[0]);
    }
}
