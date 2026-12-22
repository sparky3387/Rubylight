/** Low-latency AudioTrack playback of drained Workstation playback blocks. */
package com.limelight.workstation;

import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.os.Build;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;

import java.util.ArrayDeque;
import java.util.Arrays;
import java.util.Iterator;
import java.util.function.LongSupplier;

/**
 * Plays authenticated 5 ms stereo 48 kHz Workstation playback blocks through a low-latency
 * {@link AudioTrack}. Playback is only active while the session's playback grant is live:
 * revoking the grant, detaching, handing off, losing the session or pausing immediately calls
 * {@code pause()}, {@code flush()} and {@code release()} on the underlying track and drops all
 * local references to queued samples.
 *
 * <p>Writes are strictly non-blocking so a busy output device never stalls the Work transport.
 * Samples a sink cannot accept immediately stay in a bounded FIFO in block order; entries expire
 * at the same 50 ms block deadline as the native Work audio queue, and overflow drops the oldest
 * queued samples so playback latency stays bounded. Every local copy is wiped when consumed,
 * dropped or revoked.
 *
 * <p>{@link AudioSink} and {@link SinkFactory} provide a deterministic seam for JVM tests.
 */
public final class WorkAudioPlayer {
    public static final int SAMPLE_RATE_HZ = 48_000;
    public static final int CHANNEL_COUNT = 2;
    public static final int MAX_BLOCK_SAMPLES = 480;
    private static final int MIN_BUFFER_BLOCKS = 4;
    /** Bounded pending audio: eight 5 ms blocks (40 ms) before the 50 ms expiry. */
    static final int MAX_PENDING_BLOCKS = 8;
    static final int MAX_PENDING_SAMPLES = MAX_BLOCK_SAMPLES * MAX_PENDING_BLOCKS;
    /** Pending samples are never played after 50 ms, matching the native block expiry. */
    static final long PENDING_DEADLINE_NANOS = 50_000_000L;

    /** Testable audio output seam. All calls are made under the player's lock. */
    public interface AudioSink {
        /** Creates/prepares and starts the output stream. */
        void start();

        /** Writes interleaved 16-bit stereo PCM samples. Throws on a hard write failure. */
        void write(@NonNull short[] samples, int offset, int count);

        /**
         * Writes as many samples as the sink can accept without blocking and returns the
         * accepted count, from 0 (full) through {@code count}. Throws on a hard write failure.
         * The default treats {@link #write} as accepting the whole block for test/preview sinks.
         */
        default int writeNonBlocking(@NonNull short[] samples, int offset, int count) {
            write(samples, offset, count);
            return count;
        }

        /** Immediately pauses and flushes buffered audio without releasing the stream. */
        void pauseAndFlush();

        /** Releases the output stream. Must be idempotent. */
        void release();
    }

    /** Creates one {@link AudioSink}. */
    public interface SinkFactory {
        @NonNull
        AudioSink create();
    }

    private static final class PendingBlock {
        final short[] samples;
        final long deadlineNanos;
        int offset;
        int remaining;

        PendingBlock(short[] samples, long deadlineNanos) {
            this.samples = samples;
            this.deadlineNanos = deadlineNanos;
            this.remaining = samples.length;
        }

        void wipe() {
            Arrays.fill(samples, (short) 0);
            offset = 0;
            remaining = 0;
        }
    }

    private final SinkFactory factory;
    private final LongSupplier nanoClock;
    private final ArrayDeque<PendingBlock> pending = new ArrayDeque<>();
    @Nullable private AudioSink sink;
    private int pendingSamples;
    private boolean enabled;

    /** Uses the platform low-latency {@link AudioTrack} sink. */
    public WorkAudioPlayer() {
        this(new AudioTrackFactory());
    }

    /** Test/preview constructor with an injectable sink factory. */
    public WorkAudioPlayer(@NonNull SinkFactory factory) {
        this(factory, System::nanoTime);
    }

    /** Test/preview constructor with an injectable sink factory and monotonic clock. */
    WorkAudioPlayer(@NonNull SinkFactory factory, @NonNull LongSupplier nanoClock) {
        if (factory == null) throw new IllegalArgumentException("factory");
        if (nanoClock == null) throw new IllegalArgumentException("nanoClock");
        this.factory = factory;
        this.nanoClock = nanoClock;
    }

    /** Enables playback or immediately pauses, flushes and releases the track when revoked. */
    public synchronized void setPlaybackEnabled(boolean enabled) {
        if (this.enabled == enabled) return;
        this.enabled = enabled;
        if (!enabled) stopLocked();
    }

    /** Immediately stops, flushes and releases playback and clears the local grant. */
    public synchronized void clear() {
        enabled = false;
        stopLocked();
    }

    /** Alias for {@link #clear()} used on detach, handoff, revocation or isolation loss. */
    public synchronized void release() {
        clear();
    }

    /** Plays one drained PCM block when playback is granted; ignores it otherwise. */
    public synchronized void playBlock(@Nullable short[] samples, int offset, int count) {
        playBlock(samples, offset, count, nanoClock.getAsLong() + PENDING_DEADLINE_NANOS);
    }

    /**
     * Plays one drained PCM block with its absolute monotonic playout deadline in the same clock
     * as this player's sink. Samples already past {@code deadlineNanos} are dropped and wiped
     * before a sink is started or written, including when opening the sink is slow, and the
     * original deadline survives every partial-write retry in the bounded pending queue.
     */
    public synchronized void playBlock(@Nullable short[] samples, int offset, int count,
                                       long deadlineNanos) {
        if (samples == null || count <= 0 || offset < 0 || offset > samples.length - count) return;
        long now = nanoClock.getAsLong();
        expirePendingLocked(now);
        if (now - deadlineNanos >= 0) {
            wipeSamples(samples, offset, count);
            return;
        }
        if (!enabled) {
            wipeSamples(samples, offset, count);
            return;
        }
        if (sink == null) {
            if (!startSinkLocked()) {
                wipeSamples(samples, offset, count);
                return;
            }
            // A slow sink open still spends the original first-byte budget.
            now = nanoClock.getAsLong();
            expirePendingLocked(now);
            if (now - deadlineNanos >= 0) {
                wipeSamples(samples, offset, count);
                if (pending.isEmpty()) stopLocked();
                return;
            }
        }
        try {
            if (!pending.isEmpty()) {
                drainPendingLocked();
                if (!pending.isEmpty()) {
                    // Keep FIFO order behind audio the sink has not accepted yet.
                    appendPendingLocked(samples, offset, count, deadlineNanos);
                    return;
                }
            }
            int position = offset;
            int remaining = count;
            while (remaining > 0) {
                now = nanoClock.getAsLong();
                expirePendingLocked(now);
                if (now - deadlineNanos >= 0) {
                    wipeSamples(samples, position, remaining);
                    return;
                }
                int accepted = writeToSinkLocked(samples, position, remaining);
                if (accepted == 0) break;
                position += accepted;
                remaining -= accepted;
            }
            if (remaining > 0) {
                appendPendingLocked(samples, position, remaining, deadlineNanos);
            }
        } catch (RuntimeException failure) {
            stopLocked();
        }
    }

    /** Plays one drained block spanning the whole array. */
    public synchronized void playBlock(@Nullable short[] samples) {
        if (samples == null) return;
        playBlock(samples, 0, samples.length);
    }

    /**
     * Non-blockingly retries queued samples when no newer block arrived this poll tick, so a
     * partially written final block cannot starve waiting for another native block.
     */
    public synchronized void retryPending() {
        if (!enabled || pending.isEmpty()) return;
        expirePendingLocked(nanoClock.getAsLong());
        if (pending.isEmpty()) return;
        if (sink == null) {
            clearPendingLocked();
            return;
        }
        try {
            drainPendingLocked();
        } catch (RuntimeException failure) {
            stopLocked();
        }
    }

    public synchronized boolean isEnabled() {
        return enabled;
    }

    public synchronized boolean isPlaying() {
        return sink != null;
    }

    private boolean startSinkLocked() {
        AudioSink created = null;
        try {
            created = factory.create();
            created.start();
            sink = created;
            return true;
        } catch (RuntimeException failure) {
            clearPendingLocked();
            if (created != null) {
                try {
                    created.pauseAndFlush();
                } catch (RuntimeException ignored) {
                }
                try {
                    created.release();
                } catch (RuntimeException ignored) {
                }
            }
            return false;
        }
    }

    private int writeToSinkLocked(short[] samples, int offset, int count) {
        AudioSink active = sink;
        if (active == null) throw new IllegalStateException("audio sink is not started");
        int accepted = active.writeNonBlocking(samples, offset, count);
        if (accepted < 0 || accepted > count) {
            throw new IllegalStateException("audio sink write returned " + accepted
                    + " for " + count);
        }
        return accepted;
    }

    private static void wipeSamples(short[] samples, int offset, int count) {
        if (count > 0) Arrays.fill(samples, offset, offset + count, (short) 0);
    }

    private void drainPendingLocked() {
        while (!pending.isEmpty()) {
            expirePendingLocked(nanoClock.getAsLong());
            PendingBlock head = pending.peekFirst();
            if (head == null) return;
            int accepted = writeToSinkLocked(head.samples, head.offset, head.remaining);
            if (accepted == 0) return;
            head.offset += accepted;
            head.remaining -= accepted;
            pendingSamples -= accepted;
            if (head.remaining == 0) {
                pending.removeFirst();
                head.wipe();
            }
        }
    }

    private void appendPendingLocked(short[] samples, int offset, int count,
                                     long deadlineNanos) {
        if (count <= 0) return;
        long now = nanoClock.getAsLong();
        expirePendingLocked(now);
        if (now - deadlineNanos >= 0) {
            wipeSamples(samples, offset, count);
            return;
        }
        if (count > MAX_PENDING_SAMPLES) {
            // Unexpected oversized block: retain only its freshest tail.
            int dropped = count - MAX_PENDING_SAMPLES;
            wipeSamples(samples, offset, dropped);
            offset += dropped;
            count = MAX_PENDING_SAMPLES;
        }
        while (!pending.isEmpty()
                && (pending.size() >= MAX_PENDING_BLOCKS
                    || pendingSamples + count > MAX_PENDING_SAMPLES)) {
            PendingBlock dropped = pending.removeFirst();
            pendingSamples -= dropped.remaining;
            dropped.wipe();
        }
        short[] copy = Arrays.copyOfRange(samples, offset, offset + count);
        pending.addLast(new PendingBlock(copy, deadlineNanos));
        pendingSamples += count;
    }

    private void expirePendingLocked(long now) {
        if (pending.isEmpty()) return;
        Iterator<PendingBlock> iterator = pending.iterator();
        while (iterator.hasNext()) {
            PendingBlock block = iterator.next();
            if (now - block.deadlineNanos < 0) continue;
            pendingSamples -= block.remaining;
            block.wipe();
            iterator.remove();
        }
    }

    private void clearPendingLocked() {
        while (!pending.isEmpty()) pending.removeFirst().wipe();
        pendingSamples = 0;
    }

    private void stopLocked() {
        clearPendingLocked();
        AudioSink old = sink;
        sink = null;
        if (old == null) return;
        try {
            old.pauseAndFlush();
        } catch (RuntimeException ignored) {
        }
        try {
            old.release();
        } catch (RuntimeException ignored) {
        }
    }

    /** Platform low-latency AudioTrack sink. */
    static final class AudioTrackFactory implements SinkFactory {
        @NonNull
        @Override
        public AudioSink create() {
            return new AudioTrackSink();
        }
    }

    private static final class AudioTrackSink implements AudioSink {
        @Nullable private AudioTrack track;

        @Override
        public void start() {
            if (track != null && track.getState() == AudioTrack.STATE_INITIALIZED) {
                if (track.getPlayState() != AudioTrack.PLAYSTATE_PLAYING) track.play();
                return;
            }
            release();
            int frameBytes = MAX_BLOCK_SAMPLES * 2;
            int minBuffer = AudioTrack.getMinBufferSize(SAMPLE_RATE_HZ,
                    AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT);
            if (minBuffer <= 0) minBuffer = frameBytes * MIN_BUFFER_BLOCKS;
            int bufferBytes = Math.max(minBuffer, frameBytes * MIN_BUFFER_BLOCKS);
            AudioFormat format = new AudioFormat.Builder()
                    .setSampleRate(SAMPLE_RATE_HZ)
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                    .build();
            AudioAttributes attributes = new AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                    .build();
            AudioTrack.Builder builder = new AudioTrack.Builder()
                    .setAudioAttributes(attributes)
                    .setAudioFormat(format)
                    .setBufferSizeInBytes(bufferBytes)
                    .setTransferMode(AudioTrack.MODE_STREAM);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                builder.setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY);
            }
            AudioTrack created = builder.build();
            if (created.getState() != AudioTrack.STATE_INITIALIZED) {
                try {
                    created.release();
                } catch (RuntimeException ignored) {
                }
                throw new IllegalStateException("AudioTrack could not be initialized");
            }
            created.play();
            track = created;
        }

        @Override
        public void write(@NonNull short[] samples, int offset, int count) {
            int written = writeNonBlocking(samples, offset, count);
            if (written != count) {
                throw new IllegalStateException("AudioTrack short write: " + written
                        + "/" + count);
            }
        }

        @Override
        public int writeNonBlocking(@NonNull short[] samples, int offset, int count) {
            AudioTrack active = track;
            if (active == null) throw new IllegalStateException("AudioTrack is not started");
            int written = active.write(samples, offset, count, AudioTrack.WRITE_NON_BLOCKING);
            if (written < 0) {
                throw new IllegalStateException("AudioTrack write failed: " + written);
            }
            if (written > count) {
                throw new IllegalStateException("AudioTrack write overreported: " + written
                        + "/" + count);
            }
            return written;
        }

        @Override
        public void pauseAndFlush() {
            AudioTrack active = track;
            if (active == null) return;
            try {
                if (active.getPlayState() != AudioTrack.PLAYSTATE_STOPPED) active.pause();
                active.flush();
            } catch (RuntimeException ignored) {
            }
        }

        @Override
        public void release() {
            AudioTrack active = track;
            track = null;
            if (active == null) return;
            try {
                active.release();
            } catch (RuntimeException ignored) {
            }
        }
    }
}
