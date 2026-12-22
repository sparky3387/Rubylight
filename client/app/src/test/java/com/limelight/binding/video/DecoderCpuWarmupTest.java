/** Android CPU warmup stays opt-in, bounded and scoped to the foreground stream. */
package com.limelight.binding.video;

import android.app.Application;
import android.content.BroadcastReceiver;
import android.content.Intent;
import android.os.BatteryManager;
import android.os.Looper;
import android.os.PowerManager;

import com.limelight.binding.video.DecoderCpuWarmup.Profile;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;
import static org.robolectric.Shadows.shadowOf;
import static org.robolectric.util.ReflectionHelpers.getField;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class)
public class DecoderCpuWarmupTest {
    private static void inert(String mode) {
        // Even getting the application context would throw here.
        try (DecoderCpuWarmup warmup = new DecoderCpuWarmup(null, mode)) {
            warmup.setActive(true);
            assertNull(getField(warmup, "session"));
            warmup.setActive(false);
        }
    }

    @Test
    public void missingOffAndUnknownValuesNeverTouchAndroidServices() {
        inert(null);
        inert("off");
        inert("future");
    }

    @Test
    @Config(sdk = 28)
    public void olderAndroidDoesNotLoadTheThermalListener() {
        inert("strong");
        inert("sustained");
    }

    @Test
    public void neverMoreThanThreeWorkersOrHalfTheProcessors() {
        assertEquals(1, Profile.from("light").workerCount(16));
        assertEquals(2, Profile.from("balanced").workerCount(16));
        assertEquals(3, Profile.from("strong").workerCount(16));
        assertEquals(3, Profile.from("sustained").workerCount(16));
        for (Profile profile : new Profile[]{Profile.STRONG, Profile.SUSTAINED}) {
            assertEquals(0, profile.workerCount(1));
            assertEquals(1, profile.workerCount(2));
            assertEquals(2, profile.workerCount(5));
        }
    }

    @Test
    public void fastCoresUseTheWholeBudgetAndPreemptionDoesNotExtendIt() {
        assertBurst(Profile.LIGHT, 250, 10);
        assertBurst(Profile.BALANCED, 750, 6);
        assertBurst(Profile.STRONG, 1500, 4);

        AtomicInteger calls = new AtomicInteger();
        new DecoderCpuWarmup.Burst(Profile.STRONG, () -> calls.getAndIncrement() * 5_000_000L).run();
        assertEquals("a preempted worker immediately rests", 2, calls.get());
    }

    private static void assertBurst(Profile profile, int workUs, int restMs) {
        AtomicInteger ticks = new AtomicInteger();
        new DecoderCpuWarmup.Burst(profile, () -> ticks.getAndIncrement() * 100L).run();
        assertEquals(workUs * 10 + 1, ticks.get());
        assertEquals(restMs, profile.restMs);
    }

    @Test
    public void sustainedRunsAcrossSlicesAndStopsInTheMiddleOfASlice() throws Exception {
        AtomicInteger ticks = new AtomicInteger();
        Thread worker = new Thread(new DecoderCpuWarmup.Burst(Profile.SUSTAINED, () -> {
            int tick = ticks.getAndIncrement();
            if (tick == 23) Thread.currentThread().interrupt();
            return tick * 1_000_000L;
        }));
        worker.setDaemon(true);
        worker.start();
        worker.join(2000);
        assertTrue("worker must respond to cancellation", !worker.isAlive());
        assertEquals(24, ticks.get());
    }

    @Test
    public void batteryHeatCanPauseSustainedWorkEvenWhenPlatformThermalsStayNormal() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        ScheduledThreadPoolExecutor pool;
        try (DecoderCpuWarmup warmup = new DecoderCpuWarmup(app, "sustained")) {
            BroadcastReceiver session = getField(warmup, "session");
            pool = getField(session, "pool");
            warmup.setActive(true);
            assertEquals(Profile.SUSTAINED, getField(session, "applied"));
            ScheduledFuture<?>[] tasks = getField(session, "tasks");
            ScheduledFuture<?>[] hot = tasks.clone();
            Intent battery = new Intent(Intent.ACTION_BATTERY_CHANGED);
            session.onReceive(app, battery.putExtra(BatteryManager.EXTRA_TEMPERATURE, 450));
            assertEquals(Profile.OFF, getField(session, "applied"));
            for (ScheduledFuture<?> task : hot) assertTrue(task.isCancelled());
            session.onReceive(app, battery.putExtra(BatteryManager.EXTRA_TEMPERATURE, 435));
            assertEquals(Profile.OFF, getField(session, "applied"));
            session.onReceive(app, battery.putExtra(BatteryManager.EXTRA_TEMPERATURE, 420));
            assertEquals(Profile.LIGHT, getField(session, "applied"));
            session.onReceive(app, battery.putExtra(BatteryManager.EXTRA_TEMPERATURE, 410));
            assertEquals(Profile.LIGHT, getField(session, "applied"));
            session.onReceive(app, battery.putExtra(BatteryManager.EXTRA_TEMPERATURE, 395));
            assertEquals(Profile.SUSTAINED, getField(session, "applied"));
            ScheduledFuture<?>[] resumed = tasks.clone();
            warmup.setActive(false);
            for (ScheduledFuture<?> task : resumed) assertTrue(task.isCancelled());
        }
        assertTrue(pool.awaitTermination(2, TimeUnit.SECONDS));
    }

    @Test
    public void heatAndBatterySaverLimitOnlyTheCurrentActivation() throws InterruptedException {
        Application app = RuntimeEnvironment.getApplication();
        PowerManager power = app.getSystemService(PowerManager.class);
        int receivers = shadowOf(app).getRegisteredReceivers().size();
        shadowOf(power).setIsPowerSaveMode(true);
        ScheduledThreadPoolExecutor pool;
        try (DecoderCpuWarmup warmup = new DecoderCpuWarmup(app, "strong")) {
            Object session = getField(warmup, "session");
            pool = getField(session, "pool");
            ScheduledFuture<?>[] tasks = getField(session, "tasks");
            assertEquals(0, pool.getPoolSize());
            assertEquals(receivers, shadowOf(app).getRegisteredReceivers().size());
            warmup.setActive(true);
            if (Runtime.getRuntime().availableProcessors() < 2) {
                assertEquals(0, pool.getPoolSize());
                assertEquals(receivers, shadowOf(app).getRegisteredReceivers().size());
                return;
            }
            assertEquals(receivers + 1, shadowOf(app).getRegisteredReceivers().size());
            assertEquals("saver was already on", 0, pool.getPoolSize());

            shadowOf(power).setIsPowerSaveMode(false);
            // Robolectric changes the flag without sending Android's system broadcast.
            app.sendBroadcast(new Intent(PowerManager.ACTION_POWER_SAVE_MODE_CHANGED));
            shadowOf(Looper.getMainLooper()).idle();
            assertEquals(Profile.STRONG, getField(session, "applied"));
            ScheduledFuture<?> first = tasks[0];
            warmup.setActive(true);
            assertSame("repeated activation leaves the worker alone", first, tasks[0]);

            shadowOf(power).setCurrentThermalStatus(PowerManager.THERMAL_STATUS_LIGHT);
            shadowOf(Looper.getMainLooper()).idle();
            assertTrue(first.isCancelled());
            assertEquals(Profile.LIGHT, getField(session, "applied"));
            for (int i = 1; i < tasks.length; i++) assertNull(tasks[i]);
            ScheduledFuture<?> reduced = tasks[0];
            shadowOf(power).setCurrentThermalStatus(PowerManager.THERMAL_STATUS_MODERATE);
            shadowOf(Looper.getMainLooper()).idle();
            assertTrue(reduced.isCancelled());
            assertEquals(Profile.OFF, getField(session, "applied"));

            shadowOf(power).setCurrentThermalStatus(PowerManager.THERMAL_STATUS_NONE);
            shadowOf(Looper.getMainLooper()).idle();
            assertEquals(Profile.STRONG, getField(session, "applied"));
            ScheduledFuture<?>[] resumed = tasks.clone();
            warmup.setActive(false);
            for (ScheduledFuture<?> task : resumed) assertTrue(task.isCancelled());
            assertEquals(receivers, shadowOf(app).getRegisteredReceivers().size());

            warmup.setActive(true);
            ScheduledFuture<?> last = tasks[0];
            warmup.close();
            warmup.setActive(true);
            assertTrue(last.isCancelled());
            assertEquals(receivers, shadowOf(app).getRegisteredReceivers().size());
        }
        assertTrue("closing ends every worker", pool.awaitTermination(2, TimeUnit.SECONDS));
    }
}
