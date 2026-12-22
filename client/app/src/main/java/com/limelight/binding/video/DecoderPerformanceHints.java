package com.limelight.binding.video;

import android.content.Context;
import android.os.Build;
import android.os.PerformanceHintManager;
import android.os.Process;

import androidx.annotation.RequiresApi;

import com.limelight.LimeLog;

import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Android ADPF {@link PerformanceHintManager} session wrapper reporting video decode and submit
 * thread work durations to the system scheduler.
 *
 * <p>Android requires callers to synchronize all use of a {@link PerformanceHintManager.Session}.
 * Every session operation (creation, work reports, target updates, thread sets, replacement
 * sessions and close) is serialized on one dedicated owner thread, so the render and submit
 * threads only record a duration and hand it off. Requests posted while an earlier one is still
 * pending are coalesced by replacing the pending value; work durations are never summed, and a
 * pending target change or close is never dropped.
 */
final class DecoderPerformanceHints implements AutoCloseable {
    /** debug.nightjar.submit_adpf: the submit thread joins the renderer's session; overrides the Debug setting (on by default). */
    static final String SUBMIT_SWITCH = "submit_adpf";
    /** debug.nightjar.adpf_cpu_time: the renderer reports thread CPU time, not wall time (on by default). */
    static final String CPU_TIME_SWITCH = "adpf_cpu_time";
    private static final long CLOSE_JOIN_TIMEOUT_MS = 1_000L;

    /** Creates a session; invoked only on the owner thread. */
    interface SessionFactory {
        PerformanceHintManager.Session create(int[] threads, long targetDurationNs);
    }

    private final Object lock = new Object();
    private final SessionFactory sessionFactory;
    private final int ownThreadId;
    // Written in the constructor before the owner starts, then changed only on the owner thread.
    private long targetDurationNs;
    private Thread owner;
    private volatile boolean active;

    // Mailbox guarded by lock. A pending value is replaced, never merged or summed.
    private boolean hasPendingReport;
    private long pendingDurationNs;
    private int pendingFrameRate;
    private boolean hasPendingThreads;
    private int pendingThread1;
    private int pendingThread2;
    private int pendingThread3;
    private boolean pendingThreadsNewSet;
    // Last thread set asked for (even when refused), for the once-per-set dedupe.
    private int submitThreadId;
    private int submitThreadId2;
    private int submitThreadId3;
    private boolean submitThreadsPending;
    private long submitThreadsRetryNs;
    private boolean closeRequested;
    private boolean closed;

    DecoderPerformanceHints(Context context, boolean enabled, int frameRate) {
        this(context, enabled, frameRate, null, true);
    }

    /** Test seam: uses a supplied session factory instead of Context's system service. */
    DecoderPerformanceHints(SessionFactory sessionFactory, int frameRate) {
        this(null, true, frameRate, sessionFactory, false);
    }

    private DecoderPerformanceHints(Context context, boolean enabled, int frameRate,
                                    SessionFactory suppliedFactory, boolean fromContext) {
        SessionFactory factory = null;
        int threadId = 0;
        long initialTargetNs = 0;
        if (enabled && frameRate > 0 && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            if (fromContext) {
                PerformanceHintManager manager = context != null
                        ? context.getSystemService(PerformanceHintManager.class) : null;
                if (manager != null) {
                    factory = (threads, target) -> manager.createHintSession(threads, target);
                }
            } else {
                factory = suppliedFactory;
            }
            if (factory != null) {
                initialTargetNs = 1000000000L / frameRate;
                // Captured on the renderer/submission thread: the session tracks these threads,
                // not the owner thread that creates and reports on it.
                threadId = Process.myTid();
            }
        }
        this.sessionFactory = factory;
        this.ownThreadId = threadId;
        this.targetDurationNs = initialTargetNs;
        if (factory != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            startOwner();
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private void startOwner() {
        Thread thread = new Thread(this::ownerLoop, "Video - ADPF Hints");
        thread.setDaemon(true);
        synchronized (lock) {
            owner = thread;
            active = true;
        }
        thread.start();
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private void ownerLoop() {
        PerformanceHintManager.Session session = null;
        try {
            try {
                session = sessionFactory.create(new int[] { ownThreadId }, targetDurationNs);
            } catch (RuntimeException e) {
                LimeLog.warning("Performance hint session creation failed: " + e);
            }
            if (session == null) {
                return;
            }
            for (;;) {
                boolean handleThreads = false;
                int first = 0, second = 0, third = 0;
                boolean newSet = false;
                boolean handleReport = false;
                long durationNs = 0;
                int frameRate = 0;
                synchronized (lock) {
                    while (!hasPendingThreads && !hasPendingReport && !closeRequested) {
                        try {
                            lock.wait();
                        } catch (InterruptedException e) {
                            // Only close() wakes this thread for good; re-check the flags.
                        }
                    }
                    if (hasPendingThreads) {
                        handleThreads = true;
                        first = pendingThread1;
                        second = pendingThread2;
                        third = pendingThread3;
                        newSet = pendingThreadsNewSet;
                        hasPendingThreads = false;
                        pendingThreadsNewSet = false;
                    } else if (hasPendingReport) {
                        handleReport = true;
                        durationNs = pendingDurationNs;
                        frameRate = pendingFrameRate;
                        hasPendingReport = false;
                        pendingFrameRate = 0;
                    } else if (closeRequested) {
                        break;
                    }
                }
                if (handleThreads) {
                    session = applySubmitThreads(session, first, second, third, newSet);
                } else if (handleReport) {
                    reportOnOwner(session, durationNs, frameRate);
                }
            }
        } finally {
            if (session != null) {
                try {
                    session.close();
                } catch (RuntimeException e) {
                    LimeLog.warning("Performance hint session close failed: " + e);
                }
            }
            active = false;
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private void reportOnOwner(PerformanceHintManager.Session session, long durationNs, int frameRate) {
        try {
            if (frameRate > 0) {
                long frameIntervalNs = 1000000000L / frameRate;
                if (frameIntervalNs != targetDurationNs) {
                    session.updateTargetWorkDuration(frameIntervalNs);
                    targetDurationNs = frameIntervalNs;
                }
            }
            session.reportActualWorkDuration(Math.max(1, durationNs));
        } catch (RuntimeException e) {
            LimeLog.warning("Performance hint work duration report failed: " + e);
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private PerformanceHintManager.Session applySubmitThreads(
            PerformanceHintManager.Session session, int first, int second, int third, boolean newSet) {
        int[] threads = threadList(ownThreadId, first, second, third);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            // The owner catches everything so a report never escapes into the render loop.
            try {
                session.setThreads(threads);
            } catch (IllegalStateException e) {
                // The session is not in the foreground (picture-in-picture): try again later.
                synchronized (lock) {
                    if (submitThreadId == first && submitThreadId2 == second && submitThreadId3 == third) {
                        submitThreadsPending = true;
                        submitThreadsRetryNs = System.nanoTime() + 1_000_000_000L;
                    }
                }
                if (newSet) {
                    LimeLog.warning("Performance hint session refused submit threads " + first + ", " + second + ": " + e);
                }
            } catch (RuntimeException e) {
                LimeLog.warning("Performance hint session refused submit threads " + first + ", " + second + ": " + e);
            }
        } else {
            PerformanceHintManager.Session replacement;
            try {
                replacement = sessionFactory.create(threads, targetDurationNs);
            } catch (RuntimeException e) {
                LimeLog.warning("Performance hint session could not add submit threads " + first + ", " + second + ": " + e);
                return session;
            }
            if (replacement == null) {
                LimeLog.warning("Performance hint session could not add submit threads " + first + ", " + second);
            } else {
                try {
                    session.close();
                } catch (RuntimeException e) {
                    LimeLog.warning("Performance hint session close failed: " + e);
                }
                return replacement;
            }
        }
        return session;
    }

    /**
     * Puts the threads that submit decode units in the session beside the creating thread, so the
     * governor boosts the whole path and not just the hand-off: the receive thread for units it
     * submits in place and the InputSubmit worker for the ones handed off. A new pair replaces the
     * last one; the same pair is a no-op. 0 is no thread.
     */
    void setSubmitThreads(int first, int second) {
        setSubmitThreads(first, second, 0);
    }

    void setSubmitThreads(int first, int second, int third) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S || (first == 0 && second == 0 && third == 0)) {
            return;
        }
        boolean logNewSet = false;
        synchronized (lock) {
            if (closed || !active) {
                return;
            }
            boolean sameSet = first == submitThreadId && second == submitThreadId2 && third == submitThreadId3;
            // A set refused because the app was not in the foreground is tried again once a second.
            if (sameSet && (!submitThreadsPending || System.nanoTime() < submitThreadsRetryNs)) {
                return;
            }
            if (!sameSet) {
                // Remembered even when refused, so a lasting refusal is logged once and not retried every frame.
                submitThreadId = first;
                submitThreadId2 = second;
                submitThreadId3 = third;
                logNewSet = true;
            }
            submitThreadsPending = false;
            pendingThread1 = first;
            pendingThread2 = second;
            pendingThread3 = third;
            pendingThreadsNewSet = !sameSet;
            hasPendingThreads = true;
            lock.notifyAll();
        }
        if (logNewSet) {
            // Once per new set, not per frame.
            LimeLog.info("Performance hint submit threads: " + first + ", " + second +
                    (third != 0 ? ", " + third : ""));
        }
    }

    /** The creating thread, then each submit/callback thread once (none is 0 or the creating thread). */
    static int[] threadList(int own, int first, int second) {
        return threadList(own, first, second, 0);
    }

    static int[] threadList(int own, int first, int second, int third) {
        int n = 1;
        int[] out = { own, 0, 0, 0 };
        if (first != 0 && first != own) out[n++] = first;
        if (second != 0 && second != own && second != first) out[n++] = second;
        if (third != 0 && third != own && third != first && third != second) out[n++] = third;
        return java.util.Arrays.copyOf(out, n);
    }

    /** True while an ADPF hint session is planned or open; callers skip threadCpuTimeNanos() when false. */
    boolean isActive() {
        return active;
    }

    void reportWorkDuration(long durationNs, int frameRate) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S || !active) {
            return;
        }
        synchronized (lock) {
            if (closed || !active) {
                return;
            }
            if (frameRate > 0) {
                pendingFrameRate = frameRate;
            }
            // A pending report is replaced by the latest one, never summed; if the owner has
            // already picked the previous one up, it reports it and this becomes the next cycle.
            pendingDurationNs = Math.max(1, durationNs);
            hasPendingReport = true;
            lock.notifyAll();
        }
    }

    /**
     * Signals shutdown without waiting for the owner thread: it closes the session and exits on its
     * own. Pair with {@link #awaitClosed()} outside caller locks when the caller can wait.
     */
    void closeAsync() {
        synchronized (lock) {
            if (!closed) {
                closed = true;
                active = false;
                closeRequested = true;
                lock.notifyAll();
            }
        }
    }

    /**
     * Bounded wait for the owner thread to close its session and exit, after {@link #closeAsync()}.
     * The hints lock is not held while joining, so callers can run this outside their own locks.
     */
    void awaitClosed() {
        Thread thread;
        synchronized (lock) {
            if (!closed) return;
            thread = owner;
        }
        if (thread != null && thread != Thread.currentThread()) {
            joinBounded(thread);
        }
    }

    @Override
    public void close() {
        closeAsync();
        awaitClosed();
    }

    private static void joinBounded(Thread thread) {
        long deadlineNs = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(CLOSE_JOIN_TIMEOUT_MS);
        boolean interrupted = false;
        while (thread.isAlive()) {
            long remainingNs = deadlineNs - System.nanoTime();
            if (remainingNs <= 0) {
                LimeLog.warning("Timed out waiting for performance hint owner thread to stop");
                thread.interrupt();
                break;
            }
            long remainingMs = Math.max(1L, TimeUnit.NANOSECONDS.toMillis(remainingNs));
            try {
                thread.join(remainingMs);
            } catch (InterruptedException e) {
                interrupted = true;
            }
        }
        if (interrupted) {
            Thread.currentThread().interrupt();
        }
    }

    /**
     * The submit thread's CPU time since the renderer last reported, so each frame's report covers
     * both threads. CPU time, not wall time: the submit thread blocks for input buffers and spacing,
     * and that waiting is no work for ADPF (wall time was why the first version was reverted).
     */
    static final class SubmitWork {
        private final AtomicLong unreportedNs = new AtomicLong();
        // Process.myTid() is a syscall: cache it once per submit thread instead of per unit.
        private final ThreadLocal<Integer> cachedThreadId = new ThreadLocal<Integer>() {
            @Override
            protected Integer initialValue() {
                return Process.myTid();
            }
        };
        // The receive thread (in-place units) and the InputSubmit worker (handed-off ones) both submit.
        private volatile int threadId;
        private volatile int threadId2;

        /** On a submit thread, after a decode unit: its cached thread id and the CPU time it took. */
        void add(long cpuNs) {
            add(cachedThreadId.get(), cpuNs);
        }

        /** On a submit thread, after a decode unit: its thread id and the CPU time it took. */
        void add(int submitThreadId, long cpuNs) {
            if (submitThreadId != threadId && submitThreadId != threadId2) {
                // Both submit threads can see a new id at once; the lock keeps either from overwriting the other.
                synchronized (this) {
                    int first = threadId;
                    if (submitThreadId != first && submitThreadId != threadId2) {
                        if (first == 0) {
                            threadId = submitThreadId;
                        } else {
                            threadId2 = submitThreadId;
                        }
                    }
                }
            }
            if (cpuNs > 0) {
                unreportedNs.addAndGet(cpuNs);
            }
        }

        /** On the renderer thread, with its report: the submit time since the last take. */
        long take() {
            return unreportedNs.getAndSet(0);
        }

        /** The first submit thread seen. */
        int threadId() {
            return threadId;
        }

        /** The second one (the other of receive thread and worker), or 0. */
        int secondThreadId() {
            return threadId2;
        }

        /** A codec recovery drops the frames whose submissions are not reported yet. */
        void reset() {
            unreportedNs.set(0);
        }
    }
}
