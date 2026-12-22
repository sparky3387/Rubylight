/**
 * Tests that the Nightjar JNI readiness check is lock-free after its one-time library load
 * attempt and safely caches both success and failure.
 */
package com.limelight.nvstream.jni;

import org.junit.Test;

import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

/** The JNI availability check is lock-free after the one-time library load attempt. */
public class NightjarJniLoaderTest {
    private static void assertCachedCallSkipsMonitor(NightjarJni.Loader loader, boolean expected,
                                                       Runnable load) throws Exception {
        int threads = 4;
        AtomicBoolean[] results = new AtomicBoolean[threads];
        AtomicReference<Throwable> failure = new AtomicReference<>();
        CountDownLatch done = new CountDownLatch(threads);
        Thread[] probes = new Thread[threads];
        for (int i = 0; i < threads; i++) {
            final int index = i;
            results[index] = new AtomicBoolean(!expected);
            probes[index] = new Thread(() -> {
                try {
                    results[index].set(loader.isAvailable(load));
                } catch (Throwable t) {
                    failure.compareAndSet(null, t);
                } finally {
                    done.countDown();
                }
            }, "loader-fast-path-probe-" + i);
        }
        boolean finished;
        synchronized (loader) {
            for (Thread probe : probes) {
                probe.start();
            }
            finished = done.await(2, TimeUnit.SECONDS);
        }
        if (!finished) {
            done.await(2, TimeUnit.SECONDS);
        }
        if (failure.get() != null) {
            throw new AssertionError("loader probe failed", failure.get());
        }
        assertTrue("cached result must not enter the synchronized monitor", finished);
        for (AtomicBoolean result : results) {
            assertEquals(expected, result.get());
        }
    }

    @Test
    public void firstLoadRunsOnceAndLaterCallsSkipTheMonitor() throws Exception {
        NightjarJni.Loader loader = new NightjarJni.Loader();
        AtomicInteger loads = new AtomicInteger();
        assertTrue(loader.isAvailable(loads::incrementAndGet));
        assertEquals(1, loads.get());

        assertCachedCallSkipsMonitor(loader, true, () -> {
            throw new AssertionError("cached loader must not run the load again");
        });
        assertEquals(1, loads.get());
        assertNull(loader.failure());
        // failure() is lock-free too.
        CountDownLatch failureDone = new CountDownLatch(4);
        String[] failureResults = new String[4];
        AtomicReference<Throwable> failureError = new AtomicReference<>();
        Thread[] failureProbes = new Thread[4];
        for (int i = 0; i < failureProbes.length; i++) {
            final int index = i;
            failureProbes[i] = new Thread(() -> {
                try {
                    failureResults[index] = loader.failure();
                } catch (Throwable t) {
                    failureError.compareAndSet(null, t);
                } finally {
                    failureDone.countDown();
                }
            });
        }
        boolean failureFinished;
        synchronized (loader) {
            for (Thread probe : failureProbes) {
                probe.start();
            }
            failureFinished = failureDone.await(2, TimeUnit.SECONDS);
        }
        if (!failureFinished) {
            failureDone.await(2, TimeUnit.SECONDS);
        }
        assertNull(failureError.get());
        assertTrue("failure() must not enter the synchronized monitor", failureFinished);
        for (String result : failureResults) {
            assertNull(result);
        }
    }

    @Test
    public void failedLoadIsCachedWithoutReEnteringTheMonitor() throws Exception {
        NightjarJni.Loader loader = new NightjarJni.Loader();
        AtomicInteger attempts = new AtomicInteger();
        Runnable missing = () -> {
            attempts.incrementAndGet();
            throw new UnsatisfiedLinkError("missing");
        };

        assertFalse(loader.isAvailable(missing));
        assertEquals(1, attempts.get());
        String expectedFailure = "the library did not load (missing)";
        assertEquals(expectedFailure, loader.failure());

        assertCachedCallSkipsMonitor(loader, false, () -> attempts.incrementAndGet());
        assertEquals(1, attempts.get());
        assertEquals(expectedFailure, loader.failure());

        String[] failureResult = new String[1];
        CountDownLatch failureDone = new CountDownLatch(1);
        Thread failureProbe = new Thread(() -> {
            try {
                failureResult[0] = loader.failure();
            } finally {
                failureDone.countDown();
            }
        });
        boolean failureFinished;
        synchronized (loader) {
            failureProbe.start();
            failureFinished = failureDone.await(2, TimeUnit.SECONDS);
        }
        if (!failureFinished) {
            failureDone.await(2, TimeUnit.SECONDS);
        }
        assertTrue("failure() must not enter the synchronized monitor", failureFinished);
        assertEquals(expectedFailure, failureResult[0]);
    }

    @Test
    public void concurrentFirstCallsRunTheLoadOnce() throws Exception {
        NightjarJni.Loader loader = new NightjarJni.Loader();
        int threads = 8;
        CountDownLatch start = new CountDownLatch(1);
        CountDownLatch done = new CountDownLatch(threads);
        AtomicInteger loads = new AtomicInteger();
        AtomicInteger available = new AtomicInteger();
        AtomicReference<Throwable> failure = new AtomicReference<>();
        Thread[] workers = new Thread[threads];
        for (int i = 0; i < threads; i++) {
            workers[i] = new Thread(() -> {
                try {
                    start.await();
                    if (loader.isAvailable(() -> {
                        loads.incrementAndGet();
                        try {
                            Thread.sleep(20);
                        } catch (InterruptedException e) {
                            Thread.currentThread().interrupt();
                        }
                    })) {
                        available.incrementAndGet();
                    }
                } catch (Throwable t) {
                    failure.compareAndSet(null, t);
                } finally {
                    done.countDown();
                }
            }, "loader-concurrent-" + i);
            workers[i].start();
        }
        start.countDown();
        assertTrue(done.await(5, TimeUnit.SECONDS));
        for (Thread worker : workers) {
            worker.join(2_000);
            assertFalse(worker.isAlive());
        }
        assertNull(failure.get());
        assertEquals("only one thread may run the library load", 1, loads.get());
        assertEquals(threads, available.get());
        assertNull(loader.failure());
    }

    @Test
    public void forceUnavailableForTestStillForcesFalseAndRestoresOnClear() {
        boolean before = NightjarJni.isAvailable();
        String failureBefore = NightjarJni.loadFailure();
        try {
            NightjarJni.forceUnavailableForTest(new UnsatisfiedLinkError("forced"));
            assertFalse(NightjarJni.isAvailable());
            String forced = NightjarJni.loadFailure();
            assertNotNull(forced);
            assertTrue(forced.contains("forced"));
        } finally {
            NightjarJni.forceUnavailableForTest(null);
        }
        assertEquals(before, NightjarJni.isAvailable());
        assertEquals(failureBefore, NightjarJni.loadFailure());
    }
}
