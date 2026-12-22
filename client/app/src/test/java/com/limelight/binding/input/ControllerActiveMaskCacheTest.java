/**
 * Unit tests for {@link ControllerSlotRouter} active controller mask caching across
 * sequential and concurrent controller additions, removals, and epoch transitions (M1 ABA fix).
 */
package com.limelight.binding.input;

import android.app.Activity;
import android.app.Application;

import com.limelight.binding.input.driver.AbstractController;
import com.limelight.nvstream.NvConnection;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.MoonBridge;
import com.limelight.nvstream.jni.NightjarInputJni;
import com.limelight.preferences.PreferenceConfiguration;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;

import static org.junit.Assert.*;

/**
 * Verifies {@link ControllerSlotRouter#getActiveControllerMask()} never returns a stale cached
 * mask across controller removal, epoch invalidation, or concurrent {@code assignmentsInFlight}
 * ABA transitions.
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class,
        shadows = com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class ControllerActiveMaskCacheTest {

    private static class TestConnection extends NvConnection {
        TestConnection() {
            super(null, new ComputerDetails.AddressTuple("127.0.0.1", 47989), 47984, "test",
                    new StreamConfiguration.Builder().build(), null, null);
        }

        @Override public boolean canSendInput() { return true; }

        @Override public int sendControllerArrivalEvent(byte slot, short activeMask, byte type,
                                                       int buttons, short capabilities) {
            return 0;
        }

        @Override public void sendControllerInput(short slot, short mask, int buttons, byte leftTrigger,
                                                 byte rightTrigger, short leftX, short leftY, short rightX, short rightY) {
        }
    }

    private static class TestPad extends AbstractController {
        TestPad(int id) {
            super(id, null, 0x054c, 0x0ce6);
            type = MoonBridge.LI_CTYPE_PS;
            capabilities = (short) MoonBridge.LI_CCAP_RUMBLE;
        }
        @Override public boolean start() { return true; }
        @Override public void stop() { }
        @Override public void rumble(short low, short high) { }
        @Override public void rumbleTriggers(short left, short right) { }
    }

    @Test
    public void topologyGenAdvancesOnAddRemoveAndInvalidationPreventingStaleCacheHit() {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            PreferenceConfiguration prefs = new PreferenceConfiguration();
            prefs.multiController = true;
            ControllerHandler handler = new ControllerHandler(activity.get(), new TestConnection(), null, prefs);
            TestPad pad1 = new TestPad(101);
            TestPad pad2 = new TestPad(102);
            try {
                AtomicLong topologyGen = ReflectionHelpers.getField(handler.slots, "topologyGen");
                AtomicInteger inFlight = ReflectionHelpers.getField(handler.slots, "assignmentsInFlight");

                assertEquals((short) 0, handler.getActiveControllerMask());
                long genAfterEmpty = topologyGen.get();

                // Add pad 1 -> slot 0 active (mask 0x1), topologyGen strictly increased.
                handler.deviceAdded(pad1);
                handler.reportControllerState(101, 0, 0, 0, 0, 0, 0, 0);
                assertEquals((short) 1, handler.getActiveControllerMask());
                long genAfterPad1 = topologyGen.get();
                assertTrue(genAfterPad1 > genAfterEmpty);
                assertEquals(0, inFlight.get());

                // Add pad 2 -> slots 0 and 1 active (mask 0x3).
                handler.deviceAdded(pad2);
                handler.reportControllerState(102, 0, 0, 0, 0, 0, 0, 0);
                assertEquals((short) 3, handler.getActiveControllerMask());
                long genAfterPad2 = topologyGen.get();
                assertTrue(genAfterPad2 > genAfterPad1);

                // Remove pad 2 -> assignmentsInFlight returns 0->1->0 (ABA), topologyGen bumps, mask MUST be 0x1.
                Object staleCache = ReflectionHelpers.getField(handler.slots, "activeMaskCache");
                assertNotNull(staleCache);
                handler.deviceRemoved(pad2);
                long genAfterRemove2 = topologyGen.get();
                assertEquals(0, inFlight.get());
                assertTrue("releaseControllerNumber must advance monotonic topologyGen",
                        genAfterRemove2 > genAfterPad2);
                assertEquals((short) 1, handler.getActiveControllerMask());

                // Explicit stale cache injection with old topologyGen (simulating ABA where epoch/mapVer
                // happen to be checked after assignmentsInFlight returned to 0) must be rejected!
                ReflectionHelpers.setField(handler.slots, "activeMaskCache", staleCache);
                assertEquals("Stale cache stamped with prior topologyGen must never be returned",
                        (short) 1, handler.getActiveControllerMask());

                // Remove pad 1 -> mask returns to 0.
                handler.deviceRemoved(pad1);
                assertEquals((short) 0, handler.getActiveControllerMask());
            } finally {
                handler.destroy();
            }
        }
    }

    @Test
    public void slowPathNeverPoisonsCacheWhileReleaseIsInFlight() {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            PreferenceConfiguration prefs = new PreferenceConfiguration();
            prefs.multiController = true;
            ControllerHandler handler = new ControllerHandler(activity.get(), new TestConnection(), null, prefs);
            TestPad pad = new TestPad(201);
            try {
                handler.deviceAdded(pad);
                handler.reportControllerState(201, 0, 0, 0, 0, 0, 0, 0);
                assertEquals((short) 1, handler.getActiveControllerMask());

                // Simulate an in-flight releaseControllerNumber (assignmentsInFlight == 1) and clear cache.
                AtomicInteger inFlight = ReflectionHelpers.getField(handler.slots, "assignmentsInFlight");
                ReflectionHelpers.setField(handler.slots, "activeMaskCache", null);
                inFlight.incrementAndGet();
                try {
                    assertEquals((short) 1, handler.getActiveControllerMask());
                    assertNull("getActiveControllerMask must not populate cache while mutation is in flight",
                            ReflectionHelpers.getField(handler.slots, "activeMaskCache"));
                } finally {
                    inFlight.decrementAndGet();
                }

                // Once settled, cache populates normally again.
                assertEquals((short) 1, handler.getActiveControllerMask());
                assertNotNull(ReflectionHelpers.getField(handler.slots, "activeMaskCache"));
            } finally {
                handler.destroy();
            }
        }
    }

    @Test
    public void concurrentAddRemoveStressNeverLeavesStaleActiveMask() throws Exception {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            PreferenceConfiguration prefs = new PreferenceConfiguration();
            prefs.multiController = true;
            ControllerHandler handler = new ControllerHandler(activity.get(), new TestConnection(), null, prefs);
            AtomicBoolean running = new AtomicBoolean(true);
            AtomicReference<Throwable> failure = new AtomicReference<>();
            CountDownLatch ready = new CountDownLatch(2);

            Runnable readerTask = () -> {
                ready.countDown();
                try {
                    while (running.get()) {
                        short mask = handler.getActiveControllerMask();
                        // Only slots 0 and 1 are ever used in this stress test.
                        if ((mask & ~0x3) != 0) {
                            failure.compareAndSet(null, new AssertionError("Unexpected mask bits: 0x" + Integer.toHexString(mask)));
                            return;
                        }
                    }
                } catch (Throwable t) {
                    failure.compareAndSet(null, t);
                }
            };

            Thread reader1 = new Thread(readerTask, "mask-reader-1");
            Thread reader2 = new Thread(readerTask, "mask-reader-2");
            reader1.start();
            reader2.start();
            assertTrue(ready.await(5, TimeUnit.SECONDS));

            try {
                for (int i = 0; i < 60; i++) {
                    TestPad p1 = new TestPad(300 + i * 2);
                    TestPad p2 = new TestPad(301 + i * 2);
                    handler.deviceAdded(p1);
                    handler.reportControllerState(p1.getControllerId(), 0, 0, 0, 0, 0, 0, 0);
                    assertEquals((short) 1, handler.getActiveControllerMask());

                    handler.deviceAdded(p2);
                    handler.reportControllerState(p2.getControllerId(), 0, 0, 0, 0, 0, 0, 0);
                    assertEquals((short) 3, handler.getActiveControllerMask());

                    handler.deviceRemoved(p2);
                    short expectedAfterRemove2 = NightjarInputJni.activeControllerMask(
                            handler.slotStateHandle, true, true, false, false, false);
                    assertEquals(expectedAfterRemove2, handler.getActiveControllerMask());

                    handler.deviceRemoved(p1);
                    short expectedAfterRemove1 = NightjarInputJni.activeControllerMask(
                            handler.slotStateHandle, true, true, false, false, false);
                    assertEquals(expectedAfterRemove1, handler.getActiveControllerMask());
                }
            } finally {
                running.set(false);
                reader1.join(5000);
                reader2.join(5000);
                handler.destroy();
            }
            if (failure.get() != null) {
                throw new AssertionError("Concurrent reader failed", failure.get());
            }
        }
    }
}
