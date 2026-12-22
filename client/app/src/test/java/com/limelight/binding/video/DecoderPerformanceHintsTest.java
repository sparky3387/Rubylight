package com.limelight.binding.video;

import android.os.PerformanceHintManager;
import android.os.Process;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.Implements;
import org.robolectric.annotation.Implementation;
import org.robolectric.shadow.api.Shadow;
import org.robolectric.util.ReflectionHelpers;

import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

/** What the decoder threads tell ADPF is work: CPU time, never the time they wait. */
@RunWith(RobolectricTestRunner.class)
public class DecoderPerformanceHintsTest {
    private static String renderer() throws Exception {
        return Files.readString(Paths.get(
                "src/main/java/com/limelight/binding/video/MediaCodecDecoderRenderer.java")).replace("\r\n", "\n");
    }

    private static String hintsSource() throws Exception {
        return Files.readString(Paths.get(
                "src/main/java/com/limelight/binding/video/DecoderPerformanceHints.java")).replace("\r\n", "\n");
    }

    private static String asyncModeSource() throws Exception {
        return Files.readString(Paths.get(
                "src/main/java/com/limelight/binding/video/MediaCodecAsyncMode.java")).replace("\r\n", "\n");
    }

    private static String rendererLoop(String source) {
        int thread = source.indexOf("private void startRendererThread()");
        assertTrue(thread > 0);
        return source.substring(thread, source.indexOf("rendererThread.start();", thread));
    }

    private static PerformanceHintManager.Session newFakeSession() {
        return Shadow.newInstanceOf(PerformanceHintManager.Session.class);
    }

    // The renderer loop needs a running codec and a display, so this pins its wiring: the debt wait
    // (up to DecoderQueuePolicy.Debt.WAIT_US) and blocking releases sit inside the reported window,
    // so the window must be measured in thread CPU time, not wall time.
    @Test
    public void theRendererThreadReportsItsCpuTimeNotTheWaitsInItsHandOff() throws Exception {
        String loop = rendererLoop(renderer());
        int report = loop.indexOf("performanceHints.reportWorkDuration(");
        assertTrue(report > 0);
        assertEquals("performanceHints.reportWorkDuration(workNs, refreshRate)",
                loop.substring(report, loop.indexOf(';', report)));
        assertTrue("reports thread CPU time unless the switch restores wall time", loop.contains(
                "long workNs = cpuTime ? Debug.threadCpuTimeNanos() - workCpuStartNs :\n" +
                "                                        System.nanoTime() - workStartNs;"));
        assertTrue("CPU time by default", loop.contains(
                "MediaCodecHelper.debugSwitch(DecoderPerformanceHints.CPU_TIME_SWITCH, true)"));
        assertEquals("adpf_cpu_time", DecoderPerformanceHints.CPU_TIME_SWITCH);
        assertTrue("off or inactive, no thread clock is read",
                loop.contains("if (hintsActive && cpuTime) workCpuStartNs = Debug.threadCpuTimeNanos();"));
        assertFalse("ADPF availability is not cached outside the frame loop",
                loop.contains("boolean hintsActive = performanceHints.isActive();"));
        assertTrue("ADPF availability is sampled per output frame",
                loop.contains("hintsActive = performanceHints.isActive();"));
        assertTrue(loop.contains("if (workStartNs != 0 && hintsActive)"));
        int start = loop.indexOf("workCpuStartNs = Debug.threadCpuTimeNanos();");
        int dequeue = loop.indexOf("videoDecoder.dequeueOutputBuffer(info, pollUs)");
        assertTrue("the window starts after the idle dequeue", start > dequeue && dequeue > 0);
        assertTrue("busy polls stay at 50ms; idle polls slow to 250ms after 20 empties",
                loop.contains("int pollUs = idlePolls > 20 ? 250000 : 50000;"));
    }

    @Test
    public void submitWorkHandsEachSubmissionToTheNextReportOnce() {
        DecoderPerformanceHints.SubmitWork work = new DecoderPerformanceHints.SubmitWork();
        assertEquals(0, work.take());
        assertEquals(0, work.threadId());
        work.add(42, 300_000);
        work.add(42, 200_000);
        assertEquals(42, work.threadId());
        assertEquals(500_000, work.take());
        // Reported once: the next frame starts from nothing.
        assertEquals(0, work.take());
        // A clock that steps back is no negative work.
        work.add(43, -5);
        assertEquals(0, work.take());
        assertEquals("a second submit thread joins the first", 43, work.secondThreadId());
        assertEquals(42, work.threadId());
        work.add(42, 1);
        work.add(43, 1);
        assertEquals("only two distinct threads are kept", 42, work.threadId());
        // A recovery drops what its flushed frames took.
        work.add(43, 1_000);
        work.reset();
        assertEquals(0, work.take());
    }

    @Test
    public void submitWorkCachesThreadIdsPerThread() throws Exception {
        DecoderPerformanceHints.SubmitWork work = new DecoderPerformanceHints.SubmitWork();
        int mainTid = Process.myTid();
        assertEquals((int) Thread.currentThread().getId(), mainTid);
        work.add(100_000L);
        work.add(200_000L);
        assertEquals(mainTid, work.threadId());
        assertEquals(0, work.secondThreadId());
        assertEquals(300_000L, work.take());

        int[] otherTid = new int[1];
        Thread other = new Thread(() -> {
            otherTid[0] = Process.myTid();
            work.add(40_000L);
            work.add(60_000L);
        }, "submit-work-cached-tid");
        other.start();
        other.join(2_000);
        assertFalse(other.isAlive());
        assertEquals(mainTid, work.threadId());
        assertEquals(otherTid[0], work.secondThreadId());
        assertTrue("distinct submit threads get their own cached id", otherTid[0] != mainTid);
        assertEquals(100_000L, work.take());

        String hints = hintsSource();
        assertTrue("the tid cache lives on SubmitWork",
                hints.contains("private final ThreadLocal<Integer> cachedThreadId = new ThreadLocal<Integer>()"));
        assertTrue(hints.contains("add(cachedThreadId.get(), cpuNs);"));
    }

    @Test
    public void theSessionListsTheCreatingThreadAndEachSubmitThreadOnce() {
        assertArrayEquals(new int[] { 7 }, DecoderPerformanceHints.threadList(7, 0, 0));
        assertArrayEquals(new int[] { 7, 8 }, DecoderPerformanceHints.threadList(7, 7, 8));
        assertArrayEquals(new int[] { 7, 8, 9 }, DecoderPerformanceHints.threadList(7, 8, 9));
        assertArrayEquals(new int[] { 7, 8 }, DecoderPerformanceHints.threadList(7, 8, 8));
    }

    // The submit side must measure CPU time and only when the switch is on: off, a frame costs
    // no clock reads (no added latency by default).
    @Test
    public void submitThreadTimingIsCpuTimeAndBehindItsSwitch() throws Exception {
        String source = renderer();
        int method = source.indexOf("public int submitDecodeUnit(");
        assertTrue(method > 0);
        String wrapper = source.substring(method, source.indexOf("private int queueDecodeUnit(", method));
        int off = wrapper.indexOf("if (!submitHints) {");
        int firstClock = wrapper.indexOf("Debug.threadCpuTimeNanos()");
        assertTrue("off returns before any clock read", off > 0 && firstClock > off &&
                wrapper.indexOf("return queueDecodeUnit(", off) < firstClock);
        assertTrue(wrapper.contains("submitWork.add(Debug.threadCpuTimeNanos() - cpuStartNs);"));
        assertFalse("Process.myTid() is cached per thread, not read per unit",
                wrapper.contains("Process.myTid()"));
        assertFalse(wrapper.contains("System.nanoTime()"));
        assertTrue("on by default, which the property overrides",
                source.contains("MediaCodecHelper.debugSwitch(DecoderPerformanceHints.SUBMIT_SWITCH, true)"));
        assertEquals("submit_adpf", DecoderPerformanceHints.SUBMIT_SWITCH);
    }

    @Test
    @Config(sdk = 34, shadows = ThrowingHintSessionShadow.class)
    public void adpfGuardsZeroFrameRateAndPowerHalRuntimeExceptions() throws Exception {
        String hints = hintsSource();
        assertTrue(hints.contains("enabled && frameRate > 0"));
        assertTrue(hints.contains("if (frameRate > 0)"));

        android.content.Context context = org.robolectric.RuntimeEnvironment.getApplication();
        // Zero frame rate must not throw ArithmeticException in ctor.
        DecoderPerformanceHints zeroFps = new DecoderPerformanceHints(context, true, 0);
        assertFalse(zeroFps.isActive());
        zeroFps.reportWorkDuration(1_000_000L, 0);
        zeroFps.close();

        // A throwing Power HAL session must not crash reportWorkDuration or close.
        PerformanceHintManager.Session badSession = newFakeSession();
        ThrowingHintSessionShadow.throwOnUpdate = false;
        try {
            DecoderPerformanceHints reportThrows = new DecoderPerformanceHints(
                    (threads, targetDurationNs) -> badSession, 60);
            reportThrows.reportWorkDuration(500_000L, 120);
            reportThrows.reportWorkDuration(500_000L, 0);
            reportThrows.close();
            assertFalse(reportThrows.isActive());
        } finally {
            ThrowingHintSessionShadow.throwOnUpdate = true;
        }
        DecoderPerformanceHints updateThrows = new DecoderPerformanceHints(
                (threads, targetDurationNs) -> badSession, 60);
        updateThrows.reportWorkDuration(500_000L, 120);
        updateThrows.reportWorkDuration(500_000L, 0);
        updateThrows.close();
        assertFalse(updateThrows.isActive());
    }

    @Test
    @Config(sdk = 34, shadows = RecordingHintSessionShadow.class)
    public void sessionOperationsAreSerializedOnTheOwnerThread() throws Exception {
        PerformanceHintManager.Session fake = newFakeSession();
        RecordingHintSessionShadow session = Shadow.extract(fake);
        long callerThreadId = Thread.currentThread().getId();
        int callerTid = Process.myTid();

        AtomicReference<int[]> createdThreads = new AtomicReference<>();
        AtomicReference<Long> createdTarget = new AtomicReference<>();
        CountDownLatch created = new CountDownLatch(1);
        AtomicReference<Long> ownerThreadId = new AtomicReference<>();
        DecoderPerformanceHints hints = new DecoderPerformanceHints((threads, target) -> {
            ownerThreadId.set(Thread.currentThread().getId());
            createdThreads.set(threads.clone());
            createdTarget.set(target);
            created.countDown();
            return fake;
        }, 60);
        try {
            assertTrue(created.await(2, TimeUnit.SECONDS));
            assertTrue("createHintSession runs off the renderer thread",
                    ownerThreadId.get() != callerThreadId);
            assertArrayEquals(new int[] { callerTid }, createdThreads.get());
            assertEquals(16_666_666L, createdTarget.get().longValue());
            assertTrue(hints.isActive());

            session.reportLatch = new CountDownLatch(1);
            hints.reportWorkDuration(1_500_000L, 60);
            assertTrue(session.reportLatch.await(2, TimeUnit.SECONDS));
            synchronized (session.reports) {
                assertEquals(Collections.singletonList(1_500_000L), new ArrayList<>(session.reports));
                assertEquals(Collections.singletonList(ownerThreadId.get()), new ArrayList<>(session.reportThreads));
            }

            session.reportLatch = new CountDownLatch(1);
            hints.reportWorkDuration(2_000_000L, 120);
            assertTrue(session.reportLatch.await(2, TimeUnit.SECONDS));
            synchronized (session.reports) {
                assertEquals(2, session.reports.size());
                assertTrue("each cycle is reported on its own, never summed",
                        !session.reports.contains(3_500_000L));
            }
            synchronized (session.targets) {
                assertEquals(Collections.singletonList(8_333_333L), new ArrayList<>(session.targets));
                assertEquals(Collections.singletonList(ownerThreadId.get()), new ArrayList<>(session.targetThreads));
            }

            session.setThreadsLatch = new CountDownLatch(1);
            hints.setSubmitThreads(111, 222);
            assertTrue(session.setThreadsLatch.await(2, TimeUnit.SECONDS));
            assertEquals(1, session.setThreadsCalls.get());
            assertEquals(ownerThreadId.get().longValue(), session.setThreadsThreadId);
            assertArrayEquals(new int[] { callerTid, 111, 222 }, session.lastThreadSet);
            // Same set again is a no-op, not another session call.
            hints.setSubmitThreads(111, 222);
            hints.close();
            assertEquals(1, session.setThreadsCalls.get());
            assertEquals(1, session.closeCalls.get());
            assertEquals(ownerThreadId.get().longValue(), session.closeThreadId);
            assertFalse(hints.isActive());
            // Calls after close do nothing.
            synchronized (session.reports) {
                assertEquals(2, session.reports.size());
            }
            hints.reportWorkDuration(9_000_000L, 60);
            synchronized (session.reports) {
                assertEquals(2, session.reports.size());
            }
            assertFalse(session.operationAfterClose.get());
        } finally {
            hints.close();
        }
    }

    @Test
    @Config(sdk = 34, shadows = RecordingHintSessionShadow.class)
    public void concurrentReportsThreadsAndCloseAreRaceSafe() throws Exception {
        PerformanceHintManager.Session fake = newFakeSession();
        RecordingHintSessionShadow session = Shadow.extract(fake);
        AtomicReference<Throwable> failure = new AtomicReference<>();
        DecoderPerformanceHints hints = new DecoderPerformanceHints(
                (threads, target) -> fake, 60);
        int workerThreads = 4;
        CountDownLatch start = new CountDownLatch(1);
        CountDownLatch inFlight = new CountDownLatch(1);
        CountDownLatch done = new CountDownLatch(workerThreads);
        Thread[] workers = new Thread[workerThreads];
        for (int t = 0; t < workerThreads; t++) {
            final int id = t;
            workers[t] = new Thread(() -> {
                try {
                    start.await();
                    for (int i = 0; i < 200; i++) {
                        if ((id & 1) == 0) {
                            hints.reportWorkDuration(1_000L + (id * 200 + i) % 200, 60);
                        } else {
                            hints.setSubmitThreads(100 + (i % 3), 200 + (i % 3));
                        }
                        if (i == 10) inFlight.countDown();
                        if ((i & 7) == 0) Thread.yield();
                    }
                } catch (Throwable e) {
                    failure.compareAndSet(null, e);
                } finally {
                    done.countDown();
                }
            }, "adpf-race-" + t);
            workers[t].start();
        }
        start.countDown();
        Thread closer = new Thread(() -> {
            try {
                inFlight.await(2, TimeUnit.SECONDS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            hints.close();
        }, "adpf-race-close");
        closer.start();
        assertTrue(done.await(5, TimeUnit.SECONDS));
        closer.join(5_000);
        for (Thread worker : workers) {
            worker.join(5_000);
            assertFalse(worker.isAlive());
        }
        assertFalse(closer.isAlive());
        if (failure.get() != null) {
            throw new AssertionError("concurrent ADPF call failed", failure.get());
        }
        hints.close();
        assertFalse(hints.isActive());
        assertEquals("close is serialized once", 1, session.closeCalls.get());
        assertFalse("no session call may run after close", session.operationAfterClose.get());
        synchronized (session.reports) {
            for (long report : session.reports) {
                assertTrue("coalesced reports stay individual, never summed",
                        report >= 1_000L && report < 1_200L);
            }
        }
    }

    @Test
    @Config(sdk = 33, shadows = RecordingHintSessionShadow.class)
    public void api31To33ReplacesTheSessionWhenSubmitThreadsChange() throws Exception {
        PerformanceHintManager.Session firstSession = newFakeSession();
        PerformanceHintManager.Session secondSession = newFakeSession();
        RecordingHintSessionShadow first = Shadow.extract(firstSession);
        RecordingHintSessionShadow second = Shadow.extract(secondSession);
        long callerThreadId = Thread.currentThread().getId();
        int callerTid = Process.myTid();

        AtomicInteger creations = new AtomicInteger();
        CountDownLatch initialCreated = new CountDownLatch(1);
        CountDownLatch replacementCreated = new CountDownLatch(1);
        AtomicReference<Long> ownerThreadId = new AtomicReference<>();
        AtomicReference<int[]> replacementThreads = new AtomicReference<>();
        AtomicReference<Long> replacementTarget = new AtomicReference<>();
        DecoderPerformanceHints hints = new DecoderPerformanceHints((threads, target) -> {
            if (creations.getAndIncrement() == 0) {
                initialCreated.countDown();
                return firstSession;
            }
            ownerThreadId.set(Thread.currentThread().getId());
            replacementThreads.set(threads.clone());
            replacementTarget.set(target);
            replacementCreated.countDown();
            return secondSession;
        }, 60);
        try {
            assertTrue(initialCreated.await(2, TimeUnit.SECONDS));
            first.closeLatch = new CountDownLatch(1);
            hints.setSubmitThreads(77, 88);
            assertTrue(replacementCreated.await(2, TimeUnit.SECONDS));
            assertTrue(first.closeLatch.await(2, TimeUnit.SECONDS));
            assertTrue("the replacement session is created off the renderer thread",
                    ownerThreadId.get() != callerThreadId);
            assertArrayEquals(new int[] { callerTid, 77, 88 }, replacementThreads.get());
            assertEquals(16_666_666L, replacementTarget.get().longValue());
            assertEquals(1, first.closeCalls.get());
            assertEquals(ownerThreadId.get().longValue(), first.closeThreadId);
            assertEquals("API 31-33 has no setThreads", 0, first.setThreadsCalls.get());

            second.reportLatch = new CountDownLatch(1);
            hints.reportWorkDuration(700_000L, 60);
            assertTrue(second.reportLatch.await(2, TimeUnit.SECONDS));
            synchronized (second.reports) {
                assertEquals(Collections.singletonList(700_000L), new ArrayList<>(second.reports));
                assertEquals(Collections.singletonList(ownerThreadId.get()), new ArrayList<>(second.reportThreads));
            }
            synchronized (first.reports) {
                assertTrue("reports go to the replacement session", first.reports.isEmpty());
            }
        } finally {
            hints.close();
        }
        assertEquals(1, second.closeCalls.get());
        assertEquals(ownerThreadId.get().longValue(), second.closeThreadId);
    }

    @Test
    @Config(sdk = 34, shadows = RecordingHintSessionShadow.class)
    public void closeAsyncIsNonblockingAndAwaitClosedJoinsWithoutHoldingTheLock() throws Exception {
        PerformanceHintManager.Session fake = newFakeSession();
        RecordingHintSessionShadow session = Shadow.extract(fake);
        CountDownLatch created = new CountDownLatch(1);
        DecoderPerformanceHints hints = new DecoderPerformanceHints((threads, target) -> {
            created.countDown();
            return fake;
        }, 60);
        CountDownLatch allowClose = new CountDownLatch(1);
        try {
            assertTrue(created.await(2, TimeUnit.SECONDS));
            session.closeEntered = new CountDownLatch(1);
            session.allowClose = allowClose;
            long startNs = System.nanoTime();
            hints.closeAsync();
            long closeAsyncMs = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - startNs);
            assertTrue("closeAsync must not wait for the owner/session close: " + closeAsyncMs + " ms",
                    closeAsyncMs < 200);
            assertFalse(hints.isActive());
            assertTrue("owner reached the slow session.close",
                    session.closeEntered.await(2, TimeUnit.SECONDS));

            CountDownLatch waiterStarted = new CountDownLatch(1);
            AtomicReference<Throwable> waiterFailure = new AtomicReference<>();
            Thread waiter = new Thread(() -> {
                waiterStarted.countDown();
                try {
                    hints.awaitClosed();
                } catch (Throwable e) {
                    waiterFailure.set(e);
                }
            }, "adpf-await-closed");
            waiter.start();
            assertTrue(waiterStarted.await(2, TimeUnit.SECONDS));

            Object lock = ReflectionHelpers.getField(hints, "lock");
            CountDownLatch lockAcquired = new CountDownLatch(1);
            Thread lockProbe = new Thread(() -> {
                synchronized (lock) {
                    lockAcquired.countDown();
                }
            });
            lockProbe.start();
            assertTrue("awaitClosed must not hold the hints lock while joining",
                    lockAcquired.await(2, TimeUnit.SECONDS));
            lockProbe.join(2_000);
            long callStartNs = System.nanoTime();
            hints.setSubmitThreads(11, 22);
            assertTrue("hints calls stay nonblocking while awaitClosed joins",
                    TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - callStartNs) < 200);
            assertTrue("awaitClosed waits for the slow session close", waiter.isAlive());

            allowClose.countDown();
            waiter.join(2_000);
            assertFalse(waiter.isAlive());
            assertNull(waiterFailure.get());
            assertEquals(1, session.closeCalls.get());
            long againStartNs = System.nanoTime();
            hints.awaitClosed();
            assertTrue("awaitClosed after the owner exited returns promptly",
                    TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - againStartNs) < 200);
        } finally {
            allowClose.countDown();
            hints.close();
        }
    }

    @Test
    public void nullAsyncSessionClearsActiveAndBothLoopsRecheckAvailabilityPerFrame() throws Exception {
        CountDownLatch entered = new CountDownLatch(1);
        CountDownLatch release = new CountDownLatch(1);
        AtomicInteger creations = new AtomicInteger();
        DecoderPerformanceHints hints = new DecoderPerformanceHints((threads, target) -> {
            if (creations.getAndIncrement() == 0) {
                entered.countDown();
                try {
                    release.await(2, TimeUnit.SECONDS);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            }
            return null;
        }, 60);
        try {
            assertTrue(entered.await(2, TimeUnit.SECONDS));
            assertTrue("planned session is active while async creation is pending", hints.isActive());
            release.countDown();
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(2);
            while (hints.isActive() && System.nanoTime() < deadline) Thread.sleep(2);
            assertFalse("a null session clears active", hints.isActive());
            hints.reportWorkDuration(1_000_000L, 60);
            hints.setSubmitThreads(11, 22);
            assertFalse(hints.isActive());
        } finally {
            release.countDown();
            hints.close();
        }

        // The renderer loops read the per-frame snapshot before timing and reuse it in finally.
        String loop = rendererLoop(renderer());
        int whileLoop = loop.indexOf("while (!stopping)");
        int sample = loop.indexOf("hintsActive = performanceHints.isActive();");
        int clock = loop.indexOf("if (hintsActive && cpuTime) workCpuStartNs = Debug.threadCpuTimeNanos();");
        int handle = loop.indexOf("framePresenter.handleDecodedOutput");
        assertTrue("renderer samples ADPF before timing",
                sample > whileLoop && clock > sample && handle > clock);
        assertFalse(loop.contains("boolean hintsActive = performanceHints.isActive();"));
        assertTrue(loop.contains("if (workStartNs != 0 && hintsActive)"));

        String async = asyncModeSource();
        int drain = async.indexOf("private void drainLoop()");
        assertTrue(drain > 0);
        String drainLoop = async.substring(drain);
        int asyncWhile = drainLoop.indexOf("while (active && !r.stopping)");
        int asyncSample = drainLoop.indexOf("hintsActive = performanceHints != null && performanceHints.isActive();");
        int asyncClock = drainLoop.indexOf("if (hintsActive && cpuTime) workCpuStartNs = Debug.threadCpuTimeNanos();");
        int asyncHandle = drainLoop.indexOf("r.framePresenter.handleDecodedOutput");
        assertTrue("async samples ADPF before timing",
                asyncWhile > 0 && asyncSample > asyncWhile && asyncClock > asyncSample && asyncHandle > asyncClock);
        assertFalse(drainLoop.contains("boolean hintsActive = performanceHints.isActive();"));
        assertTrue(drainLoop.contains(
                "if (formatChange == null && workStartNs != 0 && hintsActive && performanceHints != null)"));
    }

    @Implements(PerformanceHintManager.Session.class)
    public static class RecordingHintSessionShadow {
        final List<Long> reports = Collections.synchronizedList(new ArrayList<>());
        final List<Long> reportThreads = Collections.synchronizedList(new ArrayList<>());
        final List<Long> targets = Collections.synchronizedList(new ArrayList<>());
        final List<Long> targetThreads = Collections.synchronizedList(new ArrayList<>());
        final AtomicInteger setThreadsCalls = new AtomicInteger();
        final AtomicInteger closeCalls = new AtomicInteger();
        final AtomicBoolean operationAfterClose = new AtomicBoolean();
        volatile long setThreadsThreadId = -1;
        volatile int[] lastThreadSet;
        volatile long closeThreadId = -1;
        volatile boolean closed;
        volatile CountDownLatch reportLatch;
        volatile CountDownLatch setThreadsLatch;
        volatile CountDownLatch closeLatch;
        volatile CountDownLatch closeEntered;
        volatile CountDownLatch allowClose;

        @Implementation
        public void reportActualWorkDuration(long actualDurationNanos) {
            if (closed) operationAfterClose.set(true);
            reports.add(actualDurationNanos);
            reportThreads.add(Thread.currentThread().getId());
            CountDownLatch latch = reportLatch;
            if (latch != null) latch.countDown();
        }

        @Implementation
        public void updateTargetWorkDuration(long targetDurationNanos) {
            if (closed) operationAfterClose.set(true);
            targets.add(targetDurationNanos);
            targetThreads.add(Thread.currentThread().getId());
        }

        @Implementation
        public void setThreads(int[] threads) {
            if (closed) operationAfterClose.set(true);
            setThreadsCalls.incrementAndGet();
            setThreadsThreadId = Thread.currentThread().getId();
            lastThreadSet = threads != null ? threads.clone() : null;
            CountDownLatch latch = setThreadsLatch;
            if (latch != null) latch.countDown();
        }

        @Implementation
        public void close() {
            CountDownLatch entered = closeEntered;
            if (entered != null) entered.countDown();
            CountDownLatch block = allowClose;
            if (block != null) {
                try {
                    block.await(5, TimeUnit.SECONDS);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            }
            closeCalls.incrementAndGet();
            closeThreadId = Thread.currentThread().getId();
            closed = true;
            CountDownLatch latch = closeLatch;
            if (latch != null) latch.countDown();
        }
    }

    @Implements(PerformanceHintManager.Session.class)
    public static class ThrowingHintSessionShadow {
        static volatile boolean throwOnUpdate = true;

        @Implementation
        public void updateTargetWorkDuration(long targetDurationNanos) {
            if (throwOnUpdate) {
                throw new IllegalStateException("HAL dead");
            }
        }

        @Implementation
        public void reportActualWorkDuration(long actualDurationNanos) {
            throw new IllegalStateException("HAL dead");
        }

        @Implementation
        public void close() {
            throw new IllegalStateException("HAL dead");
        }
    }
}
