package com.limelight.pin;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;

import android.app.Activity;
import android.app.Application;
import android.provider.Settings;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;

import com.limelight.R;
import com.limelight.ui.GlassPanelDrawable;
import com.limelight.ui.PinSlots;
import com.limelight.ui.StageView;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.nio.charset.StandardCharsets;

/**
 * Verifies the 8.0 glass PIN panel and slots across touch phones/tablets and Android TV row-by-row
 * quick-entry (nightjar#35).
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class, qualifiers = "w400dp-h800dp-port",
        shadows = com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class, instrumentedPackages = "com.limelight.nvstream.jni")
public class PinPadTest {
    @Before
    public void setUp() {
        Application app = RuntimeEnvironment.getApplication();
        Settings.Global.putInt(app.getContentResolver(), "boot_count", 3);
        PinLockActivity.executorForTests = Runnable::run;
    }

    @After
    public void tearDown() {
        PinLockActivity.executorForTests = null;
        PinGate.resetForTests();
        PinStore.clearForTests(RuntimeEnvironment.getApplication());
    }

    private static PinLockActivity set() {
        return Robolectric.buildActivity(PinLockActivity.class,
                PinLockActivity.forSet(RuntimeEnvironment.getApplication())).setup().get();
    }

    private static PinLockActivity verify(String pin) {
        Application app = RuntimeEnvironment.getApplication();
        PinStore store = new PinStore(app);
        store.setPin(pin.getBytes(StandardCharsets.US_ASCII));
        store.close();
        return Robolectric.buildActivity(PinLockActivity.class,
                PinLockActivity.forVerify(app)).setup().get();
    }

    private static void press(Activity screen, int keyCode) {
        screen.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, keyCode));
        screen.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, keyCode));
    }

    private static int[] bottomRowOrder() {
        return new int[] {R.id.pin_key_del, R.id.pin_key_0, R.id.pin_key_ok};
    }

    @Test
    public void thePanelIsGlassOnTheStage() {
        PinLockActivity screen = set();
        assertTrue(screen.findViewById(R.id.pin_panel).getBackground() instanceof GlassPanelDrawable);
        StageView stage = screen.findViewById(R.id.pin_stage);
        assertNotNull(stage);
    }

    @Test
    @Config(qualifiers = "w800dp-h400dp-land")
    public void elsewhereItIsAPanelInTheMiddleOfTheSameStage() {
        PinLockActivity screen = set();
        assertTrue(screen.findViewById(R.id.pin_panel).getBackground() instanceof GlassPanelDrawable);
        assertNotNull(screen.<StageView>findViewById(R.id.pin_stage));
    }

    @Test
    public void bottomRowMatchesRowQuickEntryOrderAndTouchStartsWithoutRowRing() {
        PinLockActivity screen = set();
        ViewGroup row = screen.findViewById(R.id.pin_row_3);
        int[] ids = bottomRowOrder();
        for (int i = 0; i < ids.length; i++) {
            assertSame(screen.findViewById(ids[i]), row.getChildAt(i));
        }
        assertFalse("touch phone starts without row highlight", screen.findViewById(R.id.pin_row_0).isActivated());
        assertEquals("touch phone hides remote hint", View.GONE, screen.findViewById(R.id.pin_hint).getVisibility());

        // Pressing D-pad activates the row ring and hint; tapping a key hides them again.
        press(screen, KeyEvent.KEYCODE_DPAD_DOWN);
        assertTrue(screen.findViewById(R.id.pin_row_1).isActivated());
        assertEquals(View.VISIBLE, screen.findViewById(R.id.pin_hint).getVisibility());

        screen.findViewById(R.id.pin_key_5).performClick();
        assertFalse("touch hides row highlight again", screen.findViewById(R.id.pin_row_1).isActivated());
        assertEquals(View.GONE, screen.findViewById(R.id.pin_hint).getVisibility());
        PinSlots slots = screen.findViewById(R.id.pin_dots);
        assertEquals("\u2022", ((android.widget.TextView) slots.getChildAt(0)).getText().toString());
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television")
    public void movingToBottomRowRequestsItsFullBoundsOnScreen() {
        try (var controller = Robolectric.buildActivity(PinLockActivity.class,
                PinLockActivity.forSet(RuntimeEnvironment.getApplication())).setup().visible()) {
            PinLockActivity screen = controller.get();
            View[] rows = org.robolectric.util.ReflectionHelpers.getField(screen, "rows");
            android.graphics.Rect requested = new android.graphics.Rect();
            View bottom = new View(screen) {
                @Override public boolean requestRectangleOnScreen(android.graphics.Rect rect, boolean immediate) {
                    assertFalse(immediate);
                    requested.set(rect);
                    return true;
                }
            };
            screen.addContentView(bottom, new ViewGroup.LayoutParams(240, 56));
            bottom.layout(0, 0, 240, 56);
            rows[3] = bottom;
            press(screen, KeyEvent.KEYCODE_DPAD_UP);
            org.robolectric.shadows.ShadowLooper.idleMainLooper();
            assertTrue(bottom.isActivated());
            assertEquals(new android.graphics.Rect(0, 0, 240, 56), requested);
        }
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television")
    public void tvStartsWithRowRingAndEntersPinRowByRowWithDpad() {
        PinLockActivity screen = verify("1590");
        assertTrue(screen.findViewById(R.id.pin_panel).getBackground() instanceof GlassPanelDrawable);
        assertTrue("TV starts with row 0 highlighted", screen.findViewById(R.id.pin_row_0).isActivated());
        assertFalse(screen.findViewById(R.id.pin_row_1).isActivated());
        assertEquals("TV shows remote row hint", View.VISIBLE, screen.findViewById(R.id.pin_hint).getVisibility());

        // Row 0 [1 2 3] -> Left enters 1.
        press(screen, KeyEvent.KEYCODE_DPAD_LEFT);
        // Down -> Row 1 [4 5 6] -> Center enters 5.
        press(screen, KeyEvent.KEYCODE_DPAD_DOWN);
        assertTrue(screen.findViewById(R.id.pin_row_1).isActivated());
        press(screen, KeyEvent.KEYCODE_DPAD_CENTER);
        // Down -> Row 2 [7 8 9] -> Right enters 9.
        press(screen, KeyEvent.KEYCODE_DPAD_DOWN);
        assertTrue(screen.findViewById(R.id.pin_row_2).isActivated());
        press(screen, KeyEvent.KEYCODE_DPAD_RIGHT);
        // Down -> Row 3 [Del 0 OK] -> Left deletes 9, then Up -> Row 2 Right re-enters 9.
        press(screen, KeyEvent.KEYCODE_DPAD_DOWN);
        assertTrue(screen.findViewById(R.id.pin_row_3).isActivated());
        press(screen, KeyEvent.KEYCODE_DPAD_LEFT);
        press(screen, KeyEvent.KEYCODE_DPAD_UP);
        assertTrue(screen.findViewById(R.id.pin_row_2).isActivated());
        press(screen, KeyEvent.KEYCODE_DPAD_RIGHT);
        // Down -> Row 3 [Del 0 OK] -> Center enters 0, auto-submitting the 4-digit PIN.
        press(screen, KeyEvent.KEYCODE_DPAD_DOWN);
        press(screen, KeyEvent.KEYCODE_DPAD_CENTER);

        assertTrue("matching PIN via TV row quick-entry finishes with RESULT_OK", screen.isFinishing());
        assertEquals(Activity.RESULT_OK, org.robolectric.Shadows.shadowOf(screen).getResultCode());
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television")
    public void tvRowQuickEntryWrapsConfirmsSetPinAndBackDeletesBeforeLeaving() {
        PinLockActivity screen = set();
        PinSlots slots = screen.findViewById(R.id.pin_dots);

        // Wrap Up from row 0 to row 3 [Del 0 OK], then Down back to row 0 [1 2 3].
        press(screen, KeyEvent.KEYCODE_DPAD_UP);
        assertTrue(screen.findViewById(R.id.pin_row_3).isActivated());
        press(screen, KeyEvent.KEYCODE_DPAD_DOWN);
        assertTrue(screen.findViewById(R.id.pin_row_0).isActivated());

        // Enter 1, 2, 3, then Back/B deletes 3 rather than leaving.
        press(screen, KeyEvent.KEYCODE_DPAD_LEFT);
        press(screen, KeyEvent.KEYCODE_DPAD_CENTER);
        press(screen, KeyEvent.KEYCODE_DPAD_RIGHT);
        assertEquals("\u2022", ((android.widget.TextView) slots.getChildAt(2)).getText().toString());
        press(screen, KeyEvent.KEYCODE_BUTTON_B);
        assertFalse("B with digits entered deletes instead of cancelling", screen.isFinishing());
        assertEquals("", ((android.widget.TextView) slots.getChildAt(2)).getText().toString());

        // Re-enter 3 and 0, then confirm on row 3 Right -> advances to confirmation step.
        press(screen, KeyEvent.KEYCODE_DPAD_RIGHT);
        press(screen, KeyEvent.KEYCODE_DPAD_UP); // row 3 [Del 0 OK]
        press(screen, KeyEvent.KEYCODE_DPAD_CENTER); // 0 -> "1230"
        press(screen, KeyEvent.KEYCODE_DPAD_RIGHT); // OK
        assertFalse("first entry advances to confirmation", screen.isFinishing());
        assertEquals(screen.getString(R.string.pin_title_confirm),
                ((android.widget.TextView) screen.findViewById(R.id.pin_title)).getText().toString());

        // Confirm with keyboard digits + numpad enter.
        for (int key : new int[] {KeyEvent.KEYCODE_1, KeyEvent.KEYCODE_2, KeyEvent.KEYCODE_3, KeyEvent.KEYCODE_0,
                KeyEvent.KEYCODE_NUMPAD_ENTER}) {
            press(screen, key);
        }
        assertTrue("confirmed PIN finishes with RESULT_OK", screen.isFinishing());
        assertEquals(Activity.RESULT_OK, org.robolectric.Shadows.shadowOf(screen).getResultCode());
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television")
    public void tvBackWithEmptyEntryCancelsTheScreen() {
        PinLockActivity screen = set();
        press(screen, KeyEvent.KEYCODE_BUTTON_B);
        assertTrue("B on empty PIN leaves immediately", screen.isFinishing());
        assertEquals(Activity.RESULT_CANCELED, org.robolectric.Shadows.shadowOf(screen).getResultCode());
    }

    @Test
    public void keyboardDigitsDeleteAndSubmitWorkWithoutDpad() {
        PinLockActivity screen = verify("4242");
        press(screen, KeyEvent.KEYCODE_4);
        press(screen, KeyEvent.KEYCODE_9);
        press(screen, KeyEvent.KEYCODE_DEL);
        press(screen, KeyEvent.KEYCODE_2);
        press(screen, KeyEvent.KEYCODE_4);
        press(screen, KeyEvent.KEYCODE_2);
        assertTrue("keyboard digits + Del unlock the PIN", screen.isFinishing());
        assertEquals(Activity.RESULT_OK, org.robolectric.Shadows.shadowOf(screen).getResultCode());
    }

    @Test
    public void aNewPinGrowsItsSlotsAndRingsTheNextOne() {
        PinLockActivity screen = set();
        PinSlots slots = screen.findViewById(R.id.pin_dots);
        assertEquals(4, slots.getChildCount());
        assertTrue(slots.getChildAt(0).isActivated());
        for (int i = 0; i < 5; i++) screen.type(i);
        assertEquals("one more than typed", 6, slots.getChildCount());
        assertTrue(slots.getChildAt(5).isActivated());
        assertFalse(slots.getChildAt(0).isActivated());
        assertEquals("a PIN is never text in the view tree", "", slots.shown().toString());
        for (int i = 0; i < 8; i++) screen.type(i);
        assertEquals(8, slots.getChildCount());
        View last = slots.getChildAt(7);
        assertFalse("full: no next slot", last.isActivated());
    }

    @Test
    public void digitsAreDotsOnly() {
        PinLockActivity screen = set();
        screen.type(7);
        PinSlots slots = screen.findViewById(R.id.pin_dots);
        assertEquals("\u2022", ((android.widget.TextView) slots.getChildAt(0)).getText().toString());
    }
}
