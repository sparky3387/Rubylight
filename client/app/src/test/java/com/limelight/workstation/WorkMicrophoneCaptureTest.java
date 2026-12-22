/** Offline tests for isolated 48 kHz microphone capture and permission gating. */
package com.limelight.workstation;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import androidx.annotation.NonNull;

import org.junit.Test;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;

/** Verifies 5 ms block forwarding, permission refusal and immediate release on stop. */
public class WorkMicrophoneCaptureTest {
    private static final class FakeSource implements WorkMicrophoneCapture.Source {
        final List<short[]> blocks = new CopyOnWriteArrayList<>();
        int next;
        volatile boolean started;
        volatile boolean stopped;
        volatile boolean blockUntilStopped;

        @Override public boolean start() {
            started = true;
            stopped = false;
            return true;
        }

        @Override public int read(@NonNull short[] buffer, int offset, int length) {
            short[] block = next < blocks.size() ? blocks.get(next++) : null;
            if (block == null) {
                if (!blockUntilStopped) return 0;
                synchronized (this) {
                    while (!stopped) {
                        try {
                            wait(20);
                        } catch (InterruptedException interrupted) {
                            Thread.currentThread().interrupt();
                            return -1;
                        }
                    }
                }
                return 0;
            }
            System.arraycopy(block, 0, buffer, offset, Math.min(length, block.length));
            return Math.min(length, block.length);
        }

        @Override public void stop() {
            stopped = true;
            synchronized (this) {
                notifyAll();
            }
        }
    }

    @Test
    public void forwardsExactly240SampleBlocksAndReleasesImmediatelyOnStop() throws Exception {
        FakeSource source = new FakeSource();
        source.blockUntilStopped = true;
        source.blocks.add(new short[WorkMicrophoneCapture.BLOCK_SAMPLES]);
        source.blocks.add(new short[WorkMicrophoneCapture.BLOCK_SAMPLES]);
        for (int i = 0; i < WorkMicrophoneCapture.BLOCK_SAMPLES; i++) {
            source.blocks.get(0)[i] = (short) (i + 1);
            source.blocks.get(1)[i] = (short) (i + 100);
        }
        java.util.List<short[]> captured = new java.util.concurrent.CopyOnWriteArrayList<>();
        java.util.List<short[]> rawRefs = new java.util.concurrent.CopyOnWriteArrayList<>();
        WorkMicrophoneCapture capture = new WorkMicrophoneCapture(source, true, block -> {
            captured.add(block.clone());
            rawRefs.add(block);
        });
        assertTrue(capture.canStart());
        assertTrue(capture.start());
        long deadline = System.currentTimeMillis() + 2000;
        while (captured.size() < 2 && System.currentTimeMillis() < deadline) {
            Thread.sleep(5);
        }
        assertTrue(capture.isActive());
        assertEquals(2, captured.size());
        assertEquals(WorkMicrophoneCapture.BLOCK_SAMPLES, captured.get(0).length);
        assertEquals(1, captured.get(0)[0]);
        assertEquals(100, captured.get(1)[0]);
        capture.stop();
        assertFalse(capture.isActive());
        assertTrue(source.stopped);
        for (short[] ref : rawRefs) {
            for (short sample : ref) {
                assertEquals("Delivered PCM scratch array must be zeroed after callback", 0, sample);
            }
        }
    }

    @Test
    public void stopInvalidatesGenerationBeforeStoppingSourceAndFailedReadResetsActive() throws Exception {
        final long[] genDuringStop = {0};
        final WorkMicrophoneCapture[] holder = {null};
        WorkMicrophoneCapture.Source failingSource = new WorkMicrophoneCapture.Source() {
            int reads;
            volatile boolean stopped;
            @Override public boolean start() { return true; }
            @Override public int read(@NonNull short[] buffer, int offset, int length) {
                reads++;
                return -1;
            }
            @Override public void stop() {
                stopped = true;
                if (holder[0] != null) genDuringStop[0] = holder[0].captureGeneration();
            }
        };
        WorkMicrophoneCapture capture = new WorkMicrophoneCapture(failingSource, true, block -> { });
        holder[0] = capture;
        assertTrue(capture.start());
        long genAfterStart = capture.captureGeneration();
        long deadline = System.currentTimeMillis() + 2000;
        while (capture.isActive() && System.currentTimeMillis() < deadline) {
            Thread.sleep(5);
        }
        assertFalse("Negative read must reset active state cleanly", capture.isActive());

        // Starting again and calling stop() must invalidate captureGeneration BEFORE source.stop().
        FakeSource blocking = new FakeSource();
        blocking.blockUntilStopped = true;
        final long[] genBeforeStopHook = {0};
        final WorkMicrophoneCapture[] cap2Holder = {null};
        WorkMicrophoneCapture cap2 = new WorkMicrophoneCapture(new WorkMicrophoneCapture.Source() {
            @Override public boolean start() { return blocking.start(); }
            @Override public int read(@NonNull short[] buffer, int offset, int length) {
                return blocking.read(buffer, offset, length);
            }
            @Override public void stop() {
                genBeforeStopHook[0] = cap2Holder[0].captureGeneration();
                blocking.stop();
            }
        }, true, block -> { });
        cap2Holder[0] = cap2;
        assertTrue(cap2.start());
        long liveGen = cap2.captureGeneration();
        cap2.stop();
        assertTrue("Generation must advance before source.stop()", genBeforeStopHook[0] != liveGen);
        assertFalse(cap2.isActive());
        assertTrue(genAfterStart > 0);
    }

    @Test
    public void refusesCaptureWithoutPermission() {
        FakeSource source = new FakeSource();
        WorkMicrophoneCapture capture = new WorkMicrophoneCapture(source, false, block -> { });
        assertFalse(capture.canStart());
        assertFalse(capture.start());
        assertFalse(capture.isActive());
        assertFalse(source.started);
    }

    @Test
    public void androidSourceReleasesAudioRecordWhenStartRecordingThrows() {
        final int[] stopCalls = {0};
        final int[] releaseCalls = {0};
        WorkMicrophoneCapture.RecordHandle throwingHandle = new WorkMicrophoneCapture.RecordHandle() {
            @Override public int getState() { return android.media.AudioRecord.STATE_INITIALIZED; }
            @Override public int getRecordingState() { return android.media.AudioRecord.RECORDSTATE_STOPPED; }
            @Override public void startRecording() {
                throw new IllegalStateException("audio hardware busy");
            }
            @Override public int read(@NonNull short[] buffer, int offset, int length) { return -1; }
            @Override public void stop() { stopCalls[0]++; }
            @Override public void release() { releaseCalls[0]++; }
        };
        WorkMicrophoneCapture.AndroidSource source = new WorkMicrophoneCapture.AndroidSource(
                () -> throwingHandle);
        assertFalse(source.start());
        assertEquals("Leaked AudioRecord must be released when startRecording() throws",
                1, releaseCalls[0]);
    }

    @Test
    public void androidSourceStopsOnCallerThreadAndReleasesStrictlyInWorkerFinallyAcrossRestart()
            throws Exception {
        final List<String> events = new CopyOnWriteArrayList<>();
        final java.util.concurrent.atomic.AtomicBoolean inRead =
                new java.util.concurrent.atomic.AtomicBoolean(false);
        final java.util.concurrent.atomic.AtomicBoolean releasedDuringRead =
                new java.util.concurrent.atomic.AtomicBoolean(false);
        final java.util.concurrent.CountDownLatch enteredRead1 =
                new java.util.concurrent.CountDownLatch(1);
        final java.util.concurrent.atomic.AtomicInteger instanceSeq =
                new java.util.concurrent.atomic.AtomicInteger(0);

        WorkMicrophoneCapture.AndroidSource source = new WorkMicrophoneCapture.AndroidSource(() -> {
            final int id = instanceSeq.incrementAndGet();
            return new WorkMicrophoneCapture.RecordHandle() {
                private volatile boolean recording;
                private final Object lock = new Object();

                @Override public int getState() {
                    return android.media.AudioRecord.STATE_INITIALIZED;
                }

                @Override public void startRecording() {
                    recording = true;
                    events.add("start:" + id);
                }

                @Override public int getRecordingState() {
                    return recording ? android.media.AudioRecord.RECORDSTATE_RECORDING
                            : android.media.AudioRecord.RECORDSTATE_STOPPED;
                }

                @Override public int read(@NonNull short[] buffer, int offset, int length) {
                    inRead.set(true);
                    try {
                        if (id == 1) enteredRead1.countDown();
                        synchronized (lock) {
                            while (recording) {
                                try {
                                    lock.wait(20);
                                } catch (InterruptedException interrupted) {
                                    Thread.currentThread().interrupt();
                                    return -1;
                                }
                            }
                        }
                        return -1;
                    } finally {
                        inRead.set(false);
                    }
                }

                @Override public void stop() {
                    events.add("stop:" + id + ":" + Thread.currentThread().getName());
                    recording = false;
                    synchronized (lock) {
                        lock.notifyAll();
                    }
                }

                @Override public void release() {
                    if (inRead.get()) releasedDuringRead.set(true);
                    events.add("release:" + id + ":" + Thread.currentThread().getName());
                }
            };
        });

        WorkMicrophoneCapture capture = new WorkMicrophoneCapture(source, true, block -> { });
        assertTrue(capture.start());
        assertTrue("Worker must enter read()", enteredRead1.await(2, java.util.concurrent.TimeUnit.SECONDS));

        capture.stop();
        assertFalse("AudioRecord.release() must NEVER run concurrently with read()",
                releasedDuringRead.get());
        assertTrue("AudioRecord.release() must run on the capture worker thread",
                events.contains("release:1:nightjar-work-microphone"));

        // Restarting must happen strictly after instance 1 was released.
        assertTrue(capture.start());
        capture.stop();
        int release1Idx = events.indexOf("release:1:nightjar-work-microphone");
        int start2Idx = events.indexOf("start:2");
        assertTrue("Instance 1 must release before instance 2 starts: " + events,
                release1Idx >= 0 && start2Idx > release1Idx);
        assertTrue("Instance 2 must also release on worker thread: " + events,
                events.contains("release:2:nightjar-work-microphone"));
    }
}
