package com.limelight.binding.video;

import android.app.Activity;
import android.app.Application;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaCodecInfo.CodecCapabilities;
import android.media.MediaCodecInfo.CodecProfileLevel;
import android.media.MediaFormat;

import com.limelight.nvstream.jni.MoonBridge;
import com.limelight.preferences.PreferenceConfiguration;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.Implementation;
import org.robolectric.annotation.Implements;
import org.robolectric.shadows.MediaCodecInfoBuilder;
import org.robolectric.shadows.MediaCodecInfoBuilder.CodecCapabilitiesBuilder;
import org.robolectric.shadows.ShadowMediaCodec;
import org.robolectric.shadows.ShadowMediaCodecList;
import org.robolectric.util.ReflectionHelpers;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

import static org.junit.Assert.*;

/**
 * Dolby Vision profile selection and configuration for MediaTek and Snapdragon decoders.
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class,
        shadows = {com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class, MediaCodecDolbyVisionTest.FakeCodec.class},
        instrumentedPackages = "com.limelight.nvstream.jni")
public class MediaCodecDolbyVisionTest {
    private static final String PROFILE_8 = "c2.mtk.dvhe.st.decoder";
    private static final String PROFILE_10 = "c2.mtk.dvav1.10.decoder";

    @Implements(MediaCodec.class)
    public static class FakeCodec extends ShadowMediaCodec {
        static final List<String> calls = new ArrayList<>();
        static Runnable onDequeue;
        static Runnable onStart;
        static int dequeueIndex = -1;
        static java.nio.ByteBuffer inputBuffer;
        static MediaFormat lastConfiguredFormat;
        static String lastCreatedName;
        static byte[] lastQueuedBytes;

        @Implementation public static MediaCodec createByCodecName(String name) throws IOException {
            calls.add("create:" + name);
            lastCreatedName = name;
            return MediaCodec.createDecoderByType("video/avc");
        }

        @Implementation public String getName() {
            return lastCreatedName;
        }

        @Implementation(minSdk = 31) public List<String> getSupportedVendorParameters() {
            return java.util.Collections.emptyList();
        }

        @Implementation public void configure(MediaFormat format, android.view.Surface surface,
                                              android.media.MediaCrypto crypto, int flags) {
            calls.add("configure:" + format.getString(MediaFormat.KEY_MIME));
            lastConfiguredFormat = format;
        }

        @Implementation public void start() {
            calls.add("start");
            if (onStart != null) onStart.run();
        }

        @Implementation public void setVideoScalingMode(int mode) {}

        @Implementation public void setOnFrameRenderedListener(MediaCodec.OnFrameRenderedListener listener,
                                                               android.os.Handler handler) {}

        @Implementation public MediaFormat getInputFormat() {
            return lastConfiguredFormat != null ? lastConfiguredFormat :
                    MediaFormat.createVideoFormat("video/av01", 1920, 1080);
        }

        @Implementation public int dequeueInputBuffer(long timeoutUs) {
            calls.add("dequeue");
            if (onDequeue != null) onDequeue.run();
            return dequeueIndex;
        }

        @Implementation public java.nio.ByteBuffer getInputBuffer(int index) {
            calls.add("getInputBuffer");
            return inputBuffer;
        }

        @Implementation public void queueInputBuffer(int index, int offset, int size, long ptsUs, int flags) {
            calls.add("queue");
            if (inputBuffer != null && size >= 0) {
                byte[] copy = new byte[size];
                for (int i = 0; i < size; i++) {
                    copy[i] = inputBuffer.get(offset + i);
                }
                lastQueuedBytes = copy;
            }
        }

        @Implementation public void release() {
            calls.add("release");
        }
    }

    @Before
    public void setUp() {
        FakeCodec.calls.clear();
        FakeCodec.onDequeue = null;
        FakeCodec.onStart = null;
        FakeCodec.dequeueIndex = -1;
        FakeCodec.inputBuffer = null;
        FakeCodec.lastConfiguredFormat = null;
        FakeCodec.lastCreatedName = null;
        FakeCodec.lastQueuedBytes = null;
        ReflectionHelpers.setStaticField(MediaCodecHelper.class, "initialized", true);
        MediaCodecHelper.forgetCodecList();
        ShadowMediaCodecList.addCodec(decoder("c2.mtk.avc.decoder", "video/avc", CodecProfileLevel.AVCProfileHigh));
        ShadowMediaCodecList.addCodec(decoder("c2.mtk.hevc.decoder", "video/hevc", CodecProfileLevel.HEVCProfileMain10));
        ShadowMediaCodecList.addCodec(decoder("c2.mtk.av1.decoder", "video/av01", CodecProfileLevel.AV1ProfileMain10));
        ShadowMediaCodecList.addCodec(decoder(PROFILE_8, HdrFormatPolicy.MIME_DOLBY_VISION,
                CodecProfileLevel.DolbyVisionProfileDvheSt));
        ShadowMediaCodecList.addCodec(decoder(PROFILE_10, HdrFormatPolicy.MIME_DOLBY_VISION,
                CodecProfileLevel.DolbyVisionProfileDvav110));
    }

    @After
    public void tearDown() {
        MediaCodecHelper.forgetCodecList();
    }

    private static MediaCodecInfo decoder(String name, String mime, int profile) {
        return decoder(name, mime, profile, 0);
    }

    private static MediaCodecInfo decoder(String name, String mime, int profile, int maxLevel) {
        CodecProfileLevel level = new CodecProfileLevel();
        level.profile = profile;
        level.level = maxLevel;
        return MediaCodecInfoBuilder.newBuilder().setName(name).setIsHardwareAccelerated(true)
                .setIsSoftwareOnly(false).setCapabilities(
                        CodecCapabilitiesBuilder.newBuilder()
                                .setMediaFormat(MediaFormat.createVideoFormat(mime, 3840, 2160))
                                .setProfileLevels(new CodecProfileLevel[] {level})
                                .setColorFormats(new int[] {CodecCapabilities.COLOR_FormatYUV420Flexible}).build())
                .build();
    }

    private static MediaCodecDecoderRenderer renderer(Activity activity) {
        PreferenceConfiguration prefs = new PreferenceConfiguration();
        prefs.videoFormat = PreferenceConfiguration.FormatOption.AUTO;
        return new MediaCodecDecoderRenderer(activity, prefs, null, 0, false, true, "", null);
    }

    private static String name(MediaCodecInfo decoder) {
        return decoder == null ? null : decoder.getName();
    }

    /** The Dolby Vision decoder the next decoder of {@code videoFormat} is, for an ANNOUNCE of {@code hdrFormat}. */
    private static String decoderFor(MediaCodecDecoderRenderer renderer, int videoFormat, int hdrFormat) {
        ReflectionHelpers.setField(renderer, "videoFormat", videoFormat);
        renderer.setAnnouncedHdrFormat(hdrFormat);
        return name(ReflectionHelpers.callInstanceMethod(renderer, "dolbyVisionDecoderForStream"));
    }

    @Test
    @Config(sdk = 31)
    public void snapdragonProfile8ConfiguresTheDolbyDecoderWithQualcommTuning() {
        ReflectionHelpers.setStaticField(android.os.Build.class, "SOC_MANUFACTURER", "Qualcomm");
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            String name = "c2.dolby.vision.decoder";
            ReflectionHelpers.setField(renderer, "dolbyVisionDecoder",
                    decoder(name, HdrFormatPolicy.MIME_DOLBY_VISION, CodecProfileLevel.DolbyVisionProfileDvheSt));
            assertEquals(name, decoderFor(renderer, MoonBridge.VIDEO_FORMAT_H265_MAIN10, HdrFormatPolicy.DV_81));
            ReflectionHelpers.setField(renderer, "initialWidth", 1920);
            ReflectionHelpers.setField(renderer, "initialHeight", 1080);
            ReflectionHelpers.setField(renderer, "refreshRate", 60);

            assertEquals(0, renderer.initializeDecoder(false));
            assertTrue(renderer.dolbyVisionActive);
            assertEquals(name, FakeCodec.lastCreatedName);
            MediaFormat format = FakeCodec.lastConfiguredFormat;
            assertEquals(HdrFormatPolicy.MIME_DOLBY_VISION, format.getString(MediaFormat.KEY_MIME));
            assertEquals(Short.MAX_VALUE, format.getInteger(MediaFormat.KEY_OPERATING_RATE));
            assertEquals(1, format.getInteger("vendor.qti-ext-dec-low-latency.enable"));
            assertEquals(1, format.getInteger("vendor.qti-ext-output-fence.enable"));
        }
    }

    @Test
    public void eachProfileIsLookedForByItsOwnProfile() {
        assertEquals(PROFILE_8, name(MediaCodecHelper.findDolbyVisionDecoder(CodecProfileLevel.DolbyVisionProfileDvheSt)));
        assertEquals(PROFILE_10, name(MediaCodecHelper.findDolbyVisionDecoder(CodecProfileLevel.DolbyVisionProfileDvav110)));
        assertNull(MediaCodecHelper.findDolbyVisionDecoder(CodecProfileLevel.DolbyVisionProfileDvheStn));
        assertEquals("8", MediaCodecHelper.dolbyVisionProfileName(CodecProfileLevel.DolbyVisionProfileDvheSt));
        assertEquals("10", MediaCodecHelper.dolbyVisionProfileName(CodecProfileLevel.DolbyVisionProfileDvav110));
    }

    @Test
    public void anHdrRendererFindsBothAndEachDecodesOnlyItsCodec() {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            assertEquals(PROFILE_8, name(ReflectionHelpers.getField(renderer, "dolbyVisionDecoder")));
            assertEquals(PROFILE_10, name(ReflectionHelpers.getField(renderer, "dolbyVisionAv1Decoder")));

            int hevc = MoonBridge.VIDEO_FORMAT_H265_MAIN10;
            int av1 = MoonBridge.VIDEO_FORMAT_AV1_MAIN10;
            assertEquals(PROFILE_10, decoderFor(renderer, av1, HdrFormatPolicy.DV_101));
            assertEquals(PROFILE_8, decoderFor(renderer, hevc, HdrFormatPolicy.DV_81));
            assertEquals(PROFILE_8, decoderFor(renderer, hevc, HdrFormatPolicy.DV_84));
            // A profile whose codec the handshake did not take, 8-bit, or no Dolby Vision asked for.
            assertNull(decoderFor(renderer, av1, HdrFormatPolicy.DV_81));
            assertNull(decoderFor(renderer, hevc, HdrFormatPolicy.DV_101));
            assertNull(decoderFor(renderer, MoonBridge.VIDEO_FORMAT_AV1_MAIN8, HdrFormatPolicy.DV_101));
            assertNull(decoderFor(renderer, av1, HdrFormatPolicy.PQ));
            assertNull(decoderFor(renderer, av1, 0));

            // After a failure the same stream goes to the AV1 decoder, until the next ANNOUNCE.
            decoderFor(renderer, av1, HdrFormatPolicy.DV_101);
            ReflectionHelpers.setField(renderer, "dolbyVisionFailed", true);
            assertNull(name(ReflectionHelpers.callInstanceMethod(renderer, "dolbyVisionDecoderForStream")));
            assertEquals(PROFILE_10, decoderFor(renderer, av1, HdrFormatPolicy.DV_101));
        }
    }

    @Test
    public void anSdrReportOrA444StreamTakesTheBaseDecoder() {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            int hevc = MoonBridge.VIDEO_FORMAT_H265_MAIN10;
            int av1 = MoonBridge.VIDEO_FORMAT_AV1_MAIN10;
            assertNull(decoderFor(renderer, MoonBridge.VIDEO_FORMAT_H265_REXT10_444, HdrFormatPolicy.DV_81));
            assertNull(decoderFor(renderer, MoonBridge.VIDEO_FORMAT_H265_REXT10_444, HdrFormatPolicy.DV_84));
            ReflectionHelpers.setField(renderer, "currentHdrMode", Boolean.FALSE);
            assertNull(decoderFor(renderer, hevc, HdrFormatPolicy.DV_81));
            assertNull(decoderFor(renderer, av1, HdrFormatPolicy.DV_101));
            ReflectionHelpers.setField(renderer, "currentHdrMode", Boolean.TRUE);
            assertEquals(PROFILE_8, decoderFor(renderer, hevc, HdrFormatPolicy.DV_81));
            assertEquals(PROFILE_10, decoderFor(renderer, av1, HdrFormatPolicy.DV_101));
        }
    }

    /** A slice alone, as a host that stopped sending RPUs sends it (nightjar#193). */
    private static final byte[] NO_RPU = {0, 0, 0, 1, 1 << 1, 0x01, 0x55, 0x55, (byte) 0x80};
    private static final byte[] WITH_RPU = {0, 0, 0, 1, 1 << 1, 0x01, 0x55, 0x55, (byte) 0x80,
            0, 0, 0, 1, (byte) (62 << 1), 0x01, 0x19, 0x08, (byte) 0x80};

    private static void submit(MediaCodecDecoderRenderer renderer, byte[] frame) {
        renderer.submitDecodeUnit(frame, frame.length, MoonBridge.BUFFER_TYPE_PICDATA, 1,
                MoonBridge.FRAME_TYPE_PFRAME, (char) 0, 1, 1, 1000, 0);
    }

    private static MediaCodecDecoderRenderer streaming(Activity activity, MediaCodec codec) {
        MediaCodecDecoderRenderer renderer = renderer(activity);
        decoderFor(renderer, MoonBridge.VIDEO_FORMAT_H265_MAIN10, HdrFormatPolicy.DV_81);
        ReflectionHelpers.setField(renderer, "videoDecoder", codec);
        ReflectionHelpers.setField(renderer, "dolbyVisionActive", true);
        // The render thread waits already: the input thread recovers.
        ReflectionHelpers.setField(renderer, "codecRecoveryThreadQuiescedFlags",
                (int) ReflectionHelpers.getStaticField(MediaCodecDecoderRenderer.class, "CR_FLAG_RENDER_THREAD"));
        return renderer;
    }

    @Test
    public void aFrameWithoutItsRpuNeverReachesTheDolbyVisionDecoder() throws IOException {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodec codec = MediaCodec.createDecoderByType("video/avc");
            MediaCodecDecoderRenderer renderer = streaming(activity.get(), codec);

            submit(renderer, NO_RPU);

            // The Dolby Vision decoder is gone for this stream: the next one set up is the HEVC decoder.
            assertEquals(true, ReflectionHelpers.getField(renderer, "dolbyVisionFailed"));
            assertEquals(false, ReflectionHelpers.getField(renderer, "dolbyVisionActive"));
            assertNull(name(ReflectionHelpers.callInstanceMethod(renderer, "dolbyVisionDecoderForStream")));
            assertTrue(FakeCodec.calls.toString(), FakeCodec.calls.contains("release"));
            assertFalse(FakeCodec.calls.toString(), FakeCodec.calls.contains("queue"));
        }
    }

    @Test
    public void aFrameWithItsRpuKeepsTheDolbyVisionDecoder() throws IOException {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodec codec = MediaCodec.createDecoderByType("video/avc");
            MediaCodecDecoderRenderer renderer = streaming(activity.get(), codec);

            // The frame gets as far as asking the decoder for an input buffer, where the stream stops.
            FakeCodec.onDequeue = () -> ReflectionHelpers.setField(renderer, "stopping", true);
            submit(renderer, WITH_RPU);

            assertEquals(Arrays.asList("dequeue"), FakeCodec.calls);
            assertEquals(false, ReflectionHelpers.getField(renderer, "dolbyVisionFailed"));
            assertEquals(true, ReflectionHelpers.getField(renderer, "dolbyVisionActive"));
            codec.release();
        }
    }

    @Test
    public void aDolbyVisionStreamIsLimitedRangeWhateverTheSetting() {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            PreferenceConfiguration prefs = new PreferenceConfiguration();
            prefs.videoFormat = PreferenceConfiguration.FormatOption.AUTO;
            prefs.fullRange = true;
            MediaCodecDecoderRenderer renderer = new MediaCodecDecoderRenderer(activity.get(), prefs, null, 0, false,
                    true, "", null);
            assertEquals(MoonBridge.COLOR_RANGE_FULL, renderer.getPreferredColorRange());
            for (int format : new int[] {HdrFormatPolicy.DV_81, HdrFormatPolicy.DV_84, HdrFormatPolicy.DV_101}) {
                renderer.setAnnouncedHdrFormat(format);
                assertEquals(MoonBridge.COLOR_RANGE_LIMITED, renderer.getPreferredColorRange());
            }
            renderer.setAnnouncedHdrFormat(HdrFormatPolicy.PQ);
            assertEquals(MoonBridge.COLOR_RANGE_FULL, renderer.getPreferredColorRange());
        }
    }

    @Test
    public void fullRangeDolbyVisionOpensFullRangeOnlyWhenTheAnnounceAskedForIt() {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            PreferenceConfiguration prefs = new PreferenceConfiguration();
            prefs.videoFormat = PreferenceConfiguration.FormatOption.AUTO;
            prefs.fullRange = true;
            MediaCodecDecoderRenderer renderer = new MediaCodecDecoderRenderer(activity.get(), prefs, null, 0, false,
                    true, "", null);
            int hevc = MoonBridge.VIDEO_FORMAT_H265_MAIN10;
            int asked = HdrFormatPolicy.DV_81 | HdrFormatPolicy.DV_81_FULL_RANGE;
            assertEquals(asked, renderer.hdrFormatRequest(HdrFormatPolicy.DV_81));
            assertEquals(HdrFormatPolicy.PQ, renderer.hdrFormatRequest(HdrFormatPolicy.PQ));

            assertEquals(PROFILE_8, decoderFor(renderer, hevc, asked));
            assertEquals(HdrFormatPolicy.DV_81, renderer.getAnnouncedHdrFormat());
            assertEquals(MoonBridge.COLOR_RANGE_FULL, renderer.getPreferredColorRange());
            // The ANNOUNCE did not ask for full range: the same decoder, limited range (nightjar#193).
            assertEquals(PROFILE_8, decoderFor(renderer, hevc, HdrFormatPolicy.DV_81));
            assertEquals(MoonBridge.COLOR_RANGE_LIMITED, renderer.getPreferredColorRange());

            prefs.fullRange = false;
            assertEquals(HdrFormatPolicy.DV_81, renderer.hdrFormatRequest(HdrFormatPolicy.DV_81));
        }
    }

    @Test
    public void theDolbyVisionFormatNamesTheProfileOfTheStreamsCodec() {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            for (int[] row : new int[][] {
                    {MoonBridge.VIDEO_FORMAT_AV1_MAIN10, CodecProfileLevel.DolbyVisionProfileDvav110},
                    {MoonBridge.VIDEO_FORMAT_H265_MAIN10, CodecProfileLevel.DolbyVisionProfileDvheSt}}) {
                ReflectionHelpers.setField(renderer, "videoFormat", row[0]);
                MediaFormat format = ReflectionHelpers.callInstanceMethod(renderer, "createBaseMediaFormat",
                        ReflectionHelpers.ClassParameter.from(String.class, HdrFormatPolicy.MIME_DOLBY_VISION));
                assertEquals(HdrFormatPolicy.MIME_DOLBY_VISION, format.getString(MediaFormat.KEY_MIME));
                assertEquals(row[1], format.getInteger(MediaFormat.KEY_PROFILE));
            }
            // The AV1 decoder itself gets no profile, as before.
            ReflectionHelpers.setField(renderer, "videoFormat", MoonBridge.VIDEO_FORMAT_AV1_MAIN10);
            MediaFormat av1 = ReflectionHelpers.callInstanceMethod(renderer, "createBaseMediaFormat",
                    ReflectionHelpers.ClassParameter.from(String.class, "video/av01"));
            assertFalse(av1.containsKey(MediaFormat.KEY_PROFILE));
        }
    }

    @Test
    public void av1DolbyVisionRuntimeFailureQuiescesBeforeWritingStalePrefetchedBufferAndFallsBackToAv1() throws IOException {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodec codec = MediaCodec.createDecoderByType("video/avc");
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            decoderFor(renderer, MoonBridge.VIDEO_FORMAT_AV1_MAIN10, HdrFormatPolicy.DV_101);
            ReflectionHelpers.setField(renderer, "videoDecoder", codec);
            ReflectionHelpers.setField(renderer, "dolbyVisionActive", true);
            ReflectionHelpers.setField(renderer, "recoveryAfterFailure", true);
            ReflectionHelpers.setField(renderer, "numFramesOut", 0);
            ReflectionHelpers.setField(renderer, "codecRecoveryThreadQuiescedFlags",
                    (int) ReflectionHelpers.getStaticField(MediaCodecDecoderRenderer.class, "CR_FLAG_RENDER_THREAD"));
            java.util.concurrent.atomic.AtomicInteger recoveryType =
                    ReflectionHelpers.getField(renderer, "codecRecoveryType");
            recoveryType.set(ReflectionHelpers.getStaticField(MediaCodecDecoderRenderer.class, "CR_RECOVERY_TYPE_RESET"));

            // Simulate a stale prefetched ByteBuffer left over from Frame 1 when the codec crashes
            // on the render thread before Frame 2 arrives (nightjar#249): writing to it throws.
            MediaCodecDecodeLoop decodeLoop = ReflectionHelpers.getField(renderer, "decodeLoop");
            decodeLoop.nextInputBuffer = java.nio.ByteBuffer.allocate(64).asReadOnlyBuffer();
            ReflectionHelpers.setField(decodeLoop, "nextInputBufferIndex", 0);

            java.nio.ByteBuffer av1Frame = java.nio.ByteBuffer.allocateDirect(8);
            av1Frame.put(new byte[] {0x12, 0x00, 0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00}).flip();
            int result = renderer.submitDirectDecodeUnit(av1Frame, 8, MoonBridge.BUFFER_TYPE_PICDATA, 2,
                    MoonBridge.FRAME_TYPE_PFRAME, (char) 0, 2, 2, 2000, 0);

            assertEquals(MoonBridge.DR_NEED_IDR, result);
            assertEquals(true, ReflectionHelpers.getField(renderer, "dolbyVisionFailed"));
            assertEquals(false, ReflectionHelpers.getField(renderer, "dolbyVisionActive"));
            assertNull(name(ReflectionHelpers.callInstanceMethod(renderer, "dolbyVisionDecoderForStream")));
            assertNull(decodeLoop.nextInputBuffer);
            assertTrue(FakeCodec.calls.toString(), FakeCodec.calls.contains("release"));
            assertFalse(FakeCodec.calls.toString(), FakeCodec.calls.contains("queue"));
        }
    }

    @Test
    public void prefetchDequeuesIndexWithoutCachingByteBufferAcrossFrames() throws IOException {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodec codec = MediaCodec.createDecoderByType("video/avc");
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            decoderFor(renderer, MoonBridge.VIDEO_FORMAT_AV1_MAIN10, HdrFormatPolicy.DV_101);
            ReflectionHelpers.setField(renderer, "videoDecoder", codec);
            FakeCodec.dequeueIndex = 0;
            FakeCodec.inputBuffer = java.nio.ByteBuffer.allocate(64);

            java.nio.ByteBuffer av1Frame = java.nio.ByteBuffer.allocateDirect(8);
            av1Frame.put(new byte[] {0x12, 0x00, 0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00}).flip();
            int result = renderer.submitDirectDecodeUnit(av1Frame, 8, MoonBridge.BUFFER_TYPE_PICDATA, 1,
                    MoonBridge.FRAME_TYPE_IDR, (char) 0, 1, 1, 1000, 0);

            assertEquals(MoonBridge.DR_OK, result);
            MediaCodecDecodeLoop decodeLoop = ReflectionHelpers.getField(renderer, "decodeLoop");
            assertNull("prefetch must not cache a raw DirectByteBuffer across frames", decodeLoop.nextInputBuffer);
            assertEquals(0, (int) ReflectionHelpers.getField(decodeLoop, "nextInputBufferIndex"));
            assertEquals(Arrays.asList("dequeue", "getInputBuffer", "queue", "dequeue"), FakeCodec.calls);
            codec.release();
        }
    }

    @Test
    public void hungDolbyVisionDecoderAfterVendorKeyRetryFallsBackToBaseLayerInsteadOfGivingUp() throws IOException {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodec codec = MediaCodec.createDecoderByType("video/avc");
            MediaCodecDecoderRenderer renderer = streaming(activity.get(), codec);
            // Simulate a DV decoder that already hung with vendor keys, rebuilt without them, and hung again at 0 frames.
            String decoderKey = VendorKeyHangs.key(PROFILE_8, HdrFormatPolicy.MIME_DOLBY_VISION);
            renderer.session.lowLatencyKeysDecoder = decoderKey;
            renderer.hungKeys.put(decoderKey, new MediaCodecDecoderRenderer.HungKeys(
                    java.util.Collections.singletonList("vendor.mtk.vdec.low-latency.mode=1"), false));
            renderer.lowLatencyKeysVendor = java.util.Collections.emptyList();
            renderer.framesOutAtHangReset = 0;
            renderer.numFramesOut = 0;
            renderer.hangResetTimeoutMs = 5000;

            assertTrue("DV decoder should trigger one base-layer fallback reset instead of giving up",
                    renderer.recovery.resetHungDecoder(2000));
            assertTrue(renderer.dolbyVisionFailed);
            assertEquals(-1, renderer.framesOutAtHangReset);
            assertEquals(MediaCodecDecoderRenderer.CR_RECOVERY_TYPE_RESET, renderer.codecRecoveryType.get());

            // Performing the queued recovery rebuilds onto the HEVC base layer decoder.
            assertTrue(renderer.recovery.doCodecRecoveryIfRequired(MediaCodecDecoderRenderer.CR_FLAG_INPUT_THREAD));
            assertFalse("base-layer recovery leaves Dolby Vision inactive", renderer.dolbyVisionActive);
            assertNull(name(ReflectionHelpers.callInstanceMethod(renderer, "dolbyVisionDecoderForStream")));

            // Once on the base layer without remaining vendor-key retries, a subsequent hang gives up normally.
            renderer.lowLatencyKeysVendor = java.util.Collections.emptyList();
            renderer.framesOutAtHangReset = 0;
            assertFalse(renderer.recovery.resetHungDecoder(2000));
            renderer.stopping = true;
            codec.release();
        }
    }

    @Test
    public void av1DolbyVisionBaseFormatOmitsSyntheticCsdAndKeyLevel() {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            ReflectionHelpers.setField(renderer, "videoFormat", MoonBridge.VIDEO_FORMAT_AV1_MAIN10);
            ReflectionHelpers.setField(renderer, "initialWidth", 2560);
            ReflectionHelpers.setField(renderer, "initialHeight", 1600);
            ReflectionHelpers.setField(renderer, "refreshRate", 165);

            // Per Dolby's Media3 MediaCodecVideoRenderer, AndroidX Media3 (#2830/#3153), and
            // Nightjar's working HEVC Profile 8.1 path, AV1 DV Profile 10 sets KEY_PROFILE and
            // omits KEY_LEVEL and synthetic csd-0/csd-2 (nightjar#249).
            MediaFormat format = ReflectionHelpers.callInstanceMethod(renderer, "createBaseMediaFormat",
                    ReflectionHelpers.ClassParameter.from(String.class, HdrFormatPolicy.MIME_DOLBY_VISION));
            assertEquals(CodecProfileLevel.DolbyVisionProfileDvav110, format.getInteger(MediaFormat.KEY_PROFILE));
            assertFalse("AV1 DV Profile 10 must omit KEY_LEVEL", format.containsKey(MediaFormat.KEY_LEVEL));
            assertFalse("AV1 DV Profile 10 must not pass synthetic av1C in csd-0", format.containsKey("csd-0"));
            assertFalse("AV1 DV Profile 10 must not pass csd-1", format.containsKey("csd-1"));
            assertFalse("AV1 DV Profile 10 must not pass orphaned dvvC in csd-2", format.containsKey("csd-2"));

            // Even when c2.dolby.vision.decoder advertises an explicit max level, KEY_LEVEL stays omitted.
            ReflectionHelpers.setField(renderer, "dolbyVisionAv1Decoder",
                    decoder("c2.dolby.vision.decoder", HdrFormatPolicy.MIME_DOLBY_VISION,
                            CodecProfileLevel.DolbyVisionProfileDvav110, CodecProfileLevel.DolbyVisionLevelUhd60));
            MediaFormat withAdvertisedLevel = ReflectionHelpers.callInstanceMethod(renderer, "createBaseMediaFormat",
                    ReflectionHelpers.ClassParameter.from(String.class, HdrFormatPolicy.MIME_DOLBY_VISION));
            assertEquals(CodecProfileLevel.DolbyVisionProfileDvav110,
                    withAdvertisedLevel.getInteger(MediaFormat.KEY_PROFILE));
            assertFalse("AV1 DV Profile 10 must omit KEY_LEVEL even when decoder advertises a max level",
                    withAdvertisedLevel.containsKey(MediaFormat.KEY_LEVEL));
            assertFalse(withAdvertisedLevel.containsKey("csd-0"));
            assertFalse(withAdvertisedLevel.containsKey("csd-2"));

            // HEVC Dolby Vision likewise omits KEY_LEVEL and synthetic csd-0/csd-2.
            ReflectionHelpers.setField(renderer, "videoFormat", MoonBridge.VIDEO_FORMAT_H265_MAIN10);
            MediaFormat hevcDv = ReflectionHelpers.callInstanceMethod(renderer, "createBaseMediaFormat",
                    ReflectionHelpers.ClassParameter.from(String.class, HdrFormatPolicy.MIME_DOLBY_VISION));
            assertEquals(CodecProfileLevel.DolbyVisionProfileDvheSt, hevcDv.getInteger(MediaFormat.KEY_PROFILE));
            assertFalse(hevcDv.containsKey(MediaFormat.KEY_LEVEL));
            assertFalse(hevcDv.containsKey("csd-0"));
            assertFalse(hevcDv.containsKey("csd-2"));
        }
    }

    @Test
    public void earlyAsyncErrorDuringAv1DolbyVisionStartTriggersCleanDvRuntimeFallback() {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            decoderFor(renderer, MoonBridge.VIDEO_FORMAT_AV1_MAIN10, HdrFormatPolicy.DV_101);
            ReflectionHelpers.setField(renderer, "initialWidth", 2560);
            ReflectionHelpers.setField(renderer, "initialHeight", 1600);
            ReflectionHelpers.setField(renderer, "refreshRate", 165);

            // Simulate an immediate async onError firing during videoDecoder.start() BEFORE
            // onConfigureTrySucceeded() runs (nightjar#249): dolbyVisionActive must ALREADY be true
            // so dvRuntimeFallback triggers and rebuilds onto the base AV1 decoder.
            boolean[] sawDvActiveInStart = {false};
            FakeCodec.onStart = () -> {
                if (PROFILE_10.equals(FakeCodec.lastCreatedName)) {
                    sawDvActiveInStart[0] = renderer.dolbyVisionActive;
                    renderer.recovery.handleDecoderException(
                            new IllegalStateException("MediaCodec.error_neg_-2147483648"));
                }
            };

            assertEquals(0, renderer.initializeDecoder(false));
            assertTrue("dolbyVisionActive must be set BEFORE videoDecoder.start()", sawDvActiveInStart[0]);
            assertTrue(renderer.dolbyVisionActive);
            assertEquals(MediaCodecDecoderRenderer.CR_RECOVERY_TYPE_RESET, renderer.codecRecoveryType.get());
            assertTrue(renderer.recoveryAfterFailure);

            // Once threads quiesce for the queued recovery, dvRuntimeFallback switches to base AV1.
            ReflectionHelpers.setField(renderer, "codecRecoveryThreadQuiescedFlags",
                    (int) ReflectionHelpers.getStaticField(MediaCodecDecoderRenderer.class, "CR_FLAG_RENDER_THREAD"));
            assertTrue(renderer.recovery.doCodecRecoveryIfRequired(MediaCodecDecoderRenderer.CR_FLAG_INPUT_THREAD));
            assertTrue("early onError must permanently fall back off DV for this stream", renderer.dolbyVisionFailed);
            assertFalse("after fallback, base AV1 decoder runs with dolbyVisionActive=false", renderer.dolbyVisionActive);
            assertEquals("c2.mtk.av1.decoder", renderer.activeDecoderName);
            assertEquals("video/av01", FakeCodec.lastConfiguredFormat.getString(MediaFormat.KEY_MIME));
            assertNull(renderer.getDecoderFailure());
        }
    }

    @Test
    public void synchronousStartFailureClearsDolbyVisionActiveAndFallsBackToBaseAv1() {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            decoderFor(renderer, MoonBridge.VIDEO_FORMAT_AV1_MAIN10, HdrFormatPolicy.DV_101);
            ReflectionHelpers.setField(renderer, "initialWidth", 1920);
            ReflectionHelpers.setField(renderer, "initialHeight", 1080);
            ReflectionHelpers.setField(renderer, "refreshRate", 60);

            FakeCodec.onStart = () -> {
                if (PROFILE_10.equals(FakeCodec.lastCreatedName)) {
                    throw new IllegalStateException("start failed on DV Profile 10");
                }
            };

            assertEquals(0, renderer.initializeDecoder(false));
            assertTrue(renderer.dolbyVisionFailed);
            assertFalse(renderer.dolbyVisionActive);
            assertEquals("c2.mtk.av1.decoder", renderer.activeDecoderName);
            assertEquals("video/av01", FakeCodec.lastConfiguredFormat.getString(MediaFormat.KEY_MIME));
        }
    }

    @Test
    public void cleanAv1Profile10StartupConfiguresWithoutCsdAndStripsLeadingTemporalDelimiter() {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            decoderFor(renderer, MoonBridge.VIDEO_FORMAT_AV1_MAIN10, HdrFormatPolicy.DV_101);
            ReflectionHelpers.setField(renderer, "initialWidth", 2560);
            ReflectionHelpers.setField(renderer, "initialHeight", 1600);
            ReflectionHelpers.setField(renderer, "refreshRate", 60);

            assertEquals(0, renderer.initializeDecoder(false));
            assertTrue(renderer.dolbyVisionActive);
            assertFalse(renderer.dolbyVisionFailed);
            assertEquals(PROFILE_10, renderer.activeDecoderName);
            assertEquals(HdrFormatPolicy.MIME_DOLBY_VISION, FakeCodec.lastConfiguredFormat.getString(MediaFormat.KEY_MIME));
            assertEquals(CodecProfileLevel.DolbyVisionProfileDvav110,
                    FakeCodec.lastConfiguredFormat.getInteger(MediaFormat.KEY_PROFILE));
            assertFalse(FakeCodec.lastConfiguredFormat.containsKey(MediaFormat.KEY_LEVEL));
            assertFalse(FakeCodec.lastConfiguredFormat.containsKey("csd-0"));
            assertFalse(FakeCodec.lastConfiguredFormat.containsKey("csd-2"));

            // Submit an in-band AV1 DV Profile 10 keyframe: TD (0x12 0x00) + SEQ + META(DV) + FRAME.
            FakeCodec.dequeueIndex = 0;
            FakeCodec.inputBuffer = java.nio.ByteBuffer.allocate(64);
            byte[] av1KeyframeBody = {
                    0x0A, 0x04, 0x00, 0x00, 0x00, 0x00,                               // SEQ (6B)
                    0x2A, 0x09, 0x04, (byte) 0xB5, 0x00, 0x3B, 0x00, 0x00, 0x08, 0x00, (byte) 0x80, // META(DV) (11B)
                    0x32, 0x02, 0x11, 0x22                                            // FRAME (4B)
            };
            byte[] av1Keyframe = new byte[2 + av1KeyframeBody.length];
            av1Keyframe[0] = 0x12;
            av1Keyframe[1] = 0x00;
            System.arraycopy(av1KeyframeBody, 0, av1Keyframe, 2, av1KeyframeBody.length);

            int result = renderer.submitDecodeUnit(av1Keyframe, av1Keyframe.length, MoonBridge.BUFFER_TYPE_PICDATA,
                    1, MoonBridge.FRAME_TYPE_IDR, (char) 0, 1, 1, 1000, 0);
            assertEquals(MoonBridge.DR_OK, result);
            assertTrue(FakeCodec.calls.contains("queue"));
            assertTrue(renderer.dolbyVisionActive);
            assertArrayEquals("leading OBU_TEMPORAL_DELIMITER must be stripped before queueing",
                    av1KeyframeBody, FakeCodec.lastQueuedBytes);

            String reportLog = com.limelight.LimeLog.getRedactedLog();
            assertTrue("first-frame AV1 DV diagnostic line must be retained in ProblemReport log: " + reportLog,
                    reportLog.contains("Dolby Vision decoder AV1 first frame: OBUs=[TD,SEQ,META(DV),FRAME], dvRpu=true, strippedTd=2B"));

            // Subsequent P-frame with unsized TD (0x10) also strips its leading TD.
            FakeCodec.inputBuffer = java.nio.ByteBuffer.allocate(64);
            byte[] pFrameBody = {0x32, 0x02, 0x33, 0x44};
            byte[] pFrame = {0x10, 0x32, 0x02, 0x33, 0x44};
            int pResult = renderer.submitDecodeUnit(pFrame, pFrame.length, MoonBridge.BUFFER_TYPE_PICDATA,
                    2, MoonBridge.FRAME_TYPE_PFRAME, (char) 0, 2, 2, 2000, 0);
            assertEquals(MoonBridge.DR_OK, pResult);
            assertArrayEquals(pFrameBody, FakeCodec.lastQueuedBytes);
        }
    }

    @Test
    public void av1DolbyVisionFirstFrameWithoutRpuFallsBackCleanlyToBaseAv1() {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            decoderFor(renderer, MoonBridge.VIDEO_FORMAT_AV1_MAIN10, HdrFormatPolicy.DV_101);
            ReflectionHelpers.setField(renderer, "initialWidth", 2560);
            ReflectionHelpers.setField(renderer, "initialHeight", 1600);
            ReflectionHelpers.setField(renderer, "refreshRate", 60);

            assertEquals(0, renderer.initializeDecoder(false));
            assertTrue(renderer.dolbyVisionActive);
            ReflectionHelpers.setField(renderer, "codecRecoveryThreadQuiescedFlags",
                    (int) ReflectionHelpers.getStaticField(MediaCodecDecoderRenderer.class, "CR_FLAG_RENDER_THREAD"));
            FakeCodec.calls.clear();

            // Keyframe with TD + SEQ + FRAME but NO Dolby Vision T.35 RPU OBU.
            byte[] plainAv1 = {0x12, 0x00, 0x0A, 0x04, 0x00, 0x00, 0x00, 0x00, 0x32, 0x02, 0x11, 0x22};
            int result = renderer.submitDecodeUnit(plainAv1, plainAv1.length, MoonBridge.BUFFER_TYPE_PICDATA,
                    1, MoonBridge.FRAME_TYPE_IDR, (char) 0, 1, 1, 1000, 0);

            assertEquals(MoonBridge.DR_NEED_IDR, result);
            assertTrue("missing DV RPU on first AV1 frame must fall back off DV", renderer.dolbyVisionFailed);
            assertFalse(renderer.dolbyVisionActive);
            assertFalse("un-wrapped AV1 frame must never be queued to DV decoder", FakeCodec.calls.contains("queue"));
            assertEquals("c2.mtk.av1.decoder", renderer.activeDecoderName);
            assertEquals("video/av01", FakeCodec.lastConfiguredFormat.getString(MediaFormat.KEY_MIME));

            String reportLog = com.limelight.LimeLog.getRedactedLog();
            assertTrue("first-frame missing-RPU diagnostic must be retained in ProblemReport log: " + reportLog,
                    reportLog.contains("Dolby Vision decoder AV1 first frame: OBUs=[TD,SEQ,FRAME], dvRpu=false, strippedTd=2B"));
        }
    }
}
