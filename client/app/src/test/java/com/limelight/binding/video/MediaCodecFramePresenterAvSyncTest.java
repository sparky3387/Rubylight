package com.limelight.binding.video;

import android.app.Activity;
import android.app.Application;
import android.media.MediaCodec;

import com.limelight.binding.audio.AvSyncOffset;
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
import org.robolectric.shadows.ShadowMediaCodec;
import org.robolectric.util.ReflectionHelpers;

import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;

/**
 * The {@code MediaCodecFramePresenter.releaseOutputFrame} A/V-sync wiring: the stream-latched
 * Bluetooth offset reaches the timestamp handed to the decoder (or to the GLES upscaler when it
 * is actively upscaling), epoch-0 frames keep the render-without-timestamp fallback in front of
 * the shift, and a mid-stream route change cannot re-time shown frames.
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class,
        shadows = MediaCodecFramePresenterAvSyncTest.CapturingCodec.class)
public class MediaCodecFramePresenterAvSyncTest {
    @Before public void resetOffsetAndCodec() {
        AvSyncOffset.clearAvOffset();
        CapturingCodec.renderedWithoutTimestamp.clear();
        CapturingCodec.droppedWithoutTimestamp.clear();
        CapturingCodec.timestamped.clear();
    }

    @After public void clearOffset() {
        AvSyncOffset.clearAvOffset();
    }

    @Test public void decoderReceivesTheLatchedShiftAndAMidStreamRouteChangeCannotRetireIt() throws Exception {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            MediaCodec codec = decoder(renderer);
            try {
                AvSyncOffset.updateAvOffset(true, 150); // candidate 130 ms
                renderer.framePresenter.releaseOutputFrame(3, 101_000_000L);
                assertEquals(Long.valueOf(231_000_000L), CapturingCodec.timestamped.get(3));

                // Mid-stream move to a wired route: candidate 0, but the applied shift holds, so
                // this frame is still released 130 ms later and after the previous one.
                AvSyncOffset.updateAvOffset(false, 200);
                renderer.framePresenter.releaseOutputFrame(4, 102_000_000L);
                assertEquals(Long.valueOf(232_000_000L), CapturingCodec.timestamped.get(4));
                assertTrue(CapturingCodec.timestamped.get(4) > CapturingCodec.timestamped.get(3));
                assertTrue(CapturingCodec.renderedWithoutTimestamp.isEmpty());
            } finally {
                stop(renderer, codec);
            }
        }
    }

    @Test public void epochZeroReachesTheDecoderAsRenderWithoutATimestampNotAShift() throws Exception {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            MediaCodec codec = decoder(renderer);
            try {
                AvSyncOffset.updateAvOffset(true, 150);
                renderer.framePresenter.releaseOutputFrame(5, 0L);
                // Epoch-0 precedence: releaseOutputBuffer(index, true), never a stamped 0+offset.
                assertEquals(java.util.Collections.singletonList(5), CapturingCodec.renderedWithoutTimestamp);
                assertTrue(CapturingCodec.timestamped.isEmpty());
            } finally {
                stop(renderer, codec);
            }
        }
    }

    @Test public void upscalerReceivesTheShiftedTimestamp() throws Exception {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            MediaCodec codec = decoder(renderer);
            try {
                UpscalingFrameQueue queue = new UpscalingFrameQueue();
                ReflectionHelpers.setField(renderer, "upscaler", fakeUpscaler(queue, false));
                ReflectionHelpers.setField(renderer, "upscalingPolicy", new UpscalingPolicy(60));

                AvSyncOffset.updateAvOffset(true, 150);
                renderer.framePresenter.releaseOutputFrame(6, 101_000_000L);

                long[] frame = consume(queue);
                assertEquals(231_000_000L, frame[1]);
                assertEquals(-1L, frame[3]); // plain upscaling passes no decoder presentation time
                // The decoder buffer is released with the upscaler queue token releaseFrame returned.
                assertEquals(Long.valueOf(frame[0]), CapturingCodec.timestamped.get(6));
            } finally {
                stop(renderer, codec);
            }
        }
    }

    @Test public void frameWarpUpscalerReceivesTheShiftedTimestampAndTheDecoderPts() throws Exception {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            MediaCodec codec = decoder(renderer);
            try {
                UpscalingFrameQueue queue = new UpscalingFrameQueue();
                ReflectionHelpers.setField(renderer, "upscaler", fakeUpscaler(queue, true));
                ReflectionHelpers.setField(renderer, "upscalingPolicy", new UpscalingPolicy(60));
                ReflectionHelpers.setField(renderer.vulkanHelper, "frameWarp", true);
                renderer.vulkanHelper.recordFrameWarpPts(7, 12_345L);

                AvSyncOffset.updateAvOffset(true, 150);
                renderer.framePresenter.releaseOutputFrame(7, 101_000_000L);

                long[] frame = consume(queue);
                assertEquals(231_000_000L, frame[1]);
                assertEquals(12_345L, frame[3]);
            } finally {
                stop(renderer, codec);
            }
        }
    }

    @Test public void declinedUpscalerDropsTheFrameWithoutATimestampOrALatch() throws Exception {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            MediaCodecDecoderRenderer renderer = renderer(activity.get());
            MediaCodec codec = decoder(renderer);
            try {
                UpscalingFrameQueue queue = new UpscalingFrameQueue();
                ReflectionHelpers.setField(renderer, "upscaler", fakeUpscaler(queue, false));
                UpscalingPolicy policy = new UpscalingPolicy(60);
                policy.fail(UpscalingPolicy.Reason.DISABLED);
                ReflectionHelpers.setField(renderer, "upscalingPolicy", policy);

                AvSyncOffset.updateAvOffset(true, 150); // route A: candidate 130 ms
                renderer.framePresenter.releaseOutputFrame(8, 101_000_000L);

                assertEquals(java.util.Collections.singletonList(8), CapturingCodec.droppedWithoutTimestamp);
                assertEquals(0L, queue.oldestReleaseNs());

                // The declined frame must not have latched route A: presenting the next frame under
                // route B (170 ms -> 150 ms candidate) applies B, not the dropped frame's 130 ms.
                AvSyncOffset.updateAvOffset(true, 170);
                ReflectionHelpers.setField(renderer, "upscaler", null);
                renderer.framePresenter.releaseOutputFrame(9, 102_000_000L);

                assertEquals(Long.valueOf(252_000_000L), CapturingCodec.timestamped.get(9));
                assertEquals(150, AvSyncOffset.appliedOffsetMs());
            } finally {
                stop(renderer, codec);
            }
        }
    }

    private static long[] consume(UpscalingFrameQueue queue) {
        long[] frame = new long[4];
        assertTrue(queue.consume(queue.oldestReleaseNs(), frame));
        return frame;
    }

    private static MediaCodecDecoderRenderer renderer(Activity activity) {
        ReflectionHelpers.setStaticField(MediaCodecHelper.class, "initialized", true);
        PreferenceConfiguration prefs = new PreferenceConfiguration();
        prefs.videoFormat = PreferenceConfiguration.FormatOption.AUTO;
        prefs.framePacing = PreferenceConfiguration.FRAME_PACING_MIN_LATENCY;
        return new MediaCodecDecoderRenderer(activity, prefs, null, 0, false, false, "", null);
    }

    private static MediaCodec decoder(MediaCodecDecoderRenderer renderer) throws Exception {
        MediaCodec codec = MediaCodec.createDecoderByType("video/avc");
        ReflectionHelpers.setField(renderer, "videoDecoder", codec);
        return codec;
    }

    private static void stop(MediaCodecDecoderRenderer renderer, MediaCodec codec) {
        renderer.stop();
        codec.release();
    }

    /** A GlesUpscaler whose constructor never ran (no GL thread): only its frame queue is real. */
    private static GlesUpscaler fakeUpscaler(UpscalingFrameQueue queue, boolean frameWarp) throws Exception {
        GlesUpscaler upscaler = unconstructed(GlesUpscaler.class);
        ReflectionHelpers.setField(upscaler, "frames", queue);
        ReflectionHelpers.setField(upscaler, "frameWarp", frameWarp);
        return upscaler;
    }

    private static <T> T unconstructed(Class<T> type) throws Exception {
        Field theUnsafe = Class.forName("sun.misc.Unsafe").getDeclaredField("theUnsafe");
        theUnsafe.setAccessible(true);
        Object unsafe = theUnsafe.get(null);
        return type.cast(unsafe.getClass().getMethod("allocateInstance", Class.class).invoke(unsafe, type));
    }

    @Implements(MediaCodec.class)
    public static class CapturingCodec extends ShadowMediaCodec {
        static final List<Integer> renderedWithoutTimestamp = new ArrayList<>();
        static final List<Integer> droppedWithoutTimestamp = new ArrayList<>();
        static final Map<Integer, Long> timestamped = new LinkedHashMap<>();

        @Implementation public void releaseOutputBuffer(int index, boolean render) {
            if (render) renderedWithoutTimestamp.add(index);
            else droppedWithoutTimestamp.add(index);
        }

        @Implementation public void releaseOutputBuffer(int index, long timestampNs) {
            timestamped.put(index, timestampNs);
        }
    }
}
