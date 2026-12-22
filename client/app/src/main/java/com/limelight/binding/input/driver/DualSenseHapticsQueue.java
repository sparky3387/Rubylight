package com.limelight.binding.input.driver;

import java.util.ArrayDeque;
import java.util.Arrays;

/** Bounded actuator PCM queue. No USB I/O is performed on the control receive thread. */
final class DualSenseHapticsQueue {
    static final int USB_FRAMES = 192; // Four 1 ms USB packets per submission.
    static final int USB_BYTES = USB_FRAMES * 8;
    static final long STALE_NS = 80_000_000L;
    static final long IDLE_NS = 100_000_000L;
    static final int START_WATERMARK_FRAMES = 480; // Two 5 ms packets before idle -> playing.
    static final long START_FLUSH_NS = 15_000_000L; // Flush short/single-packet tails after 15 ms.
    static final int FADE_FRAMES = 96; // ~2 ms linear fade-in / fade-out at 48 kHz.
    static final int MAX_FRAMES = 3840; // 80 ms bounded backlog; evict oldest on overflow.
    private static final int MAX_SEQ_GAP_KEEP = 2; // Preserve queue across a 1-packet gap.
    private static final int MAX_CHUNK_BYTES = 960;
    private static final int CHUNK_POOL_SIZE = 24;
    private final ArrayDeque<Chunk> chunks = new ArrayDeque<>();
    private final ArrayDeque<Chunk> freeChunks = new ArrayDeque<>(CHUNK_POOL_SIZE);
    private boolean haveSequence, haveNonzero, playing;
    private int sequence, queuedFrames;
    private long lastNonzero;
    private short lastLeft, lastRight;
    private short fadeInStartLeft, fadeInStartRight;
    private int fadeInRemaining;
    private short fadeOutStartLeft, fadeOutStartRight;
    private int fadeOutRemaining;

    private static final class Chunk {
        final byte[] pcm = new byte[MAX_CHUNK_BYTES];
        int length;
        long received;
        int offset;
    }

    DualSenseHapticsQueue() {
        for (int i = 0; i < CHUNK_POOL_SIZE; i++) {
            freeChunks.add(new Chunk());
        }
    }

    synchronized void offer(int nextSequence, byte[] pcm, long now) {
        if (pcm == null) return;
        offer(nextSequence, pcm, 0, pcm.length, now);
    }

    synchronized void offer(int nextSequence, byte[] pcm, int pcmOffset, int pcmLength, long now) {
        if (pcm == null || pcmOffset < 0 || pcmLength <= 0 || pcmLength > MAX_CHUNK_BYTES
                || (pcmLength & 3) != 0 || pcmOffset + pcmLength > pcm.length) {
            return;
        }
        // Signed subtraction also handles wrap from 0xffffffff to zero.
        if (haveSequence) {
            int delta = nextSequence - sequence;
            if (delta <= 0) return;
            if (delta > MAX_SEQ_GAP_KEEP) {
                clearSamples();
                if (playing) {
                    playing = false;
                    if (lastLeft != 0 || lastRight != 0) {
                        fadeOutStartLeft = lastLeft;
                        fadeOutStartRight = lastRight;
                        fadeOutRemaining = FADE_FRAMES;
                    }
                }
            }
        }
        sequence = nextSequence;
        haveSequence = true;
        boolean nonzero = false;
        for (int i = 0; i < pcmLength; i++) nonzero |= pcm[pcmOffset + i] != 0;
        if (nonzero) {
            lastNonzero = now;
            haveNonzero = true;
        }
        if (!active(now)) return; // Continuous host silence must not suppress ordinary rumble.
        enqueue(pcm, pcmOffset, pcmLength, now);
    }

    /** Queues a local test pulse without disturbing host sequence tracking. */
    synchronized void offerTest(byte[] pcm, long now) {
        if (pcm == null || pcm.length == 0 || pcm.length > MAX_CHUNK_BYTES || (pcm.length & 3) != 0) return;
        lastNonzero = now;
        haveNonzero = true;
        enqueue(pcm, 0, pcm.length, now);
    }

    private void enqueue(byte[] pcm, int pcmOffset, int pcmLength, long now) {
        int frames = pcmLength / 4;
        Chunk slot = freeChunks.pollFirst();
        if (slot == null) {
            slot = new Chunk();
        }
        System.arraycopy(pcm, pcmOffset, slot.pcm, 0, pcmLength);
        slot.length = pcmLength;
        slot.received = now;
        slot.offset = 0;
        chunks.addLast(slot);
        queuedFrames += frames;
        while (queuedFrames > MAX_FRAMES && !chunks.isEmpty()) {
            Chunk evicted = chunks.removeFirst();
            queuedFrames -= (evicted.length - evicted.offset) / 4;
            recycleChunk(evicted);
        }
    }

    private void recycleChunk(Chunk chunk) {
        if (freeChunks.size() < CHUNK_POOL_SIZE) {
            freeChunks.addLast(chunk);
        }
    }

    synchronized boolean active(long now) {
        return haveNonzero && now - lastNonzero < IDLE_NS;
    }

    synchronized int queuedFrames() {
        return queuedFrames;
    }

    synchronized boolean render(byte[] usb, long now) {
        return render(usb, now, 4, true);
    }

    synchronized boolean render(byte[] usb, long now, int channelOffset, boolean clear) {
        if (clear) Arrays.fill(usb, (byte)0);
        while (!chunks.isEmpty() && now - chunks.peekFirst().received >= STALE_NS) {
            Chunk stale = chunks.removeFirst();
            queuedFrames -= (stale.length - stale.offset) / 4;
            recycleChunk(stale);
        }
        if (!playing && !chunks.isEmpty()) {
            boolean ready = queuedFrames >= START_WATERMARK_FRAMES
                    || now - chunks.peekFirst().received >= START_FLUSH_NS;
            if (ready) {
                playing = true;
                fadeInStartLeft = lastLeft;
                fadeInStartRight = lastRight;
                fadeInRemaining = FADE_FRAMES;
                fadeOutRemaining = 0;
            }
        }
        int frame = 0;
        if (playing) {
            while (frame < USB_FRAMES) {
                Chunk chunk = chunks.peekFirst();
                if (chunk == null) {
                    playing = false;
                    if (lastLeft != 0 || lastRight != 0) {
                        fadeOutStartLeft = lastLeft;
                        fadeOutStartRight = lastRight;
                        fadeOutRemaining = FADE_FRAMES;
                    }
                    break;
                }
                int count = Math.min(USB_FRAMES - frame, (chunk.length - chunk.offset) / 4);
                for (int i = 0; i < count; i++) {
                    int off = chunk.offset;
                    int rawL = (chunk.pcm[off] & 0xFF) | (chunk.pcm[off + 1] << 8);
                    int rawR = (chunk.pcm[off + 2] & 0xFF) | (chunk.pcm[off + 3] << 8);
                    int outL;
                    int outR;
                    if (fadeInRemaining > 0) {
                        int step = FADE_FRAMES - fadeInRemaining + 1;
                        fadeInRemaining--;
                        outL = (fadeInStartLeft * (FADE_FRAMES - step) + rawL * step) / FADE_FRAMES;
                        outR = (fadeInStartRight * (FADE_FRAMES - step) + rawR * step) / FADE_FRAMES;
                    } else {
                        outL = rawL;
                        outR = rawR;
                    }
                    writeStereo(usb, frame * 8 + channelOffset, (short)outL, (short)outR);
                    lastLeft = (short)outL;
                    lastRight = (short)outR;
                    chunk.offset += 4;
                    frame++;
                }
                queuedFrames -= count;
                if (chunk.offset == chunk.length) {
                    chunks.removeFirst();
                    recycleChunk(chunk);
                }
            }
        }
        while (frame < USB_FRAMES && fadeOutRemaining > 0) {
            int weight = fadeOutRemaining - 1;
            fadeOutRemaining--;
            short outL = (short)((fadeOutStartLeft * weight) / FADE_FRAMES);
            short outR = (short)((fadeOutStartRight * weight) / FADE_FRAMES);
            writeStereo(usb, frame * 8 + channelOffset, outL, outR);
            lastLeft = outL;
            lastRight = outR;
            frame++;
        }
        return active(now);
    }

    private static void writeStereo(byte[] usb, int dst, short left, short right) {
        usb[dst] = (byte)(left & 0xFF);
        usb[dst + 1] = (byte)((left >>> 8) & 0xFF);
        usb[dst + 2] = (byte)(right & 0xFF);
        usb[dst + 3] = (byte)((right >>> 8) & 0xFF);
    }

    private void clearSamples() {
        while (!chunks.isEmpty()) {
            recycleChunk(chunks.removeFirst());
        }
        queuedFrames = 0;
    }

    synchronized void clear() {
        clearSamples();
        haveSequence = haveNonzero = playing = false;
        lastLeft = lastRight = 0;
        fadeInStartLeft = fadeInStartRight = 0;
        fadeInRemaining = 0;
        fadeOutStartLeft = fadeOutStartRight = 0;
        fadeOutRemaining = 0;
    }
}
