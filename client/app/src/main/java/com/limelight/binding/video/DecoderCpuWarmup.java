/** Optional low-priority CPU work while streaming on Android devices with slow clock ramp-up. */
package com.limelight.binding.video;

import android.annotation.TargetApi;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.os.BatteryManager;
import android.os.Build;
import android.os.PowerManager;

import androidx.core.content.ContextCompat;

import com.limelight.LimeLog;

import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.function.LongSupplier;

public final class DecoderCpuWarmup implements AutoCloseable {
    private final Session session;

    public DecoderCpuWarmup(Context context, String mode) {
        Profile profile = Profile.from(mode);
        session = profile != Profile.OFF && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                ? new AndroidSession(context.getApplicationContext(), profile) : null;
    }

    public void setActive(boolean active) {
        if (session != null) session.setActive(active);
    }

    @Override
    public void close() {
        if (session != null) session.close();
    }

    // Balanced, Strong and Sustained use the base duty cycles from derflacco's
    // CpuWarmUp.java (Artemide_Experimental_Async, bfdadbb8, GPL-3.0). Keep
    // Light for mild heat, omit periodic extra bursts and let Android pick cores.
    enum Profile {
        OFF(0, 0, 0),
        LIGHT(1, 250, 10),
        BALANCED(2, 750, 6),
        STRONG(3, 1500, 4),
        SUSTAINED(3, 10000, 0);

        final int workers;
        final int workUs;
        final int restMs;

        Profile(int workers, int workUs, int restMs) {
            this.workers = workers;
            this.workUs = workUs;
            this.restMs = restMs;
        }

        static Profile from(String mode) {
            if ("light".equals(mode)) return LIGHT;
            if ("balanced".equals(mode)) return BALANCED;
            if ("strong".equals(mode)) return STRONG;
            if ("sustained".equals(mode)) return SUSTAINED;
            return OFF;
        }

        int workerCount(int processors) {
            return Math.min(workers, processors / 2);
        }
    }

    // Older Android versions can load and verify the outer class without resolving the thermal listener.
    private interface Session {
        void setActive(boolean active);
        void close();
    }

    @TargetApi(Build.VERSION_CODES.Q)
    private static final class AndroidSession extends BroadcastReceiver
            implements Session, PowerManager.OnThermalStatusChangedListener {
        private final Context app;
        private final PowerManager power;
        private final Profile requested;
        private final ScheduledThreadPoolExecutor pool;
        private final ScheduledFuture<?>[] tasks;
        private boolean active;
        private Profile applied;
        private int batteryStatus;

        AndroidSession(Context app, Profile requested) {
            this.app = app;
            this.power = (PowerManager) app.getSystemService(Context.POWER_SERVICE);
            this.requested = requested;
            tasks = new ScheduledFuture<?>[requested.workerCount(Runtime.getRuntime().availableProcessors())];
            pool = new ScheduledThreadPoolExecutor(tasks.length, work -> {
                Thread thread = new Thread(work, "DecoderWarmup");
                thread.setPriority(Thread.MIN_PRIORITY);
                return thread;
            });
            pool.setRemoveOnCancelPolicy(true);
            pool.setKeepAliveTime(1, TimeUnit.SECONDS);
            pool.allowCoreThreadTimeOut(true);
        }

        @Override public synchronized void setActive(boolean active) {
            if (pool.isShutdown() || this.active == active) return;
            if (power == null || tasks.length == 0) {
                LimeLog.warning("Decoder CPU warmup needs the power service and at least two processors");
                pool.shutdownNow();
                return;
            }
            this.active = active;
            if (active) {
                try {
                    IntentFilter changes = new IntentFilter(PowerManager.ACTION_POWER_SAVE_MODE_CHANGED);
                    changes.addAction(Intent.ACTION_BATTERY_CHANGED);
                    readBattery(ContextCompat.registerReceiver(app, this, changes, ContextCompat.RECEIVER_NOT_EXPORTED));
                    power.addThermalStatusListener(this);
                    refresh();
                } catch (RuntimeException e) {
                    LimeLog.warning("Decoder CPU warmup unavailable: " + e);
                    close();
                }
            } else {
                cancelTasks();
                try {
                    app.unregisterReceiver(this);
                } catch (RuntimeException e) {
                    LimeLog.warning("Decoder CPU warmup receiver cleanup failed: " + e);
                }
                try {
                    power.removeThermalStatusListener(this);
                } catch (RuntimeException e) {
                    LimeLog.warning("Decoder CPU warmup listener cleanup failed: " + e);
                }
                LimeLog.info("Decoder CPU warmup stopped");
            }
        }

        @Override public synchronized void onReceive(Context context, Intent intent) {
            if (!active) return;
            readBattery(intent);
            refresh();
        }

        // A second signal for devices that never report thermal pressure. The
        // sticky broadcast also protects the first burst on a hot device.
        private void readBattery(Intent intent) {
            if (intent == null || !Intent.ACTION_BATTERY_CHANGED.equals(intent.getAction())
                    || !intent.hasExtra(BatteryManager.EXTRA_TEMPERATURE)) return;
            int tenthsC = intent.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, 0);
            // Leave a 2 °C gap before raising the load again.
            if (tenthsC >= 450 || (batteryStatus == PowerManager.THERMAL_STATUS_MODERATE && tenthsC >= 430)) {
                batteryStatus = PowerManager.THERMAL_STATUS_MODERATE;
            } else if (tenthsC >= 420 || (batteryStatus >= PowerManager.THERMAL_STATUS_LIGHT && tenthsC >= 400)) {
                batteryStatus = PowerManager.THERMAL_STATUS_LIGHT;
            } else {
                batteryStatus = PowerManager.THERMAL_STATUS_NONE;
            }
        }

        @Override public void onThermalStatusChanged(int status) {
            refresh();
        }

        private synchronized void refresh() {
            if (!active) return;
            try {
                // A notification from an earlier activation can still be queued. Read current state.
                boolean saver = power.isPowerSaveMode();
                int status = Math.max(power.getCurrentThermalStatus(), batteryStatus);
                Profile profile = saver || status >= PowerManager.THERMAL_STATUS_MODERATE ? Profile.OFF
                        : status == PowerManager.THERMAL_STATUS_LIGHT ? Profile.LIGHT : requested;
                if (profile == applied) return;
                cancelTasks();
                applied = profile;
                int count = Math.min(profile.workers, tasks.length);
                for (int i = 0; i < count; i++) {
                    Burst burst = new Burst(profile, System::nanoTime);
                    // Fixed delay leaves the full rest even after a scheduling stall.
                    tasks[i] = profile == Profile.SUSTAINED
                            ? pool.schedule(burst, 0, TimeUnit.MILLISECONDS)
                            : pool.scheduleWithFixedDelay(burst, 0, profile.restMs, TimeUnit.MILLISECONDS);
                }
                LimeLog.info("Decoder CPU warmup " + (profile == Profile.OFF ? "paused" : "active") +
                        " requested=" + requested + " workers=" + count +
                        " workUs=" + profile.workUs + " restMs=" + profile.restMs +
                        " thermal=" + status + " batterySaver=" + saver);
            } catch (RuntimeException e) {
                LimeLog.warning("Decoder CPU warmup disabled: " + e);
                close();
            }
        }

        private void cancelTasks() {
            for (int i = 0; i < tasks.length; i++) {
                if (tasks[i] != null) tasks[i].cancel(true);
                tasks[i] = null;
            }
            applied = null;
        }

        @Override public synchronized void close() {
            setActive(false);
            pool.shutdownNow();
        }
    }

    static final class Burst implements Runnable {
        private final long budgetNs;
        private final boolean sustained;
        private final LongSupplier clock;
        // Carry the result across bursts through a volatile store so the JIT keeps the arithmetic.
        private volatile int state = 1;

        Burst(Profile profile, LongSupplier clock) {
            budgetNs = TimeUnit.MICROSECONDS.toNanos(profile.workUs);
            sustained = profile == Profile.SUSTAINED;
            this.clock = clock;
        }

        @Override public void run() {
            int x = state;
            Thread worker = Thread.currentThread();
            do {
                long start = clock.getAsLong();
                // Count preemption against the budget. A fixed iteration cap
                // used to collapse different profiles on fast processors.
                while (!worker.isInterrupted()) {
                    for (int i = 0; i < 64; i++) {
                        x ^= x << 13;
                        x ^= x >>> 17;
                        x ^= x << 5;
                    }
                    if (clock.getAsLong() - start >= budgetNs) break;
                }
                state = x;
            } while (sustained && !worker.isInterrupted());
        }
    }
}
