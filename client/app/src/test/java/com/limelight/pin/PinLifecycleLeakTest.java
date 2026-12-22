/**
 * Regression tests for AAU-32 verifying deterministic closing of {@link PinStore}
 * (including releasing {@link HandleReaper} registration) across {@link PinStore#close()},
 * {@link PinLockActivity#onDestroy()}, and {@link PinLockSettingsActivity#onDestroy()}.
 */
package com.limelight.pin;

import android.app.Application;
import android.content.Intent;
import android.provider.Settings;

import com.limelight.PcViewLifecycleTest;
import com.limelight.nvstream.jni.HandleReaper;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.nio.charset.StandardCharsets;
import java.util.Set;
import java.util.concurrent.atomic.AtomicBoolean;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 28, application = Application.class,
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class PinLifecycleLeakTest {
    private Application app;

    @Before
    public void setUp() {
        app = RuntimeEnvironment.getApplication();
        Settings.Global.putInt(app.getContentResolver(), "boot_count", 3);
        PinGate.resetForTests();
        PinStore.clearForTests(app);
    }

    @After
    public void tearDown() {
        PinGate.resetForTests();
        PinStore.clearForTests(app);
    }

    // Closing a token also drains unrelated phantom references. Their count can
    // change during this test, so follow the registration owned by this store.
    private static boolean isRegistered(PinStore store) {
        HandleReaper.Token token = ReflectionHelpers.getField(store, "reaper");
        Object ref = ReflectionHelpers.getField(token, "ref");
        Set<?> active = ReflectionHelpers.getStaticField(HandleReaper.class, "ACTIVE");
        return active.contains(ref);
    }

    private static void assertClosed(PinStore store) {
        AtomicBoolean closed = ReflectionHelpers.getField(store, "closed");
        assertTrue("PinStore must close", closed.get());
        assertFalse("PinStore must release its reaper registration", isRegistered(store));
    }

    @Test
    public void pinStoreCloseUnregistersHandleReaperTokenIdempotently() {
        PinStore store = new PinStore(app);
        assertTrue(isRegistered(store));
        store.close();
        assertClosed(store);
        store.close();
        assertClosed(store);
    }

    @Test
    public void pinLockActivityOnDestroyClosesStoreAndUnregistersReaper() {
        try (PinStore setupStore = new PinStore(app)) {
            setupStore.setPinForTests("1234".getBytes(StandardCharsets.US_ASCII), 1);
        }
        Intent intent = new Intent(app, PinLockActivity.class)
                .putExtra(PinLockActivity.EXTRA_PURPOSE, PinLockActivity.Purpose.VERIFY.name());
        try (ActivityController<PinLockActivity> controller =
                     Robolectric.buildActivity(PinLockActivity.class, intent).setup()) {
            PinLockActivity activity = controller.get();
            PinStore store = ReflectionHelpers.getField(activity, "store");
            assertTrue(isRegistered(store));
            controller.pause().stop().destroy();
            assertTrue(ReflectionHelpers.getField(activity, "destroyed"));
            assertNull(ReflectionHelpers.getField(activity, "store"));
            assertClosed(store);
        }
    }

    @Test
    public void pinLockSettingsActivityOnDestroyClosesStoreAndClearsField() {
        try (ActivityController<PinLockSettingsActivity> controller =
                     Robolectric.buildActivity(PinLockSettingsActivity.class).setup()) {
            PinLockSettingsActivity activity = controller.get();
            PinStore store = ReflectionHelpers.getField(activity, "store");
            assertTrue(isRegistered(store));
            controller.pause().stop().destroy();
            assertNull(ReflectionHelpers.getField(activity, "store"));
            assertClosed(store);
        }
    }
}
