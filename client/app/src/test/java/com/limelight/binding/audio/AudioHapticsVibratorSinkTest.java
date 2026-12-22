/**
 * Regression tests for {@link AudioHapticsEngine.AndroidOutputSink}: worker exception recovery,
 * zero post-close vibration, and non-blocking cancelDevice().
 */
package com.limelight.binding.audio;

import android.app.Application;
import android.os.VibrationAttributes;
import android.os.VibrationEffect;
import android.os.Vibrator;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.Implementation;
import org.robolectric.annotation.Implements;
import org.robolectric.annotation.RealObject;
import org.robolectric.shadow.api.Shadow;
import org.robolectric.util.ReflectionHelpers;

import java.util.IdentityHashMap;
import java.util.Map;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 33, application = Application.class,
        shadows = AudioHapticsVibratorSinkTest.FakeSystemVibratorShadow.class)
public class AudioHapticsVibratorSinkTest {

    static final class SinkProbe {
        final AtomicInteger vibrates = new AtomicInteger();
        final AtomicInteger cancels = new AtomicInteger();
        final AtomicBoolean throwOnVibrate = new AtomicBoolean();
        final AtomicReference<Thread> lastCallerThread = new AtomicReference<>();
        final AtomicReference<CountDownLatch> onVibrateEnter = new AtomicReference<>();
        final AtomicReference<CountDownLatch> blockVibrate = new AtomicReference<>();
        final AtomicReference<CountDownLatch> onThrowDone = new AtomicReference<>();
        final AtomicReference<CountDownLatch> onNextVibrate = new AtomicReference<>();
    }

    @Implements(className = "android.os.SystemVibrator")
    public static class FakeSystemVibratorShadow {
        static final Map<Vibrator, SinkProbe> PROBES = new IdentityHashMap<>();
        @RealObject private Vibrator real;

        @Implementation
        protected boolean hasVibrator() {
            return PROBES.containsKey(real);
        }

        @Implementation
        protected boolean hasAmplitudeControl() {
            return true;
        }

        @Implementation
        protected void vibrate(int uid, String opPkg, VibrationEffect effect, String reason,
                               VibrationAttributes attributes) {
            SinkProbe p = PROBES.get(real);
            if (p == null) return;
            p.lastCallerThread.set(Thread.currentThread());
            // Consume single-shot test latches before signalling entry so the test thread
            // cannot clear blockVibrate before the worker thread reads it.
            CountDownLatch gate = p.blockVibrate.getAndSet(null);
            CountDownLatch enter = p.onVibrateEnter.getAndSet(null);
            if (enter != null) enter.countDown();
            if (gate != null) {
                try {
                    gate.await(5, TimeUnit.SECONDS);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            }
            if (p.throwOnVibrate.getAndSet(false)) {
                CountDownLatch thrown = p.onThrowDone.getAndSet(null);
                if (thrown != null) thrown.countDown();
                throw new RuntimeException("simulated vibrator binder failure");
            }
            p.vibrates.incrementAndGet();
            CountDownLatch next = p.onNextVibrate.getAndSet(null);
            if (next != null) next.countDown();
        }

        @Implementation
        protected void cancel() {
            SinkProbe p = PROBES.get(real);
            if (p != null) {
                p.lastCallerThread.set(Thread.currentThread());
                p.cancels.incrementAndGet();
            }
        }
    }

    private static Vibrator newFakeVibrator(SinkProbe probe) {
        try {
            Vibrator v = (Vibrator) Shadow.newInstanceOf(Class.forName("android.os.SystemVibrator"));
            FakeSystemVibratorShadow.PROBES.put(v, probe);
            return v;
        } catch (ClassNotFoundException e) {
            throw new AssertionError(e);
        }
    }

    @After
    public void tearDown() {
        FakeSystemVibratorShadow.PROBES.clear();
    }

    @Test
    public void idleCancelSkipsBinderAndWorkerRecoversFromVibratorException() throws Exception {
        SinkProbe probe = new SinkProbe();
        AudioHapticsEngine.AndroidOutputSink sink = new AudioHapticsEngine.AndroidOutputSink(newFakeVibrator(probe), null);
        try {
            // Cancelling before any vibration must not invoke synchronous vibrator.cancel().
            sink.cancelDevice();
            assertEquals(0, probe.cancels.get());

            // First vibrate throws RuntimeException; worker must stay alive/recover for subsequent vibrate.
            CountDownLatch threw = new CountDownLatch(1);
            probe.throwOnVibrate.set(true);
            probe.onThrowDone.set(threw);
            sink.vibrateDevice(180, true, 30);
            assertTrue(threw.await(2, TimeUnit.SECONDS));

            CountDownLatch recovered = new CountDownLatch(1);
            probe.onNextVibrate.set(recovered);
            sink.vibrateDevice(200, true, 30);
            assertTrue("Worker must recover and execute vibration after Vibrator exception",
                    recovered.await(2, TimeUnit.SECONDS));
            assertEquals(1, probe.vibrates.get());
            assertNotSame("Vibration must run on AudioHaptics-Vibrator, not caller thread",
                    Thread.currentThread(), probe.lastCallerThread.get());
        } finally {
            sink.close();
        }
    }

    @Test
    public void closeCancelsPendingVibrationWithoutExecutingQueuedVibrateAfterClose() throws Exception {
        SinkProbe probe = new SinkProbe();
        AudioHapticsEngine.AndroidOutputSink sink = new AudioHapticsEngine.AndroidOutputSink(newFakeVibrator(probe), null);
        CountDownLatch inFirstVibrate = new CountDownLatch(1);
        CountDownLatch releaseFirstVibrate = new CountDownLatch(1);
        probe.onVibrateEnter.set(inFirstVibrate);
        probe.blockVibrate.set(releaseFirstVibrate);

        try {
            sink.vibrateDevice(180, true, 30);
            assertTrue(inFirstVibrate.await(2, TimeUnit.SECONDS));
            Thread worker = probe.lastCallerThread.get();
            assertNotNull(worker);

            // Queue a second vibration while the worker is blocked in the first call, then close()
            // before unblocking. The worker already consumed both latches before signalling entry.
            sink.vibrateDevice(220, true, 30);

            Thread closer = new Thread(sink::close, "test-sink-close");
            closer.start();
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(2);
            while (!Boolean.TRUE.equals(ReflectionHelpers.getField(sink, "vibratorClosed"))) {
                assertTrue("close() should mark vibratorClosed promptly", System.nanoTime() < deadline);
                Thread.yield();
            }
            releaseFirstVibrate.countDown();
            closer.join(2000);
            assertFalse(closer.isAlive());

            worker.join(2000);
            assertFalse("Vibrator worker thread must exit after close()", worker.isAlive());

            assertEquals("Queued pendingWork must not vibrate once close() sets vibratorClosed",
                    1, probe.vibrates.get());
            assertTrue("close() must cancel the vibrator", probe.cancels.get() >= 1);
        } finally {
            releaseFirstVibrate.countDown();
            sink.close();
        }
    }
}
