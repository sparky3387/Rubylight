/** Offline tests for Work video decoder dispatch, reconfiguration, IDR retry and immediate clear. */
package com.limelight.workstation;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.graphics.SurfaceTexture;
import android.view.Surface;

import androidx.annotation.NonNull;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;

/** Covers frame dispatch, codec/reconfigure switches, IDR retry and immediate clear without hardware. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class WorkVideoDecoderTest {
    private static final class FakeSink implements WorkVideoDecoder.CodecSink {
        String mime;
        int width;
        int height;
        Surface surface;
        boolean configureFails;
        boolean queueResult = true;
        boolean deferOutput;
        int queueCalls;
        int releaseCalls;
        final List<Boolean> keyFlags = new ArrayList<>();
        final List<byte[]> queued = new ArrayList<>();
        final java.util.ArrayDeque<Long> readyPts = new java.util.ArrayDeque<>();

        @Override
        public void configure(@NonNull String mime, int width, int height,
                              @NonNull Surface surface, @NonNull byte[] accessUnit,
                              int offset, int length) throws IOException {
            if (configureFails) throw new IOException("configure refused");
            this.mime = mime;
            this.width = width;
            this.height = height;
            this.surface = surface;
            readyPts.clear();
        }

        @Override
        public boolean queueAccessUnit(@NonNull byte[] data, int offset, int length,
                                       long presentationTimeUs, boolean keyFrame) {
            queueCalls++;
            if (!queueResult) return false;
            keyFlags.add(keyFrame);
            queued.add(Arrays.copyOfRange(data, offset, offset + length));
            readyPts.addLast(presentationTimeUs);
            return true;
        }

        @Override
        public boolean drainOutput(@NonNull java.util.function.LongConsumer onRenderedPtsUs) {
            if (deferOutput || readyPts.isEmpty()) return true;
            while (!readyPts.isEmpty()) {
                onRenderedPtsUs.accept(readyPts.removeFirst());
            }
            return true;
        }

        @Override
        public void release() {
            releaseCalls++;
            readyPts.clear();
        }
    }

    private static final class FakeFactory implements WorkVideoDecoder.CodecFactory {
        final List<FakeSink> sinks = new ArrayList<>();
        boolean configureFails;

        @NonNull
        @Override
        public WorkVideoDecoder.CodecSink create() {
            FakeSink sink = new FakeSink();
            sink.configureFails = configureFails;
            sinks.add(sink);
            return sink;
        }

        FakeSink last() {
            return sinks.get(sinks.size() - 1);
        }
    }

    private final List<Surface> surfaces = new ArrayList<>();
    private final List<SurfaceTexture> textures = new ArrayList<>();

    private Surface surface() {
        SurfaceTexture texture = new SurfaceTexture(0);
        textures.add(texture);
        Surface surface = new Surface(texture);
        surfaces.add(surface);
        return surface;
    }

    @After
    public void releaseTestSurfaces() {
        for (Surface surface : surfaces) surface.release();
        for (SurfaceTexture texture : textures) texture.release();
    }

    private static WorkVideoDecoder.Frame frame(long window, String codec, int width, int height,
                                                boolean idr, int number, String payload) {
        byte[] bytes = payload.getBytes(StandardCharsets.UTF_8);
        return new WorkVideoDecoder.Frame(window, 1, codec, width, height,
                16_000L * number, idr, 100L + number, number, bytes, 0, bytes.length);
    }

    @Test
    public void dispatchesH264HevcAv1IdrAndDeltaAndWipesEachFrame() {
        FakeFactory factory = new FakeFactory();
        List<String> keyframeRequests = new ArrayList<>();
        WorkVideoDecoder decoder = new WorkVideoDecoder(factory, () -> keyframeRequests.add("idr"));
        Surface target = surface();
        decoder.setSurface(7, target);
        assertEquals(1, keyframeRequests.size());
        assertTrue(decoder.isBlanked());

        WorkVideoDecoder.Frame idr = frame(7, "h264", 1280, 720, true, 1, "h264-idr");
        byte[] raw = idr.copyBytes();
        decoder.decode(idr);
        assertEquals(1, factory.sinks.size());
        FakeSink first = factory.last();
        assertEquals(WorkVideoDecoder.MIME_H264, first.mime);
        assertEquals(1280, first.width);
        assertEquals(720, first.height);
        assertEquals(target, first.surface);
        assertEquals(1, first.queueCalls);
        assertEquals(Arrays.asList(Boolean.TRUE), first.keyFlags);
        assertEquals("h264-idr", new String(first.queued.get(0), StandardCharsets.UTF_8));
        assertTrue("Frame payload is wiped after consumption",
                Arrays.equals(new byte[raw.length], idr.copyBytes()));
        assertFalse(decoder.isBlanked());
        assertEquals(WorkVideoDecoder.MIME_H264, decoder.activeCodec());

        WorkVideoDecoder.Frame delta = frame(7, "h264", 1280, 720, false, 2, "h264-p");
        decoder.decode(delta);
        assertEquals(2, first.queueCalls);
        assertEquals(Arrays.asList(Boolean.TRUE, Boolean.FALSE), first.keyFlags);
        assertTrue(keyframeRequests.size() >= 1);

        // Codec switch requires a fresh IDR and releases the old decoder.
        WorkVideoDecoder.Frame hevcDelta = frame(7, "hevc", 1280, 720, false, 3, "hevc-p");
        decoder.decode(hevcDelta);
        assertEquals(1, first.releaseCalls);
        assertTrue(decoder.isBlanked());
        assertEquals(1, factory.sinks.size());
        assertTrue("Delta after codec switch requests an IDR", keyframeRequests.size() >= 2);

        WorkVideoDecoder.Frame hevcIdr = frame(7, "hevc", 1920, 1080, true, 4, "hevc-idr");
        decoder.decode(hevcIdr);
        assertEquals(2, factory.sinks.size());
        FakeSink second = factory.last();
        assertEquals(WorkVideoDecoder.MIME_HEVC, second.mime);
        assertEquals(1920, second.width);
        assertEquals(1080, second.height);
        assertEquals(Arrays.asList(Boolean.TRUE), second.keyFlags);
        assertFalse(decoder.isBlanked());

        // Resolution and codec change to AV1.
        WorkVideoDecoder.Frame av1 = frame(7, "av1", 2560, 1440, true, 5, "av1-idr");
        decoder.decode(av1);
        assertEquals(3, factory.sinks.size());
        FakeSink third = factory.last();
        assertEquals(WorkVideoDecoder.MIME_AV1, third.mime);
        assertEquals(2560, third.width);
        assertEquals(1440, third.height);
        assertEquals(1, second.releaseCalls);
        assertFalse(decoder.isBlanked());
    }

    @Test
    public void decodeErrorReleasesRequestsIdrAndDropsDeltasUntilNextIdr() {
        FakeFactory factory = new FakeFactory();
        List<String> requests = new ArrayList<>();
        WorkVideoDecoder decoder = new WorkVideoDecoder(factory,
                () -> requests.add("idr"), blank -> { });
        decoder.setSurface(7, surface());
        int before = requests.size();
        decoder.decode(frame(7, "h264", 1280, 720, true, 1, "idr"));
        FakeSink first = factory.last();
        assertEquals(1, first.queueCalls);

        first.queueResult = false;
        decoder.decode(frame(7, "h264", 1280, 720, false, 2, "broken"));
        assertEquals(1, first.releaseCalls);
        assertTrue(decoder.isBlanked());
        assertNull(decoder.activeCodec());
        assertTrue(requests.size() > before);

        // Deltas are refused until an IDR arrives, without creating another codec.
        decoder.decode(frame(7, "h264", 1280, 720, false, 3, "orphan"));
        assertEquals(1, factory.sinks.size());

        decoder.decode(frame(7, "h264", 1280, 720, true, 4, "recovered"));
        assertEquals(2, factory.sinks.size());
        FakeSink second = factory.last();
        assertEquals(1, second.queueCalls);
        assertEquals(Arrays.asList(Boolean.TRUE), second.keyFlags);
        assertFalse(decoder.isBlanked());
    }

    @Test
    public void surfaceChangeClearAndConfigureFailureImmediatelyReleaseAndBlank() {
        FakeFactory factory = new FakeFactory();
        List<String> requests = new ArrayList<>();
        List<Boolean> blanks = new ArrayList<>();
        WorkVideoDecoder decoder = new WorkVideoDecoder(factory,
                () -> requests.add("idr"), blanks::add);
        Surface first = surface();
        decoder.setSurface(7, first);
        decoder.decode(frame(7, "h264", 1280, 720, true, 1, "idr"));
        FakeSink active = factory.last();
        assertFalse(decoder.isBlanked());

        Surface second = surface();
        decoder.onSurfaceChanged(7, second);
        assertEquals(1, active.releaseCalls);
        assertTrue(decoder.isBlanked());
        assertNull(decoder.activeCodec());
        assertTrue(requests.size() >= 2);
        decoder.decode(frame(7, "h264", 1280, 720, false, 2, "stale-delta"));
        assertEquals(1, factory.sinks.size());
        decoder.decode(frame(7, "h264", 1280, 720, true, 3, "new-idr"));
        assertEquals(2, factory.sinks.size());
        assertEquals(second, factory.last().surface);

        // clear() releases synchronously, blanks and discards state.
        FakeSink current = factory.last();
        decoder.clear();
        assertEquals(1, current.releaseCalls);
        assertTrue(decoder.isBlanked());
        assertNull(decoder.activeCodec());
        assertTrue(blanks.contains(true));
        assertFalse(decoder.hasCodec());

        // A configure failure fails closed, blanks and requests another IDR.
        factory.configureFails = true;
        int requestsBefore = requests.size();
        decoder.decode(frame(7, "h264", 1280, 720, true, 4, "fails"));
        assertNull(decoder.activeCodec());
        assertTrue(decoder.isBlanked());
        assertTrue(requests.size() > requestsBefore);
    }

    @Test
    public void routesFramesBySurfaceKeyAndDropsUnmappedSurfaces() {
        FakeFactory factory = new FakeFactory();
        WorkVideoDecoder decoder = new WorkVideoDecoder(factory, null);
        Surface surface7 = surface();
        Surface surface8 = surface();
        decoder.setSurface(7, surface7);
        decoder.setSurface(8, surface8);
        decoder.decode(frame(9, "h264", 800, 600, true, 1, "unmapped"));
        assertTrue(factory.sinks.isEmpty());
        assertTrue(decoder.isBlanked());

        decoder.decode(frame(7, "h264", 800, 600, true, 2, "window-seven"));
        assertEquals(1, factory.sinks.size());
        assertEquals(surface7, factory.last().surface);
        decoder.decode(frame(8, "h264", 800, 600, true, 3, "window-eight"));
        assertEquals(2, factory.sinks.size());
        assertEquals(surface8, factory.last().surface);
        assertEquals(1, factory.sinks.get(0).releaseCalls);

        decoder.removeSurface(8);
        assertEquals(1, factory.last().releaseCalls);
        assertTrue(decoder.isBlanked());
        assertEquals(1, decoder.surfaceCount());
    }

    @Test
    public void unsupportedCodecRequestsKeyframeAndNeverConfigures() {
        FakeFactory factory = new FakeFactory();
        List<String> requests = new ArrayList<>();
        WorkVideoDecoder decoder = new WorkVideoDecoder(factory, () -> requests.add("idr"));
        decoder.setSurface(7, surface());
        decoder.decode(frame(7, "vp9", 1280, 720, true, 1, "unsupported"));
        assertTrue(factory.sinks.isEmpty());
        assertTrue(decoder.isBlanked());
        assertFalse(requests.isEmpty());
        assertNotNull(WorkVideoDecoder.mimeForCodec("avc"));
        assertEquals(WorkVideoDecoder.MIME_AV1, WorkVideoDecoder.mimeForCodec("av01"));
        assertNull(WorkVideoDecoder.mimeForCodec("vp9"));
    }

    @Test
    public void sameSizeWindowSwitchForcesFreshCodecAndDrainsLoneIdrIndependently() {
        FakeFactory factory = new FakeFactory();
        List<String> confirmed = new ArrayList<>();
        final boolean[] acceptConfirm = {true};
        WorkVideoDecoder decoder = new WorkVideoDecoder(factory, null);
        decoder.setPresentationListener(new WorkVideoDecoder.FramePresentationListener() {
            @Override public boolean onFrameRendered(long window, long incarnation, long revision,
                                                     int width, int height) {
                confirmed.add(window + ":" + incarnation + ":" + revision);
                return acceptConfirm[0];
            }
            @Override public void onPresentationBlanked(long window) { }
        });
        Surface sharedSurface = surface();
        decoder.setSurface(0L, sharedSurface);

        // Window A (1280x720) renders and unblanks.
        decoder.decode(frame(101L, "h264", 1280, 720, true, 1, "winA-idr"));
        assertEquals(1, factory.sinks.size());
        assertFalse(decoder.isBlanked());
        assertEquals(Arrays.asList("101:1:101"), confirmed);

        // Switch to SAME-SIZE Window B (1280x720) with delayed output:
        // Window A's codec MUST be released, decoder MUST blank, and Window B MUST NOT confirm
        // from Window A's prior rendered output!
        WorkVideoDecoder.CodecFactory deferredFactory = () -> {
            FakeSink s = new FakeSink();
            s.deferOutput = true;
            factory.sinks.add(s);
            return s;
        };
        WorkVideoDecoder delayed = new WorkVideoDecoder(deferredFactory, null);
        List<String> delayedConfirmed = new ArrayList<>();
        delayed.setPresentationListener(new WorkVideoDecoder.FramePresentationListener() {
            @Override public boolean onFrameRendered(long window, long incarnation, long revision,
                                                     int width, int height) {
                delayedConfirmed.add(window + ":" + incarnation + ":" + revision);
                return acceptConfirm[0];
            }
            @Override public void onPresentationBlanked(long window) { }
        });
        delayed.setSurface(0L, sharedSurface);

        delayed.decode(frame(101L, "h264", 1280, 720, true, 1, "winA-idr"));
        FakeSink sinkA = factory.last();
        assertTrue(delayed.isBlanked());
        sinkA.deferOutput = false;
        delayed.drainOutput();
        assertFalse(delayed.isBlanked());
        assertEquals(Arrays.asList("101:1:101"), delayedConfirmed);

        // Now switch to same-size Window B while output is still deferred:
        delayed.decode(frame(202L, "h264", 1280, 720, true, 2, "winB-idr"));
        FakeSink sinkB = factory.last();
        assertEquals("Same-size window switch must release previous codec", 1, sinkA.releaseCalls);
        assertTrue("Window B must remain blanked until its own output drains", delayed.isBlanked());
        assertEquals("Window B must never confirm from Window A's output",
                1, delayedConfirmed.size());

        // Independent drainOutput() with NO second input frame confirms Window B's lone IDR!
        sinkB.deferOutput = false;
        delayed.drainOutput();
        assertFalse(delayed.isBlanked());
        assertEquals(Arrays.asList("101:1:101", "202:1:102"), delayedConfirmed);

        // Incarnation change on same window also forces fresh codec; failed confirmation keeps blank!
        acceptConfirm[0] = false;
        byte[] payload = "winB-inc2".getBytes(StandardCharsets.UTF_8);
        delayed.decode(new WorkVideoDecoder.Frame(202L, 2L, "h264", 1280, 720, 48_000L, true,
                103L, 3, payload, 0, payload.length));
        FakeSink sinkB2 = factory.last();
        assertEquals(1, sinkB.releaseCalls);
        sinkB2.deferOutput = false;
        delayed.drainOutput();
        assertTrue("Decoder must remain blanked if presentation confirmation fails",
                delayed.isBlanked());
    }

    @Test
    public void highBitUnsignedSurfaceIdLongMinValueDecodesAndRendersCleanly() {
        FakeFactory factory = new FakeFactory();
        List<Long> confirmedWindows = new ArrayList<>();
        WorkVideoDecoder decoder = new WorkVideoDecoder(factory, null);
        decoder.setPresentationListener(new WorkVideoDecoder.FramePresentationListener() {
            @Override public boolean onFrameRendered(long window, long incarnation, long revision,
                                                     int width, int height) {
                confirmedWindows.add(window);
                return true;
            }
            @Override public void onPresentationBlanked(long window) { }
        });
        Surface target = surface();
        decoder.setSurface(Long.MIN_VALUE, target);
        decoder.decode(frame(Long.MIN_VALUE, "h264", 1280, 720, true, 1, "high-bit-idr"));
        assertEquals(1, factory.sinks.size());
        assertEquals(target, factory.last().surface);
        assertFalse(decoder.isBlanked());
        assertEquals(Arrays.asList(Long.MIN_VALUE), confirmedWindows);
    }

    @Test
    public void failedConfirmationOnAlreadyVisibleWindowBlanksAndNotifiesListener() {
        FakeFactory factory = new FakeFactory();
        List<Boolean> blankHistory = new ArrayList<>();
        List<Long> blankedWindows = new ArrayList<>();
        final boolean[] acceptConfirm = {true};
        WorkVideoDecoder decoder = new WorkVideoDecoder(factory, null, blankHistory::add);
        decoder.setPresentationListener(new WorkVideoDecoder.FramePresentationListener() {
            @Override
            public boolean onFrameRendered(long window, long incarnation, long revision,
                                           int width, int height) {
                return acceptConfirm[0];
            }

            @Override
            public void onPresentationBlanked(long window) {
                blankedWindows.add(window);
            }
        });
        decoder.setSurface(0L, surface());

        // Frame 1 confirms and makes window 101 visible.
        decoder.decode(frame(101L, "h264", 1280, 720, true, 1, "idr-visible"));
        assertEquals(1, factory.sinks.size());
        assertFalse("Window 101 must be visible after confirmation", decoder.isBlanked());
        assertEquals(Collections.singletonList(Boolean.FALSE), blankHistory);
        assertTrue(blankedWindows.isEmpty());

        // Subsequent frame 2 on the SAME existing codec/window fails confirmation:
        // decoder MUST immediately re-blank and invoke onPresentationBlanked(101)!
        acceptConfirm[0] = false;
        decoder.decode(frame(101L, "h264", 1280, 720, false, 2, "delta-unconfirmed"));
        assertEquals("Same codec stayed active for delta frame", 1, factory.sinks.size());
        assertTrue("Already-visible window must blank immediately when confirmation fails",
                decoder.isBlanked());
        assertEquals(Arrays.asList(Boolean.FALSE, Boolean.TRUE), blankHistory);
        assertEquals(Collections.singletonList(101L), blankedWindows);
    }
}
