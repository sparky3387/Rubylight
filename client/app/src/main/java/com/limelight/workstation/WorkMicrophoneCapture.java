/** Isolated 48 kHz microphone capture for a live Nightjar Work session. */
package com.limelight.workstation;

import android.Manifest;
import android.annotation.SuppressLint;
import android.content.Context;
import android.content.pm.PackageManager;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;
import androidx.core.content.ContextCompat;

import java.util.Arrays;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Captures mono 48 kHz PCM in 5 ms (240-sample) blocks for the private Work microphone route.
 * Capture only runs while the controller has verified the host's {@code microphone} capability,
 * the live Microphone peripheral grant and the Android {@code RECORD_AUDIO} permission. Stopping
 * releases the platform {@link AudioRecord} immediately.
 */
public final class WorkMicrophoneCapture {
    /** 48 kHz, mono, 16-bit PCM blocks are 240 samples (5 ms). */
    public static final int SAMPLE_RATE = 48_000;
    public static final int BLOCK_SAMPLES = 240;

    /** Receives one freshly copied PCM block on the capture thread. */
    public interface Listener {
        void onPcmBlock(@NonNull short[] pcm);
    }

    /** Testable capture seam. */
    interface Source {
        boolean start();

        int read(@NonNull short[] buffer, int offset, int length);

        /** Unblocks any active {@link #read} on the worker thread without releasing native memory. */
        void stop();

        /** Releases the underlying audio capture handle strictly after the worker exits {@link #read}. */
        default void release() {
            stop();
        }
    }

    @Nullable private final Context context;
    @Nullable private final Source source;
    private final Listener listener;
    private final boolean permissionOverride;
    private final AtomicLong captureGeneration = new AtomicLong(0L);
    private final Object workerExitLock = new Object();
    @Nullable private Thread thread;
    @Nullable private Thread activeWorker;
    private volatile boolean active;

    /** Uses the platform {@link AudioRecord} when {@code context} is available. */
    public WorkMicrophoneCapture(@Nullable Context context, @NonNull Listener listener) {
        this.context = context;
        this.source = context == null ? null : new AndroidSource();
        this.listener = listener;
        this.permissionOverride = false;
    }

    /** Test/preview constructor with an injectable source and permission decision. */
    WorkMicrophoneCapture(@NonNull Source source, boolean permissionGranted,
                          @NonNull Listener listener) {
        this.context = null;
        this.source = source;
        this.listener = listener;
        this.permissionOverride = permissionGranted;
    }

    /** True when Android grants RECORD_AUDIO to this app. */
    public static boolean hasPermission(@Nullable Context context) {
        if (context == null) return false;
        try {
            return ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO)
                    == PackageManager.PERMISSION_GRANTED;
        } catch (RuntimeException unavailable) {
            return false;
        }
    }

    /** True when this capture has the Android RECORD_AUDIO permission (or test override). */
    public boolean canStart() {
        return context != null ? hasPermission(context) : permissionOverride;
    }

    /** Current monotonic capture generation; changes on every start and stop. */
    public long captureGeneration() {
        return captureGeneration.get();
    }

    private boolean awaitPreviousWorkerExit() {
        Thread previous;
        synchronized (workerExitLock) {
            previous = activeWorker;
        }
        if (previous == null || previous == Thread.currentThread()) return true;
        long deadline = System.nanoTime() + 1_000_000_000L;
        while (true) {
            synchronized (workerExitLock) {
                if (activeWorker == null && !previous.isAlive()) {
                    return true;
                }
            }
            long remainingMs = (deadline - System.nanoTime()) / 1_000_000L;
            if (remainingMs <= 0L) {
                return false;
            }
            try {
                previous.join(Math.min(remainingMs, 100L));
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
                return false;
            }
            if (previous.isAlive()) {
                previous.interrupt();
            }
        }
    }

    /** Starts forwarding blocks if capture can be opened; returns false when refused. */
    public synchronized boolean start() {
        if (active) return true;
        Source capture = source;
        if (capture == null) return false;
        if (context != null && !hasPermission(context)) return false;
        if (context == null && !permissionOverride) return false;
        if (!awaitPreviousWorkerExit()) return false;
        final long myGen = captureGeneration.incrementAndGet();
        if (!capture.start()) {
            captureGeneration.incrementAndGet();
            active = false;
            return false;
        }
        active = true;
        Thread worker = new Thread(() -> {
            short[] block = new short[BLOCK_SAMPLES];
            short[] copy = new short[BLOCK_SAMPLES];
            try {
                while (captureGeneration.get() == myGen
                        && !Thread.currentThread().isInterrupted()) {
                    int read = capture.read(block, 0, BLOCK_SAMPLES);
                    if (read < 0) break;
                    if (read == BLOCK_SAMPLES && captureGeneration.get() == myGen) {
                        System.arraycopy(block, 0, copy, 0, BLOCK_SAMPLES);
                        Arrays.fill(block, (short) 0);
                        if (captureGeneration.get() != myGen) break;
                        try {
                            listener.onPcmBlock(copy);
                        } catch (RuntimeException ignored) {
                            // A failed native send never crashes the capture thread.
                        } finally {
                            Arrays.fill(copy, (short) 0);
                        }
                    } else {
                        Arrays.fill(block, (short) 0);
                    }
                }
            } finally {
                Arrays.fill(block, (short) 0);
                Arrays.fill(copy, (short) 0);
                if (captureGeneration.compareAndSet(myGen, myGen + 1)) {
                    active = false;
                }
                // Release native AudioRecord strictly on the capture worker after read() has returned.
                try {
                    capture.release();
                } catch (RuntimeException ignored) {
                }
                synchronized (workerExitLock) {
                    if (activeWorker == Thread.currentThread()) {
                        activeWorker = null;
                    }
                    workerExitLock.notifyAll();
                }
            }
        }, "nightjar-work-microphone");
        worker.setDaemon(true);
        synchronized (workerExitLock) {
            activeWorker = worker;
        }
        thread = worker;
        try {
            worker.start();
        } catch (RuntimeException | Error failedStart) {
            active = false;
            synchronized (workerExitLock) {
                if (activeWorker == worker) activeWorker = null;
                workerExitLock.notifyAll();
            }
            thread = null;
            captureGeneration.incrementAndGet();
            try {
                capture.release();
            } catch (RuntimeException ignored) {
            }
            return false;
        }
        return true;
    }

    /**
     * Stops capture by invalidating generation first, then calling {@link Source#stop()} to
     * unblock {@link Source#read} without releasing native memory until the worker exits.
     */
    public synchronized void stop() {
        // Invalidate capture generation BEFORE stopping AudioRecord to prevent any synchronous
        // listener re-entry or stale post-stop PCM forwarding.
        captureGeneration.incrementAndGet();
        active = false;
        Source capture = source;
        if (capture != null) {
            try {
                capture.stop();
            } catch (RuntimeException ignored) {
            }
        }
        Thread worker = thread;
        if (worker != null && worker != Thread.currentThread()) {
            try {
                worker.join(250);
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
            }
            if (worker.isAlive()) {
                worker.interrupt();
                try {
                    worker.join(250);
                } catch (InterruptedException interrupted) {
                    Thread.currentThread().interrupt();
                }
            }
            if (!worker.isAlive()) {
                thread = null;
            }
        } else {
            thread = null;
        }
    }

    /** Current monotonic capture generation (for route-ownership validation). */
    public long currentGeneration() {
        return captureGeneration.get();
    }

    public boolean isActive() {
        return active;
    }

    /** Testable thin seam around one platform {@link AudioRecord} instance. */
    interface RecordHandle {
        int getState();

        void startRecording();

        int getRecordingState();

        int read(@NonNull short[] buffer, int offset, int length);

        void stop();

        void release();
    }

    /** Creates one platform {@link RecordHandle} for {@link AndroidSource}. */
    interface RecordFactory {
        @Nullable RecordHandle create();
    }

    @SuppressLint("MissingPermission")
    static final class AndroidSource implements Source {
        private final RecordFactory factory;
        private final Object handleLock = new Object();
        @Nullable private RecordHandle record;

        AndroidSource() {
            this(AndroidSource::createPlatformRecord);
        }

        AndroidSource(@NonNull RecordFactory factory) {
            this.factory = factory;
        }

        @Nullable
        private static RecordHandle createPlatformRecord() {
            int minBuffer = AudioRecord.getMinBufferSize(SAMPLE_RATE,
                    AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
            if (minBuffer <= 0) return null;
            int bufferBytes = Math.max(minBuffer, BLOCK_SAMPLES * 2 * 4);
            AudioRecord created = new AudioRecord(MediaRecorder.AudioSource.MIC, SAMPLE_RATE,
                    AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, bufferBytes);
            return new RecordHandle() {
                @Override public int getState() { return created.getState(); }
                @Override public void startRecording() { created.startRecording(); }
                @Override public int getRecordingState() { return created.getRecordingState(); }
                @Override public int read(@NonNull short[] buffer, int offset, int length) {
                    return created.read(buffer, offset, length);
                }
                @Override public void stop() { created.stop(); }
                @Override public void release() { created.release(); }
            };
        }

        @Override
        public boolean start() {
            release();
            RecordHandle next = null;
            try {
                next = factory.create();
                if (next == null) return false;
                if (next.getState() != AudioRecord.STATE_INITIALIZED) {
                    stopAndReleaseQuietly(next);
                    next = null;
                    return false;
                }
                next.startRecording();
                if (next.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) {
                    stopAndReleaseQuietly(next);
                    next = null;
                    return false;
                }
                synchronized (handleLock) {
                    record = next;
                }
                next = null;
                return true;
            } catch (SecurityException | IllegalArgumentException | IllegalStateException
                     | UnsupportedOperationException unavailable) {
                stopAndReleaseQuietly(next);
                release();
                return false;
            }
        }

        private static void stopQuietly(@Nullable RecordHandle handle) {
            if (handle == null) return;
            try {
                if (handle.getRecordingState() == AudioRecord.RECORDSTATE_RECORDING) {
                    handle.stop();
                }
            } catch (RuntimeException ignored) {
            }
        }

        private static void stopAndReleaseQuietly(@Nullable RecordHandle handle) {
            if (handle == null) return;
            stopQuietly(handle);
            try {
                handle.release();
            } catch (RuntimeException ignored) {
            }
        }

        @Override
        public int read(@NonNull short[] buffer, int offset, int length) {
            RecordHandle current;
            synchronized (handleLock) {
                current = record;
            }
            if (current == null) return -1;
            try {
                return current.read(buffer, offset, length);
            } catch (RuntimeException failed) {
                return -1;
            }
        }

        @Override
        public void stop() {
            RecordHandle current;
            synchronized (handleLock) {
                current = record;
            }
            // Only stop recording on the caller thread to unblock read(); release() runs
            // strictly in the capture worker's finally block once read() has returned.
            stopQuietly(current);
        }

        @Override
        public void release() {
            RecordHandle current;
            synchronized (handleLock) {
                current = record;
                record = null;
            }
            stopAndReleaseQuietly(current);
        }
    }
}
