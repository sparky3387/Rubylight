/** Offline integration tests for Work session controller media drain and teardown wiring. */
package com.limelight.workstation;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.graphics.SurfaceTexture;
import android.view.Surface;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;

import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeApiException;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.Json;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Deque;
import java.util.List;
import java.util.concurrent.atomic.AtomicReference;

/** Verifies polling drains video/audio/clipboard and every loss path clears live media. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class WorkSessionControllerMediaTest {
    private static final String STATUS_ACTIVE = "{"
            + "\"revision\":7,\"generation\":2,\"phase\":\"active\",\"ready\":true,"
            + "\"controller\":{\"role\":\"control\",\"device\":\"Laptop\",\"since_unix_ms\":1792303200000},"
            + "\"caller\":{\"role\":\"control\",\"wan\":false,\"control\":true,\"terminal\":true,"
            + "\"clipboard_read\":true,\"clipboard_write\":true,\"files_read\":true,\"files_write\":false,"
            + "\"notifications\":true,\"approval_required\":false,"
            + "\"peripherals\":[\"playback\"]},\"displays\":2,\"apps\":3}";

    private static final String STATUS_REVOKED = "{"
            + "\"revision\":8,\"generation\":2,\"phase\":\"active\",\"ready\":true,"
            + "\"controller\":{\"role\":\"control\",\"device\":\"Laptop\",\"since_unix_ms\":1792303200000},"
            + "\"caller\":{\"role\":\"control\",\"wan\":false,\"control\":true,\"terminal\":true,"
            + "\"clipboard_read\":false,\"clipboard_write\":false,\"files_read\":false,\"files_write\":false,"
            + "\"notifications\":false,\"approval_required\":false,\"peripherals\":[]},"
            + "\"displays\":2,\"apps\":3}";

    private static final String TICKET_JSON = "{"
            + "\"result\":\"ticket\",\"request_id\":1,\"ticket\":{"
            + "\"attachment_token\":\"opaque-attachment\",\"generation\":2,\"role\":\"control\","
            + "\"scope\":\"e3f9c2a1b6d548e0\",\"work_alpn\":\"rubylight-work/1\",\"work_port\":47991}}";

    private static final String HANDOFF_RELEASED_JSON = "{"
            + "\"result\":\"ticket\",\"request_id\":2,\"ticket\":{"
            + "\"attachment_token\":\"retired-ticket\",\"generation\":2,\"role\":\"released\","
            + "\"scope\":\"e3f9c2a1b6d548e0\",\"work_alpn\":\"rubylight-work/1\",\"work_port\":47991}}";

    private static final class FakeSink implements WorkVideoDecoder.CodecSink {
        String mime;
        int width;
        int height;
        int releaseCalls;
        final List<String> queued = new ArrayList<>();
        final Deque<Long> readyPts = new ArrayDeque<>();
        boolean queueResult = true;

        @Override
        public void configure(@NonNull String mime, int width, int height,
                              @NonNull Surface surface, @NonNull byte[] accessUnit,
                              int offset, int length) throws IOException {
            this.mime = mime;
            this.width = width;
            this.height = height;
            readyPts.clear();
        }

        @Override
        public boolean queueAccessUnit(@NonNull byte[] data, int offset, int length,
                                       long presentationTimeUs, boolean keyFrame) {
            if (!queueResult) return false;
            queued.add(new String(Arrays.copyOfRange(data, offset, offset + length),
                    StandardCharsets.UTF_8));
            readyPts.addLast(presentationTimeUs);
            return true;
        }

        @Override
        public boolean drainOutput(@NonNull java.util.function.LongConsumer onRenderedPtsUs) {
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

    private static final class FakeVideoFactory implements WorkVideoDecoder.CodecFactory {
        final List<FakeSink> sinks = new ArrayList<>();

        @NonNull
        @Override
        public WorkVideoDecoder.CodecSink create() {
            FakeSink sink = new FakeSink();
            sinks.add(sink);
            return sink;
        }
    }

    private static final class FakeAudioSink implements WorkAudioPlayer.AudioSink {
        final List<String> events = new ArrayList<>();
        final List<short[]> writes = new ArrayList<>();
        int capacity = Integer.MAX_VALUE;

        @Override
        public void start() {
            events.add("start");
        }

        @Override
        public void write(@NonNull short[] samples, int offset, int count) {
            events.add("write:" + count);
            writes.add(Arrays.copyOfRange(samples, offset, offset + count));
        }

        @Override
        public int writeNonBlocking(@NonNull short[] samples, int offset, int count) {
            if (capacity == Integer.MAX_VALUE) {
                write(samples, offset, count);
                return count;
            }
            if (capacity <= 0) return 0;
            int accepted = Math.min(count, capacity);
            capacity -= accepted;
            write(samples, offset, accepted);
            return accepted;
        }

        @Override
        public void pauseAndFlush() {
            events.add("pause+flush");
        }

        @Override
        public void release() {
            events.add("release");
        }
    }

    private static final class FakeAudioFactory implements WorkAudioPlayer.SinkFactory {
        final List<FakeAudioSink> sinks = new ArrayList<>();

        @NonNull
        @Override
        public WorkAudioPlayer.AudioSink create() {
            FakeAudioSink sink = new FakeAudioSink();
            sinks.add(sink);
            return sink;
        }
    }

    private static final class FakeClipboard implements WorkClipboardBridge.LocalClipboard {
        String text;
        @Nullable Runnable listener;
        int setListenerCalls;
        int clearListenerCalls;
        int writeCalls;
        int imageWriteCalls;
        WorkClipboardBridge.Image image;

        @Override
        @Nullable
        public String readText() {
            return text;
        }

        @Override
        public boolean writeText(@NonNull String next) {
            writeCalls++;
            text = next;
            return true;
        }

        @Override
        @Nullable
        public WorkClipboardBridge.Image readImage() {
            return image;
        }

        @Override
        public boolean writeImage(@NonNull WorkClipboardBridge.Image next) {
            imageWriteCalls++;
            image = next;
            return true;
        }

        @Override
        public void setListener(@Nullable Runnable next) {
            setListenerCalls++;
            listener = next;
        }

        @Override
        public void clearListener() {
            clearListenerCalls++;
            listener = null;
        }

        void changeLocal(String next) {
            text = next;
            if (listener != null) listener.run();
        }
    }

    private static final class MediaBridge extends WorkTestBridge {
        final Deque<WorkVideoDecoder.Frame> frames = new ArrayDeque<>();
        final Deque<short[]> audio = new ArrayDeque<>();
        final Deque<Long> audioDeadlines = new ArrayDeque<>();
        final List<String> controlOps = new ArrayList<>();
        WorkSessionBridge.ClipboardText clipboard;
        WorkSessionBridge.ClipboardImage clipboardImage;
        String copiedText;
        String pollEvent;
        String pollService;

        @Override
        @Nullable
        public WorkVideoDecoder.Frame pollVideoFrame() {
            return frames.pollFirst();
        }

        @Override
        @Nullable
        public short[] pollAudioBlock() {
            return audio.pollFirst();
        }

        @Override
        @Nullable
        public WorkSessionBridge.AudioBlock pollAudioBlockWithDeadline() {
            short[] next = audio.pollFirst();
            if (next == null) return null;
            Long explicit = audioDeadlines.pollFirst();
            long deadline = explicit != null ? explicit
                    : System.nanoTime() + WorkAudioPlayer.PENDING_DEADLINE_NANOS;
            return new WorkSessionBridge.AudioBlock(next, deadline);
        }

        @Override
        @Nullable
        public WorkSessionBridge.ClipboardText pollClipboard() {
            WorkSessionBridge.ClipboardText item = clipboard;
            clipboard = null;
            return item;
        }

        @Override
        @Nullable
        public WorkSessionBridge.ClipboardImage pollClipboardImage() {
            WorkSessionBridge.ClipboardImage item = clipboardImage;
            clipboardImage = null;
            return item;
        }

        @Override
        public boolean copyClipboardText(@NonNull String text) {
            copiedText = text;
            return true;
        }

        @Override
        public long noteLocalClipboardChange() {
            clipboard = null;
            clipboardImage = null;
            return super.noteLocalClipboardChange();
        }

        @Override
        public boolean controlChannel(@NonNull String opJson) {
            controlOps.add(opJson);
            return true;
        }

        @Override
        public String lastPollEvent() {
            return pollEvent;
        }

        @Override
        public String lastPollService() {
            return pollService;
        }
    }

    private static final class RecordingHost implements WorkSessionController.Host {
        @Override
        public void bindWorkState(@Nullable WorkHostState state) {
        }

        @Override
        public void onWorkError(@NonNull String action, @NonNull NativeApiException error) {
        }
    }

    private final NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
    private final MediaBridge bridge = new MediaBridge();
    private final FakeVideoFactory videoFactory = new FakeVideoFactory();
    private final FakeAudioFactory audioFactory = new FakeAudioFactory();
    private final FakeClipboard clipboard = new FakeClipboard();
    private final byte[] certDer = new byte[]{1, 2, 3, 4};

    private static final class Fixture {
        WorkSessionController controller;
        WorkVideoDecoder decoder;
        WorkAudioPlayer audioPlayer;
        WorkClipboardBridge clipboardBridge;
    }

    private Fixture createController() {
        return createController(Runnable::run);
    }

    private Fixture createController(@NonNull java.util.concurrent.Executor mainExecutor) {
        ComputerDetails host = NativeApiFixtures.nativeHost("pc", "PC", true);
        HostEndpoint endpoint = HostEndpoint.of(host, "unique", NativeApiFixtures.crypto());
        NativeApiClient client = new NativeApiClient(transport, endpoint);
        Fixture fixture = new Fixture();
        AtomicReference<WorkSessionController> ref = new AtomicReference<>();
        fixture.decoder = new WorkVideoDecoder(videoFactory, () -> {
            WorkSessionController current = ref.get();
            if (current != null) current.requestKeyframe();
        });
        fixture.audioPlayer = new WorkAudioPlayer(audioFactory);
        fixture.clipboardBridge = new WorkClipboardBridge(clipboard, null);
        fixture.controller = new WorkSessionController(client, bridge, certDer,
                new RecordingHost(), Runnable::run, mainExecutor,
                fixture.decoder, fixture.audioPlayer, fixture.clipboardBridge);
        ref.set(fixture.controller);
        return fixture;
    }

    private void attach(Fixture fixture) {
        transport.reply("pc", "workstation.status", NativeApiFixtures.ok(STATUS_ACTIVE));
        fixture.controller.refresh(true);
        transport.reply("pc", "workstation.session", NativeApiFixtures.ok(TICKET_JSON));
        fixture.controller.start();
        assertTrue(fixture.controller.isConnected());
        assertNotNull(fixture.controller.attachedTicketToken());
    }

    private static Surface surface() {
        return new Surface(new SurfaceTexture(0));
    }

    private static WorkVideoDecoder.Frame frame(boolean idr, int number, String payload) {
        byte[] bytes = payload.getBytes(StandardCharsets.UTF_8);
        return new WorkVideoDecoder.Frame(7, 1, "h264", 1280, 720, 16_000L * number, idr,
                50L + number, number, bytes, 0, bytes.length);
    }

    private static int countContaining(List<String> ops, String needle) {
        int count = 0;
        for (String op : ops) if (op.contains(needle)) count++;
        return count;
    }

    @Test
    public void pollDrainsVideoAudioAndClipboardAndStartsChannelsOnce() {
        Fixture fixture = createController();
        attach(fixture);
        assertTrue(countContaining(bridge.controlOps, "begin_audio") >= 1);
        assertTrue(countContaining(bridge.controlOps, "begin_clipboard") >= 1);

        fixture.decoder.setSurface(7, surface());
        WorkVideoDecoder.Frame idr = frame(true, 1, "idr-frame");
        bridge.frames.add(idr);
        bridge.audio.add(new short[]{10, 20, 30, 40});
        bridge.clipboard = new WorkSessionBridge.ClipboardText(3, "host clip");
        int beginAudioBefore = countContaining(bridge.controlOps, "begin_audio");
        int beginClipboardBefore = countContaining(bridge.controlOps, "begin_clipboard");

        fixture.controller.pollLive();
        assertEquals(1, videoFactory.sinks.size());
        FakeSink sink = videoFactory.sinks.get(0);
        assertEquals(WorkVideoDecoder.MIME_H264, sink.mime);
        assertEquals(Collections.singletonList("idr-frame"), sink.queued);
        assertFalse(fixture.decoder.isBlanked());
        assertTrue("Frame bytes wiped after decode",
                Arrays.equals(new byte["idr-frame".length()], idr.copyBytes()));

        assertEquals(1, audioFactory.sinks.size());
        FakeAudioSink audio = audioFactory.sinks.get(0);
        assertEquals(Arrays.asList("start", "write:4"), audio.events);
        assertEquals(10, audio.writes.get(0)[0]);
        assertEquals(40, audio.writes.get(0)[3]);

        assertEquals("host clip", clipboard.text);
        assertEquals(1, clipboard.writeCalls);
        assertTrue(fixture.clipboardBridge.isReadGranted());
        assertTrue(fixture.clipboardBridge.isWriteGranted());
        assertTrue(fixture.clipboardBridge.isListening());

        // Local clipboard changes flow back to the host only through the write grant.
        clipboard.changeLocal("device clip");
        assertEquals("device clip", bridge.copiedText);

        fixture.controller.pollLive();
        assertEquals("Channel begin commands are idempotent",
                beginAudioBefore, countContaining(bridge.controlOps, "begin_audio"));
        assertEquals(beginClipboardBefore,
                countContaining(bridge.controlOps, "begin_clipboard"));
    }

    @Test
    public void retryPendingDrainsFinalPartialBlockWhenPollReturnsEmpty() {
        Fixture fixture = createController();
        attach(fixture);
        fixture.controller.pollLive();
        bridge.audio.add(new short[]{1, 2, 3, 4});
        fixture.controller.pollLive();
        assertEquals(1, audioFactory.sinks.size());
        FakeAudioSink sink = audioFactory.sinks.get(0);
        assertEquals(1, sink.writes.size());

        sink.capacity = 0;
        bridge.audio.add(new short[]{5, 6, 7, 8});
        fixture.controller.pollLive();
        assertEquals("A full sink keeps the final block pending", 1, sink.writes.size());

        // Native poll now returns no new audio; the controller still retries the pending tail.
        sink.capacity = Integer.MAX_VALUE;
        fixture.controller.pollLive();
        assertEquals(2, sink.writes.size());
        assertArrayEquals(new short[]{5, 6, 7, 8}, sink.writes.get(1));
    }

    @Test
    public void expiredDrainedAudioDeadlineIsDroppedBeforeStartingSink() {
        Fixture fixture = createController();
        attach(fixture);
        short[] stale = {1, 2, 3, 4};
        bridge.audio.add(stale);
        bridge.audioDeadlines.add(System.nanoTime() - 1_000_000L);
        fixture.controller.pollLive();
        assertTrue("Expired audio must not open the AudioTrack sink",
                audioFactory.sinks.isEmpty());
        assertFalse(fixture.audioPlayer.isPlaying());
        assertArrayEquals("Expired samples are wiped", new short[4], stale);
    }

    @Test
    public void revokingGrantsStopsAudioAndClipboardImmediately() {
        Fixture fixture = createController();
        attach(fixture);
        fixture.controller.pollLive();
        bridge.audio.add(new short[]{1, 2, 3, 4});
        fixture.controller.pollLive();
        assertEquals(1, audioFactory.sinks.size());
        FakeAudioSink sink = audioFactory.sinks.get(0);
        assertTrue(fixture.audioPlayer.isPlaying());
        assertTrue(fixture.clipboardBridge.isListening());

        fixture.controller.applyStatusJson(Json.parseObject(STATUS_REVOKED));
        assertFalse(fixture.audioPlayer.isPlaying());
        assertFalse(fixture.audioPlayer.isEnabled());
        assertTrue(sink.events.contains("pause+flush"));
        assertTrue(sink.events.contains("release"));
        assertFalse(fixture.clipboardBridge.isListening());
        assertTrue(clipboard.listener == null);
        assertTrue(countContaining(bridge.controlOps, "stop_audio") >= 1);
        assertTrue(countContaining(bridge.controlOps, "stop_clipboard") >= 1);

        bridge.audio.add(new short[]{5, 6, 7, 8});
        bridge.clipboard = new WorkSessionBridge.ClipboardText(9, "must not paste");
        clipboard.text = null;
        int writesBefore = clipboard.writeCalls;
        fixture.controller.pollLive();
        assertEquals("Revoked audio blocks never restart playback",
                Arrays.asList("start", "write:4", "pause+flush", "release"), sink.events);
        assertNull(clipboard.text);
        assertEquals(writesBefore, clipboard.writeCalls);
        clipboard.changeLocal("revoked local");
        assertNull("Local copies are refused after write grant revocation", bridge.copiedText);
    }

    @Test
    public void channelStopEventAlsoImmediatelyStopsPlaybackAndClipboard() {
        Fixture fixture = createController();
        attach(fixture);
        fixture.controller.pollLive();
        assertTrue(fixture.audioPlayer.isEnabled());
        assertTrue(fixture.clipboardBridge.isListening());
        bridge.pollEvent = "stopped";
        bridge.pollService = "playback";
        fixture.controller.pollLive();
        assertFalse(fixture.audioPlayer.isEnabled());
        fixture.controller.pollLive();
        assertFalse("A host-stopped channel stays stopped while the grant is unchanged",
                fixture.audioPlayer.isEnabled());
        fixture.controller.takeInput();
        assertTrue(fixture.audioPlayer.isEnabled());
        bridge.pollEvent = "refused";
        bridge.pollService = "clipboard";
        fixture.controller.pollLive();
        assertFalse(fixture.clipboardBridge.isListening());
        fixture.controller.takeInput();
        assertTrue(fixture.clipboardBridge.isListening());
    }

    @Test
    public void decodeErrorAndSurfaceChangeRequestKeyframeThroughController() {
        Fixture fixture = createController();
        attach(fixture);
        fixture.decoder.setSurface(7, surface());
        assertTrue(bridge.controlOps.contains("{\"op\":\"request_keyframe\"}"));
        bridge.frames.add(frame(false, 1, "orphan-delta"));
        fixture.controller.pollLive();
        assertTrue(videoFactory.sinks.isEmpty());
        assertTrue("Outstanding surface IDR request is not spammed per dropped delta",
                countContaining(bridge.controlOps, "request_keyframe") >= 1);

        bridge.frames.add(frame(true, 2, "recovered"));
        fixture.controller.pollLive();
        assertEquals(1, videoFactory.sinks.size());
        assertEquals(Collections.singletonList("recovered"), videoFactory.sinks.get(0).queued);
        bridge.controlOps.clear();
        videoFactory.sinks.get(0).queueResult = false;
        bridge.frames.add(frame(false, 3, "decode-fails"));
        fixture.controller.pollLive();
        assertTrue(videoFactory.sinks.get(0).releaseCalls >= 1);
        assertTrue(fixture.decoder.isBlanked());
        assertTrue(bridge.controlOps.contains("{\"op\":\"request_keyframe\"}"));
    }

    @Test
    public void pauseAndHandoffClearAndBlankAllMedia() {
        Fixture fixture = createController();
        attach(fixture);
        fixture.decoder.setSurface(7, surface());
        bridge.frames.add(frame(true, 1, "idr"));
        bridge.audio.add(new short[]{1, 2, 3, 4});
        fixture.controller.pollLive();
        assertTrue(fixture.decoder.hasCodec());
        assertFalse(fixture.decoder.isBlanked());
        FakeSink videoSink = videoFactory.sinks.get(0);
        FakeAudioSink audioSink = audioFactory.sinks.get(0);

        // Activity pause blanks video and releases codec/audio/clipboard immediately.
        fixture.controller.onPause();
        assertTrue(fixture.decoder.isBlanked());
        assertFalse(fixture.decoder.hasCodec());
        assertTrue(videoSink.releaseCalls >= 1);
        assertFalse(fixture.audioPlayer.isPlaying());
        assertTrue(audioSink.events.contains("release"));
        assertFalse(fixture.clipboardBridge.isListening());

        // Resume and re-attach media state, then hand off control.
        fixture.controller.onResume();
        bridge.controlOps.clear();
        fixture.decoder.setSurface(7, surface());
        bridge.frames.add(frame(true, 2, "idr-2"));
        bridge.audio.add(new short[]{5, 6, 7, 8});
        fixture.controller.pollLive();
        assertTrue(fixture.decoder.hasCodec());
        FakeSink secondVideo = videoFactory.sinks.get(videoFactory.sinks.size() - 1);
        FakeAudioSink secondAudio = audioFactory.sinks.get(audioFactory.sinks.size() - 1);

        transport.reply("pc", "workstation.session",
                NativeApiFixtures.ok(HANDOFF_RELEASED_JSON));
        fixture.controller.handoff();
        assertTrue(fixture.decoder.isBlanked());
        assertTrue(secondVideo.releaseCalls >= 1);
        assertTrue(secondAudio.events.contains("pause+flush"));
        assertTrue(secondAudio.events.contains("release"));
        assertFalse(fixture.clipboardBridge.isListening());
        assertEquals(1, bridge.detachCount);
    }

    @Test
    public void connectionLossObservedByPollClearsAndBlanksAllMedia() {
        Fixture fixture = createController();
        attach(fixture);
        fixture.decoder.setSurface(7, surface());
        bridge.frames.add(frame(true, 1, "idr"));
        bridge.audio.add(new short[]{1, 2, 3, 4});
        fixture.controller.pollLive();
        assertTrue(fixture.decoder.hasCodec());
        FakeSink videoSink = videoFactory.sinks.get(0);
        FakeAudioSink audioSink = audioFactory.sinks.get(0);
        assertTrue(fixture.clipboardBridge.isListening());

        bridge.connected = false;
        fixture.controller.pollLive();
        assertTrue(fixture.decoder.isBlanked());
        assertTrue(videoSink.releaseCalls >= 1);
        assertTrue(audioSink.events.contains("pause+flush"));
        assertTrue(audioSink.events.contains("release"));
        assertFalse(fixture.audioPlayer.isPlaying());
        assertFalse(fixture.clipboardBridge.isListening());
        assertEquals(1, bridge.detachCount);
        assertNull(fixture.controller.attachedTicketToken());
    }

    @Test
    public void explicitBrowserCopyFencesQueuedRemoteClipboardAndKeepsNewerContentAndFileOffers() {
        List<Runnable> deferredMain = new ArrayList<>();
        Fixture fixture = createController(deferredMain::add);
        transport.reply("pc", "workstation.status", NativeApiFixtures.ok(STATUS_ACTIVE
                .replace("\"displays\":2", "\"capabilities\":{\"clipboard_image\":true},"
                        + "\"displays\":2")));
        fixture.controller.refresh(true);
        transport.reply("pc", "workstation.session", NativeApiFixtures.ok(TICKET_JSON));
        fixture.controller.start();
        while (!deferredMain.isEmpty()) deferredMain.remove(0).run();
        fixture.controller.pollLive();
        while (!deferredMain.isEmpty()) deferredMain.remove(0).run();
        assertTrue(fixture.clipboardBridge.isReadGranted());

        clipboard.text = "invite-token";
        int textWritesBefore = clipboard.writeCalls;
        int imageWritesBefore = clipboard.imageWriteCalls;
        bridge.clipboard = new WorkSessionBridge.ClipboardText(3, "older remote text");
        bridge.clipboardImage = new WorkSessionBridge.ClipboardImage(3, 1, 1,
                new byte[]{1, 2, 3, 4});
        fixture.controller.pollLive();
        assertEquals("Remote text and image callbacks are queued on the UI executor",
                2, deferredMain.size());

        bridge.localClipboardFenceRevision = 5;
        WorkHostState.AttachmentIdentity identity =
                fixture.controller.state().currentAttachmentIdentity();
        fixture.controller.noteLocalBrowserCodeCopied(identity);
        assertEquals(1, bridge.noteLocalClipboardChangeCalls);
        assertNull("Browser invite copy must never be exported as host clipboard text",
                bridge.copiedText);

        while (!deferredMain.isEmpty()) deferredMain.remove(0).run();
        assertEquals("invite-token", clipboard.text);
        assertEquals("Older remote text must not overwrite the copied invite",
                textWritesBefore, clipboard.writeCalls);
        assertNull("Older remote image must not overwrite the copied invite", clipboard.image);
        assertEquals(imageWritesBefore, clipboard.imageWriteCalls);

        // Even an older revision discovered after the fence is rejected by bridge ordering.
        bridge.clipboard = new WorkSessionBridge.ClipboardText(4, "late older text");
        fixture.controller.pollLive();
        while (!deferredMain.isEmpty()) deferredMain.remove(0).run();
        assertEquals("invite-token", clipboard.text);
        assertEquals(textWritesBefore, clipboard.writeCalls);

        // A newer remote revision is still legitimate inbound sync and applies normally.
        bridge.clipboard = new WorkSessionBridge.ClipboardText(6, "newer remote text");
        bridge.clipboardImage = new WorkSessionBridge.ClipboardImage(7, 1, 1,
                new byte[]{9, 8, 7, 6});
        fixture.controller.pollLive();
        while (!deferredMain.isEmpty()) deferredMain.remove(0).run();
        assertEquals("newer remote text", clipboard.text);
        assertEquals(textWritesBefore + 1, clipboard.writeCalls);
        assertNotNull(clipboard.image);
        assertArrayEquals(new byte[]{9, 8, 7, 6}, clipboard.image.rgba());
        assertEquals(imageWritesBefore + 1, clipboard.imageWriteCalls);

        // Explicit clipboard file offers remain available across the local copy fence.
        String sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        bridge.incomingClipboardFileOffers.add(new WorkSessionBridge.ClipboardFileOffer(
                8L, Collections.singletonList(new WorkSessionBridge.ClipboardFileEntry(
                        3L, 44L, 2L, 128L, sha, "offer.txt"))));
        fixture.controller.pollLive();
        while (!deferredMain.isEmpty()) deferredMain.remove(0).run();
        assertEquals(1, fixture.controller.state().fileOffers().size());
    }

    @Test
    public void clipboardImagesRequireTheHostCapabilityAndAvailableGrant() {
        Fixture fixture = createController();
        transport.reply("pc", "workstation.status", NativeApiFixtures.ok(STATUS_ACTIVE
                .replace("\"displays\":2", "\"capabilities\":{\"clipboard_image\":true},"
                        + "\"displays\":2")));
        fixture.controller.refresh(true);
        transport.reply("pc", "workstation.session", NativeApiFixtures.ok(TICKET_JSON));
        fixture.controller.start();
        fixture.controller.pollLive();
        bridge.clipboardImage = new WorkSessionBridge.ClipboardImage(5, 2, 1,
                new byte[]{1, 2, 3, 4, 5, 6, 7, 8});
        fixture.controller.pollLive();
        assertNotNull(clipboard.image);
        assertEquals(2, clipboard.image.width);
        assertEquals(1, clipboard.image.height);
        assertEquals(8, clipboard.image.byteCount());

        // Legacy host without clipboard_image never applies an image.
        clipboard.image = null;
        fixture.controller.applyStatusJson(Json.parseObject(STATUS_ACTIVE));
        bridge.clipboardImage = new WorkSessionBridge.ClipboardImage(6, 1, 1,
                new byte[]{9, 9, 9, 9});
        fixture.controller.pollLive();
        assertNull(clipboard.image);
    }

    @Test
    public void isolatedMicrophoneStartsOnlyWhenCapabilityGrantAndPermissionHoldAndStopsOnRevoke() throws Exception {
        Fixture fixture = createController();
        final boolean[] sourceStarted = {false};
        final boolean[] sourceStopped = {false};
        final int[] blocks = {0};
        WorkMicrophoneCapture.Source source = new WorkMicrophoneCapture.Source() {
            @Override public boolean start() {
                sourceStarted[0] = true;
                return true;
            }
            @Override public int read(@NonNull short[] buffer, int offset, int length) {
                synchronized (this) {
                    try {
                        wait(20);
                    } catch (InterruptedException interrupted) {
                        Thread.currentThread().interrupt();
                        return -1;
                    }
                }
                return 0;
            }
            @Override public void stop() {
                sourceStopped[0] = true;
                synchronized (this) {
                    notifyAll();
                }
            }
        };
        fixture.controller.setMicrophoneCaptureForTest(new WorkMicrophoneCapture(source, true,
                pcm -> blocks[0]++));
        String withMic = STATUS_ACTIVE
                .replace("\"peripherals\":[\"playback\"]",
                        "\"peripherals\":[\"playback\",\"microphone\"]")
                .replace("\"displays\":2", "\"capabilities\":{\"microphone\":true},"
                        + "\"displays\":2");
        transport.reply("pc", "workstation.status", NativeApiFixtures.ok(withMic));
        fixture.controller.refresh(true);
        transport.reply("pc", "workstation.session", NativeApiFixtures.ok(TICKET_JSON));
        fixture.controller.start();
        fixture.controller.pollLive();
        assertTrue(countContaining(bridge.controlOps, "\"direction\":\"microphone\"") >= 1);

        bridge.pollEvent = "bound";
        bridge.pollService = "microphone";
        fixture.controller.pollLive();
        assertTrue("Capture starts only after the host binds the microphone route",
                sourceStarted[0]);
        assertTrue(fixture.controller.state().isMicrophoneActive());

        // Revoking the grant stops capture and sends stop_audio microphone immediately.
        fixture.controller.applyStatusJson(Json.parseObject(STATUS_ACTIVE));
        assertTrue(sourceStopped[0]);
        assertFalse(fixture.controller.state().isMicrophoneActive());
        assertTrue(countContaining(bridge.controlOps, "stop_audio") >= 1);
    }

    @Test
    public void distinguishesStoppedFromRefusedForBoundedClipboardRebindAndInputFocusRecovery() {
        Fixture fixture = createController();
        attach(fixture);
        fixture.controller.pollLive();
        assertTrue(fixture.clipboardBridge.isListening());

        // 1. Clipboard "stopped" allows bounded rebind (up to 3 attempts), then latches on 4th.
        for (int attempt = 1; attempt <= 3; attempt++) {
            int opsBefore = countContaining(bridge.controlOps, "begin_clipboard");
            bridge.pollEvent = "stopped";
            bridge.pollService = "clipboard";
            fixture.controller.pollLive();
            bridge.pollEvent = null;
            bridge.pollService = null;
            assertTrue("Bounded clipboard stop rebind attempt " + attempt + " must re-enable clipboard",
                    fixture.clipboardBridge.isListening());
            assertEquals("Attempt " + attempt + " must issue begin_clipboard",
                    opsBefore + 1, countContaining(bridge.controlOps, "begin_clipboard"));
        }
        // 4th consecutive "stopped" without a successful "bound" latches clipboard stopped.
        int opsBeforeLatch = countContaining(bridge.controlOps, "begin_clipboard");
        bridge.pollEvent = "stopped";
        bridge.pollService = "clipboard";
        fixture.controller.pollLive();
        bridge.pollEvent = null;
        bridge.pollService = null;
        assertFalse("Exceeding bounded clipboard rebind attempts must latch stopped",
                fixture.clipboardBridge.isListening());
        assertEquals(opsBeforeLatch, countContaining(bridge.controlOps, "begin_clipboard"));

        // Explicit takeInput resets the latch, and "refused" latches immediately on 1st attempt.
        fixture.controller.takeInput();
        assertTrue(fixture.clipboardBridge.isListening());
        int opsBeforeRefused = countContaining(bridge.controlOps, "begin_clipboard");
        bridge.pollEvent = "refused";
        bridge.pollService = "clipboard";
        fixture.controller.pollLive();
        bridge.pollEvent = null;
        bridge.pollService = null;
        assertFalse("Clipboard refused must latch immediately without auto-rebind",
                fixture.clipboardBridge.isListening());
        assertEquals(opsBeforeRefused, countContaining(bridge.controlOps, "begin_clipboard"));

        // 2. Input "stopped" recovers on user focus/tap; "refused" stays latched until takeInput().
        bridge.surfaces = Collections.singletonList(new WorkSessionBridge.Surface(
                10L, 1L, WorkSessionBridge.SurfaceKind.APPLICATION, 1L, 0L, 1280, 720, true, true));
        fixture.controller.pollSurfaces();
        bridge.pollEvent = "stopped";
        bridge.pollService = "input";
        fixture.controller.pollLive();
        bridge.pollEvent = null;
        bridge.pollService = null;
        int inputBindsBefore = bridge.inputBegins.size();
        fixture.controller.pollLive();
        assertEquals("Input stays stopped until explicit user focus or tap",
                inputBindsBefore, bridge.inputBegins.size());

        fixture.controller.onUserSurfaceInteraction();
        assertEquals("User surface tap clears inputHostStopped when stopped (not refused)",
                inputBindsBefore + 1, bridge.inputBegins.size());

        bridge.pollEvent = "refused";
        bridge.pollService = "input";
        fixture.controller.pollLive();
        bridge.pollEvent = null;
        bridge.pollService = null;
        int inputBindsAfterRefused = bridge.inputBegins.size();
        fixture.controller.onUserSurfaceInteraction();
        fixture.controller.onFocusGained();
        assertEquals("Input refused must stay latched across tap and focus until takeInput()",
                inputBindsAfterRefused, bridge.inputBegins.size());

        fixture.controller.takeInput();
        assertEquals("Explicit takeInput() clears refused input latch",
                inputBindsAfterRefused + 1, bridge.inputBegins.size());
    }

    @Test
    public void unexpectedMicrophoneWorkerExitLatchesStoppedInsteadOfRestartLoop() throws Exception {
        Fixture fixture = createController();
        String micStatus = STATUS_ACTIVE
                .replace("\"peripherals\":[\"playback\"]", "\"peripherals\":[\"playback\",\"microphone\"]")
                .replace("\"displays\":2", "\"capabilities\":{\"microphone\":true},\"displays\":2");
        transport.reply("pc", "workstation.status", NativeApiFixtures.ok(micStatus));
        fixture.controller.refresh(true);
        transport.reply("pc", "workstation.session", NativeApiFixtures.ok(TICKET_JSON));
        fixture.controller.start();
        fixture.controller.state().setPeripheralClassEnabled("microphone", true);

        java.util.concurrent.atomic.AtomicInteger startCount = new java.util.concurrent.atomic.AtomicInteger();
        java.util.concurrent.CountDownLatch workerExited = new java.util.concurrent.CountDownLatch(1);
        WorkMicrophoneCapture failingCapture = new WorkMicrophoneCapture(
                new WorkMicrophoneCapture.Source() {
                    @Override public boolean start() {
                        startCount.incrementAndGet();
                        return true;
                    }
                    @Override public int read(@NonNull short[] buffer, int offset, int length) {
                        return -1; // Simulate AudioRecord.read() error on worker exit.
                    }
                    @Override public void stop() { }
                    @Override public void release() {
                        workerExited.countDown();
                    }
                }, true, pcm -> { });
        fixture.controller.setMicrophoneCaptureForTest(failingCapture);

        // Bind microphone and start capture once.
        bridge.pollEvent = "bound";
        bridge.pollService = "microphone";
        fixture.controller.pollLive();
        bridge.pollEvent = null;
        bridge.pollService = null;

        assertTrue("Capture worker must exit promptly on read() error",
                workerExited.await(2, java.util.concurrent.TimeUnit.SECONDS));
        // Wait briefly for the worker's finally block to finish setting active=false.
        long deadline = System.currentTimeMillis() + 1000;
        while (failingCapture.isActive() && System.currentTimeMillis() < deadline) {
            Thread.sleep(5);
        }
        assertFalse(failingCapture.isActive());
        assertEquals(1, startCount.get());

        // Subsequent poll ticks must detect unexpected exit and latch stopped (never restart in a loop).
        for (int i = 0; i < 5; i++) {
            fixture.controller.pollLive();
        }
        assertEquals("Unexpected capture worker exit must not restart in a tight loop",
                1, startCount.get());
        assertFalse(fixture.controller.state().isMicrophoneActive());
        assertTrue(countContaining(bridge.controlOps, "\"op\":\"stop_audio\",\"direction\":\"microphone\"") >= 1);
    }

}
