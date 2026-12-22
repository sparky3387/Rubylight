/**
 * Focused regression test for Wave 7 LOW finding AAU-56 in {@link PinGate}:
 * protecting non-{@code NightjarActivity} screens (e.g. {@link HdrCalibrationActivity}, {@link MicOnlyActivity})
 * while preserving explicit exemptions.
 */
package com.limelight.pin;

import android.app.Activity;
import android.app.Application;
import android.content.Intent;
import android.view.WindowManager;

import com.limelight.Game;
import com.limelight.HdrCalibrationActivity;
import com.limelight.R;
import com.limelight.ShortcutTrampoline;
import com.limelight.binding.usb.UsbAttachedActivity;
import com.limelight.mic.MicOnlyActivity;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.Shadows;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.nio.charset.StandardCharsets;

import static org.junit.Assert.*;

/** Regression tests for AAU-56 in {@code com.limelight.pin}. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class PinLowFixesTest {
    private PinStore store;

    @After
    public void tearDown() {
        if (store != null) {
            store.setMode(PinStore.Mode.OFF);
            store.removePin();
            store.close();
            store = null;
        }
        ReflectionHelpers.setStaticField(PinGate.class, "launchingUntil", 0L);
        ReflectionHelpers.setStaticField(PinGate.class, "started", 0);
        ReflectionHelpers.setStaticField(PinGate.class, "screen", null);
        PinGate.clearCachedStoreForTests();
    }

    private static boolean isProtected(Activity activity) {
        return ReflectionHelpers.callStaticMethod(PinGate.class, "isProtectedActivity",
                ReflectionHelpers.ClassParameter.from(Activity.class, activity));
    }

    @Test
    public void aau56_pinGateProtectsNonNightjarScreensAndExemptsStreamAndTrampolines() {
        Application app = RuntimeEnvironment.getApplication();
        PinGate.clearCachedStoreForTests();
        store = PinGate.store(app);
        store.setPinForTests("1234".getBytes(StandardCharsets.US_ASCII), 1);
        store.setMode(PinStore.Mode.APP);
        store.setGraceMinutes(0);

        // Attach Robolectric activities without finishing on missing hardware/stream extras.
        Activity hdr = Robolectric.buildActivity(HdrCalibrationActivity.class).get();
        Activity mic = Robolectric.buildActivity(MicOnlyActivity.class).get();
        Activity lock = Robolectric.buildActivity(PinLockActivity.class).get();
        Activity shortcut = Robolectric.buildActivity(ShortcutTrampoline.class).get();
        Activity game = Robolectric.buildActivity(Game.class).get();
        Activity usb = Robolectric.buildActivity(UsbAttachedActivity.class).get();

        assertTrue(isProtected(hdr));
        assertTrue(isProtected(mic));
        assertTrue(isProtected(lock));
        assertFalse(isProtected(shortcut));
        assertFalse(isProtected(game));
        assertFalse(isProtected(usb));
        assertFalse(isProtected(null));

        hdr.setTheme(R.style.AppTheme);
        ReflectionHelpers.setStaticField(PinGate.class, "launchingUntil", 0L);
        ReflectionHelpers.setStaticField(PinGate.class, "started", 0);
        ReflectionHelpers.setStaticField(PinGate.class, "screen", null);
        PinGate.onStarted(hdr, store);
        assertTrue("HdrCalibrationActivity must get FLAG_SECURE when APP PIN lock is enabled",
                (hdr.getWindow().getAttributes().flags & WindowManager.LayoutParams.FLAG_SECURE) != 0);
        Intent started = Shadows.shadowOf(hdr).getNextStartedActivity();
        assertNotNull("HdrCalibrationActivity must launch PinLockActivity when locked", started);
        assertEquals(PinLockActivity.class.getName(), started.getComponent().getClassName());

        ReflectionHelpers.setStaticField(PinGate.class, "launchingUntil", 0L);
        ReflectionHelpers.setStaticField(PinGate.class, "screen", null);
        PinGate.onStarted(mic, store);
        assertTrue("MicOnlyActivity must get FLAG_SECURE when APP PIN lock is enabled",
                (mic.getWindow().getAttributes().flags & WindowManager.LayoutParams.FLAG_SECURE) != 0);
        Intent micStarted = Shadows.shadowOf(mic).getNextStartedActivity();
        assertNotNull("MicOnlyActivity must launch PinLockActivity when locked", micStarted);
        assertEquals(PinLockActivity.class.getName(), micStarted.getComponent().getClassName());
    }
}
