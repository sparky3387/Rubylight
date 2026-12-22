/**
 * Unit tests for Android Esc hold hardening (nightjar#291) and Android 14+ stylus button mapping
 * and deduplication (nightjar#283).
 */
package com.limelight;

import android.app.Application;
import android.app.Dialog;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;

import com.limelight.binding.input.KeyboardTranslator;
import com.limelight.binding.input.StylusButtonMapper;
import com.limelight.binding.input.capture.InputCaptureProvider;
import com.limelight.nvstream.NvConnection;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.input.KeyboardPacket;
import com.limelight.nvstream.input.MouseButtonPacket;
import com.limelight.preferences.PreferenceConfiguration;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

import static org.junit.Assert.*;

/**
 * Verifies ungrabbed Esc consumption/forwarding, composite folio Back protection, and Android 14+
 * stylus button customization + MotionEvent/KeyEvent deduplication.
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class,
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class GameEscapeAndStylusTest {

    @Test
    public void ungrabbedEscapeIsConsumedAndForwardedWhileConnectedWithoutDialog() {
        RecordingConn conn = new RecordingConn();
        Game game = createGame(conn);
        ReflectionHelpers.setField(game, "grabbedInput", false);
        ReflectionHelpers.setField(game, "connected", true);
        ReflectionHelpers.setField(game, "streamMenu", null);

        KeyEvent down = new KeyEvent(0, 10, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_ESCAPE, 0, 0, -1, 0, 0, InputDevice.SOURCE_KEYBOARD);
        KeyEvent repeat = new KeyEvent(0, 20, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_ESCAPE, 1, 0, -1, 0, 0, InputDevice.SOURCE_KEYBOARD);
        KeyEvent up = new KeyEvent(0, 30, KeyEvent.ACTION_UP, KeyEvent.KEYCODE_ESCAPE, 0, 0, -1, 0, 0, InputDevice.SOURCE_KEYBOARD);

        assertTrue("Esc down must be consumed even if pointer capture dropped", game.handleKeyDown(down));
        assertTrue("Esc repeat must be swallowed", game.handleKeyDown(repeat));
        assertTrue("Esc up must be consumed", game.handleKeyUp(up));
        assertFalse("Esc hold must not exit the Activity", game.isFinishing());

        short vkEsc = KeyboardTranslator.translateKeyCode(KeyEvent.KEYCODE_ESCAPE);
        assertEquals(Arrays.asList(vkEsc + ":down", vkEsc + ":up"), conn.keys);
    }

    @Test
    public void ungrabbedEscapePassesThroughWhenStreamMenuDialogIsOpen() {
        RecordingConn conn = new RecordingConn();
        Game game = createGame(conn);
        ReflectionHelpers.setField(game, "grabbedInput", false);
        ReflectionHelpers.setField(game, "connected", true);
        ReflectionHelpers.setField(game, "streamMenu", new Dialog(game));

        KeyEvent down = new KeyEvent(0, 10, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_ESCAPE, 0, 0, -1, 0, 0, InputDevice.SOURCE_KEYBOARD);
        KeyEvent up = new KeyEvent(0, 20, KeyEvent.ACTION_UP, KeyEvent.KEYCODE_ESCAPE, 0, 0, -1, 0, 0, InputDevice.SOURCE_KEYBOARD);

        assertFalse("Esc must pass through while a dialog/Control Center is open", game.handleKeyDown(down));
        assertFalse(game.handleKeyUp(up));
        assertTrue(conn.keys.isEmpty());
    }

    @Test
    public void compositeKeyboardMouseFolioBackIsNotMisclassifiedAsMouseRightClick() {
        RecordingConn conn = new RecordingConn();
        Game game = createGame(conn);
        int composite = InputDevice.SOURCE_KEYBOARD | InputDevice.SOURCE_MOUSE;
        KeyEvent down = new KeyEvent(0, 10, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_BACK, 0, 0, -1, 0, 0, composite);
        KeyEvent up = new KeyEvent(0, 20, KeyEvent.ACTION_UP, KeyEvent.KEYCODE_BACK, 0, 0, -1, 0, 0, composite);

        game.handleKeyDown(down);
        game.handleKeyUp(up);
        assertTrue("Composite keyboard+mouse Back must not send mouse right-click", conn.mouseButtons.isEmpty());
    }

    @Test
    public void stylusButtonMapperHandlesDefaultsCustomMappingsDeduplicationAndRelease() {
        List<String> events = new ArrayList<>();
        StylusButtonMapper mapper = new StylusButtonMapper(new StylusButtonMapper.Dispatcher() {
            @Override public void sendMouseButton(byte button, boolean down) {
                events.add("mouse:" + button + ":" + (down ? "down" : "up"));
            }
            @Override public void sendKey(int keyCode, boolean down) {
                events.add("key:" + keyCode + ":" + (down ? "down" : "up"));
            }
            @Override public void sendShortcut(int... keyCodes) {
                events.add("shortcut:" + Arrays.toString(keyCodes));
            }
            @Override public void openControlCenter() {
                events.add("control_center");
            }
        });

        // All four Android 14+ stylus keycodes resolve cleanly.
        assertEquals(StylusButtonMapper.Button.PRIMARY, StylusButtonMapper.Button.fromKeyCode(308));
        assertEquals(StylusButtonMapper.Button.SECONDARY, StylusButtonMapper.Button.fromKeyCode(309));
        assertEquals(StylusButtonMapper.Button.TERTIARY, StylusButtonMapper.Button.fromKeyCode(310));
        assertEquals(StylusButtonMapper.Button.TAIL, StylusButtonMapper.Button.fromKeyCode(311));
        assertNull(StylusButtonMapper.Button.fromKeyCode(KeyEvent.KEYCODE_A));

        // Dual MotionEvent + KeyEvent delivery for PRIMARY barrel button must not double-fire.
        mapper.onMotionButton(StylusButtonMapper.Button.PRIMARY, true, StylusButtonMapper.VALUE_DEFAULT);
        mapper.onKeyButton(StylusButtonMapper.Button.PRIMARY, true, StylusButtonMapper.VALUE_DEFAULT);
        mapper.onKeyButton(StylusButtonMapper.Button.PRIMARY, false, StylusButtonMapper.VALUE_DEFAULT);
        mapper.onMotionButton(StylusButtonMapper.Button.PRIMARY, false, StylusButtonMapper.VALUE_DEFAULT);
        assertEquals(Arrays.asList(
                "mouse:" + MouseButtonPacket.BUTTON_RIGHT + ":down",
                "mouse:" + MouseButtonPacket.BUTTON_RIGHT + ":up"), events);
        events.clear();

        // Native pen path with default mapping suppresses duplicate KEYCODE_STYLUS_BUTTON_PRIMARY mouse clicks.
        mapper.noteNativePenMotionButton(StylusButtonMapper.Button.PRIMARY, true);
        mapper.onKeyButton(StylusButtonMapper.Button.PRIMARY, true, StylusButtonMapper.VALUE_DEFAULT);
        mapper.onKeyButton(StylusButtonMapper.Button.PRIMARY, false, StylusButtonMapper.VALUE_DEFAULT);
        mapper.noteNativePenMotionButton(StylusButtonMapper.Button.PRIMARY, false);
        assertTrue("Native pen button must not also synthesize a mouse right-click", events.isEmpty());

        // Custom Undo chord, holdable Shift modifier, and Control Center action.
        mapper.onKeyButton(StylusButtonMapper.Button.PRIMARY, true, StylusButtonMapper.VALUE_KEY_CTRL_Z);
        mapper.onKeyButton(StylusButtonMapper.Button.PRIMARY, false, StylusButtonMapper.VALUE_KEY_CTRL_Z);
        mapper.onKeyButton(StylusButtonMapper.Button.SECONDARY, true, StylusButtonMapper.VALUE_KEY_SHIFT);
        mapper.onKeyButton(StylusButtonMapper.Button.TAIL, true, StylusButtonMapper.VALUE_CONTROL_CENTER);
        mapper.onKeyButton(StylusButtonMapper.Button.TAIL, false, StylusButtonMapper.VALUE_CONTROL_CENTER);
        mapper.releaseAll();

        assertEquals(Arrays.asList(
                "shortcut:[" + KeyEvent.KEYCODE_CTRL_LEFT + ", " + KeyEvent.KEYCODE_Z + "]",
                "key:" + KeyEvent.KEYCODE_SHIFT_LEFT + ":down",
                "control_center",
                "key:" + KeyEvent.KEYCODE_SHIFT_LEFT + ":up"), events);
    }

    @Test
    public void gameKeyboardInputInterceptsStylusKeycodes308To311() {
        RecordingConn conn = new RecordingConn();
        Game game = createGame(conn);
        PreferenceConfiguration prefs = ReflectionHelpers.getField(game, "prefConfig");
        prefs.stylusButtonPrimary = StylusButtonMapper.VALUE_MOUSE_RIGHT;
        prefs.stylusButtonSecondary = StylusButtonMapper.VALUE_KEY_SPACE;
        prefs.stylusButtonTertiary = StylusButtonMapper.VALUE_DEFAULT; // Mouse Back (X1)
        prefs.stylusButtonTail = StylusButtonMapper.VALUE_MOUSE_X2;

        // Primary (308) with repeat swallowed
        assertTrue(game.handleKeyDown(stylusKey(308, KeyEvent.ACTION_DOWN, 0)));
        assertTrue(game.handleKeyDown(stylusKey(308, KeyEvent.ACTION_DOWN, 1)));
        assertTrue(game.handleKeyUp(stylusKey(308, KeyEvent.ACTION_UP, 0)));

        // Secondary (309) hold Space
        assertTrue(game.handleKeyDown(stylusKey(309, KeyEvent.ACTION_DOWN, 0)));
        assertTrue(game.handleKeyUp(stylusKey(309, KeyEvent.ACTION_UP, 0)));

        // Tertiary (310) default -> X1, Tail (311) -> X2
        assertTrue(game.handleKeyDown(stylusKey(310, KeyEvent.ACTION_DOWN, 0)));
        assertTrue(game.handleKeyUp(stylusKey(310, KeyEvent.ACTION_UP, 0)));
        assertTrue(game.handleKeyDown(stylusKey(311, KeyEvent.ACTION_DOWN, 0)));
        assertTrue(game.handleKeyUp(stylusKey(311, KeyEvent.ACTION_UP, 0)));

        assertEquals(Arrays.asList(
                MouseButtonPacket.BUTTON_RIGHT + ":down",
                MouseButtonPacket.BUTTON_RIGHT + ":up",
                MouseButtonPacket.BUTTON_X1 + ":down",
                MouseButtonPacket.BUTTON_X1 + ":up",
                MouseButtonPacket.BUTTON_X2 + ":down",
                MouseButtonPacket.BUTTON_X2 + ":up"), conn.mouseButtons);
        short vkSpace = KeyboardTranslator.translateKeyCode(KeyEvent.KEYCODE_SPACE);
        assertEquals(Arrays.asList(vkSpace + ":down", vkSpace + ":up"), conn.keys);
    }

    @Test
    public void stylusKeyUpClearsHeldStateEvenWhenMenuOpensCaptureDropsOrDisconnected() {
        RecordingConn conn = new RecordingConn();
        Game game = createGame(conn);
        PreferenceConfiguration prefs = ReflectionHelpers.getField(game, "prefConfig");
        prefs.stylusButtonPrimary = StylusButtonMapper.VALUE_MOUSE_RIGHT;
        prefs.stylusButtonSecondary = StylusButtonMapper.VALUE_KEY_SHIFT;

        // Press primary -> streamMenu opens before key up -> key up must still clear keyHeld[] & release button.
        assertTrue(game.handleKeyDown(stylusKey(308, KeyEvent.ACTION_DOWN, 0)));
        assertTrue(game.stylusButtons.hasHeldMouseButton());
        ReflectionHelpers.setField(game, "streamMenu", new Dialog(game));
        assertFalse(game.handleKeyUp(stylusKey(308, KeyEvent.ACTION_UP, 0)));
        assertFalse("Mouse button must be released even if streamMenu is open on key up",
                game.stylusButtons.hasHeldMouseButton());
        ReflectionHelpers.setField(game, "streamMenu", null);

        // Next press of primary must fire again (proving keyHeld[] was not left stuck true).
        conn.mouseButtons.clear();
        assertTrue(game.handleKeyDown(stylusKey(308, KeyEvent.ACTION_DOWN, 0)));
        assertTrue(game.handleKeyUp(stylusKey(308, KeyEvent.ACTION_UP, 0)));
        assertEquals(Arrays.asList(
                MouseButtonPacket.BUTTON_RIGHT + ":down",
                MouseButtonPacket.BUTTON_RIGHT + ":up"), conn.mouseButtons);

        // Press secondary -> grab drops & stream disconnects before key up -> key up must clear keyHeld[].
        assertTrue(game.handleKeyDown(stylusKey(309, KeyEvent.ACTION_DOWN, 0)));
        ReflectionHelpers.setField(game, "grabbedInput", false);
        ReflectionHelpers.setField(game, "connected", false);
        assertFalse(game.handleKeyUp(stylusKey(309, KeyEvent.ACTION_UP, 0)));

        // Reconnect and re-grab: pressing secondary again must send KEY_DOWN cleanly.
        conn.keys.clear();
        ReflectionHelpers.setField(game, "grabbedInput", true);
        ReflectionHelpers.setField(game, "connected", true);
        assertTrue(game.handleKeyDown(stylusKey(309, KeyEvent.ACTION_DOWN, 0)));
        assertTrue(game.handleKeyUp(stylusKey(309, KeyEvent.ACTION_UP, 0)));
        short vkShift = KeyboardTranslator.translateKeyCode(KeyEvent.KEYCODE_SHIFT_LEFT);
        assertEquals(Arrays.asList(vkShift + ":down", vkShift + ":up"), conn.keys);
    }

    @Test
    public void stylusReleaseAndLifecycleClearCustomPressedKeysEvenWhenCannotSendInput() {
        RecordingConn conn = new RecordingConn();
        Game game = createGame(conn);
        PreferenceConfiguration prefs = ReflectionHelpers.getField(game, "prefConfig");
        prefs.stylusButtonSecondary = StylusButtonMapper.VALUE_KEY_SHIFT;
        prefs.stylusButtonPrimary = StylusButtonMapper.VALUE_MOUSE_RIGHT;

        // Hold Shift via stylus button, then lose input permission before releasing.
        assertTrue(game.handleKeyDown(stylusKey(309, KeyEvent.ACTION_DOWN, 0)));
        java.util.Map<Short, Integer> customPressed = ReflectionHelpers.getField(game.keyboardInput, "customPressedKeys");
        assertEquals(1, customPressed.size());

        conn.allowInput = false;
        game.keyboardInput.releaseKeyboardInput();
        assertTrue("customPressedKeys must be cleared even when !conn.canSendInput()", customPressed.isEmpty());

        // Also verify sendCustomKey(..., false) directly removes keys when !conn.canSendInput().
        conn.allowInput = true;
        game.keyboardInput.sendCustomKey(KeyEvent.KEYCODE_CTRL_LEFT, true);
        assertEquals(1, customPressed.size());
        conn.allowInput = false;
        game.keyboardInput.sendCustomKey(KeyEvent.KEYCODE_CTRL_LEFT, false);
        assertTrue("sendCustomKey(false) must remove key even when !conn.canSendInput()", customPressed.isEmpty());

        // Verify GameLifecycle.onPause() and GameConnection.stopConnection() release held stylus buttons.
        conn.allowInput = true;
        conn.mouseButtons.clear();
        assertTrue(game.handleKeyDown(stylusKey(308, KeyEvent.ACTION_DOWN, 0)));
        assertTrue(game.stylusButtons.hasHeldMouseButton());
        GameLifecycle lifecycle = ReflectionHelpers.getField(game, "lifecycle");
        lifecycle.onPause();
        assertFalse("onPause must release held stylus buttons", game.stylusButtons.hasHeldMouseButton());
        assertEquals(Arrays.asList(
                MouseButtonPacket.BUTTON_RIGHT + ":down",
                MouseButtonPacket.BUTTON_RIGHT + ":up"), conn.mouseButtons);

        conn.mouseButtons.clear();
        ReflectionHelpers.setField(game, "connected", false);
        ReflectionHelpers.setField(game, "connecting", false);
        game.stylusButtons.onKeyButton(StylusButtonMapper.Button.PRIMARY, true, StylusButtonMapper.VALUE_MOUSE_RIGHT);
        assertTrue(game.stylusButtons.hasHeldMouseButton());
        ReflectionHelpers.setField(game, "tombstonePrefs", game.getSharedPreferences("tombstone_test", 0));
        game.streamConnection.stopConnection();
        assertFalse("stopConnection must release held stylus buttons", game.stylusButtons.hasHeldMouseButton());
        assertEquals(Arrays.asList(
                MouseButtonPacket.BUTTON_RIGHT + ":down",
                MouseButtonPacket.BUTTON_RIGHT + ":up"), conn.mouseButtons);
    }

    @Test
    public void stylusButtonTertiaryAndEraserToolRouteThroughStylusMapper() {
        RecordingConn conn = new RecordingConn();
        conn.penSupported = true;
        Game game = createGame(conn);
        game.inputCaptureProvider.enableCapture();
        com.limelight.ui.StreamView streamView = new com.limelight.ui.StreamView(game);
        streamView.layout(0, 0, 1000, 500);
        ReflectionHelpers.setField(game, "streamView", streamView);
        PreferenceConfiguration prefs = ReflectionHelpers.getField(game, "prefConfig");
        prefs.stylusButtonTertiary = StylusButtonMapper.VALUE_KEY_SPACE;
        prefs.stylusButtonTail = StylusButtonMapper.VALUE_DEFAULT;

        GameMouseInput mouse = new GameMouseInput(game);
        MotionEvent press = stylusMotion(MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.TOOL_TYPE_STYLUS, MotionEvent.BUTTON_TERTIARY);
        MotionEvent release = stylusMotion(MotionEvent.ACTION_BUTTON_RELEASE, MotionEvent.TOOL_TYPE_STYLUS, 0);
        try {
            mouse.handleMouseOrStylusEvent(streamView, press, InputDevice.SOURCE_STYLUS, null);
            mouse.handleMouseOrStylusEvent(streamView, release, InputDevice.SOURCE_STYLUS, null);
        } finally {
            press.recycle();
            release.recycle();
        }
        short vkSpace = KeyboardTranslator.translateKeyCode(KeyEvent.KEYCODE_SPACE);
        assertEquals("Native pen path must route BUTTON_TERTIARY to configured TERTIARY action",
                Arrays.asList(vkSpace + ":down", vkSpace + ":up"), conn.keys);
        assertTrue("BUTTON_TERTIARY on stylus must not fire mouse middle click", conn.mouseButtons.isEmpty());

        // Mouse fallback path: BUTTON_TERTIARY still routes through TERTIARY mapping instead of mouse middle click.
        conn.penSupported = false;
        conn.keys.clear();
        conn.mouseButtons.clear();
        press = stylusMotion(MotionEvent.ACTION_HOVER_MOVE, MotionEvent.TOOL_TYPE_STYLUS, MotionEvent.BUTTON_TERTIARY);
        release = stylusMotion(MotionEvent.ACTION_HOVER_MOVE, MotionEvent.TOOL_TYPE_STYLUS, 0);
        try {
            mouse.handleMouseOrStylusEvent(streamView, press, InputDevice.SOURCE_STYLUS, null);
            mouse.handleMouseOrStylusEvent(streamView, release, InputDevice.SOURCE_STYLUS, null);
        } finally {
            press.recycle();
            release.recycle();
        }
        assertEquals(Arrays.asList(vkSpace + ":down", vkSpace + ":up"), conn.keys);
        assertTrue(conn.mouseButtons.isEmpty());

        // Eraser tip with default Tail mapping sends native pen eraser packets on pen-capable hosts.
        conn.penSupported = true;
        conn.penEvents.clear();
        conn.keys.clear();
        MotionEvent eraserDown = stylusMotion(MotionEvent.ACTION_DOWN, MotionEvent.TOOL_TYPE_ERASER, 0);
        MotionEvent eraserUp = stylusMotion(MotionEvent.ACTION_UP, MotionEvent.TOOL_TYPE_ERASER, 0);
        try {
            mouse.handleMouseOrStylusEvent(streamView, eraserDown, InputDevice.SOURCE_STYLUS, null);
            mouse.handleMouseOrStylusEvent(streamView, eraserUp, InputDevice.SOURCE_STYLUS, null);
        } finally {
            eraserDown.recycle();
            eraserUp.recycle();
        }
        assertEquals(2, conn.penEvents.size());
        assertTrue(conn.keys.isEmpty());

        // Eraser tip with custom Tail mapping skips native pen draw and executes the mapped Tail action.
        prefs.stylusButtonTail = StylusButtonMapper.VALUE_KEY_SHIFT;
        conn.penEvents.clear();
        conn.keys.clear();
        eraserDown = stylusMotion(MotionEvent.ACTION_DOWN, MotionEvent.TOOL_TYPE_ERASER, 0);
        eraserUp = stylusMotion(MotionEvent.ACTION_UP, MotionEvent.TOOL_TYPE_ERASER, 0);
        try {
            mouse.handleMouseOrStylusEvent(streamView, eraserDown, InputDevice.SOURCE_STYLUS, null);
            mouse.handleMouseOrStylusEvent(streamView, eraserUp, InputDevice.SOURCE_STYLUS, null);
        } finally {
            eraserDown.recycle();
            eraserUp.recycle();
        }
        assertTrue("Custom tail mapping must not inject native pen erase strokes", conn.penEvents.isEmpty());
        short vkShift = KeyboardTranslator.translateKeyCode(KeyEvent.KEYCODE_SHIFT_LEFT);
        assertEquals(Arrays.asList(vkShift + ":down", vkShift + ":up"), conn.keys);

        // Interleaved stylus BUTTON_TERTIARY press followed by a mouse event with buttonState == 0
        // must release the stylus action without emitting a spurious mouse middle-click up.
        conn.keys.clear();
        conn.mouseButtons.clear();
        MotionEvent stylusDown = stylusMotion(MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.TOOL_TYPE_STYLUS, MotionEvent.BUTTON_TERTIARY);
        MotionEvent mouseMove = mouseMotion(MotionEvent.ACTION_HOVER_MOVE, 0);
        try {
            mouse.handleMouseOrStylusEvent(streamView, stylusDown, InputDevice.SOURCE_STYLUS, null);
            mouse.handleMouseOrStylusEvent(streamView, mouseMove, InputDevice.SOURCE_MOUSE, null);
        } finally {
            stylusDown.recycle();
            mouseMove.recycle();
        }
        assertEquals(Arrays.asList(vkSpace + ":down", vkSpace + ":up"), conn.keys);
        assertTrue("Interleaved mouse move must not emit spurious middle-button up", conn.mouseButtons.isEmpty());

        // Interleaved mouse BUTTON_TERTIARY press followed by a stylus event with buttonState == 0
        // must release mouse middle-click cleanly instead of leaving it stuck down.
        conn.keys.clear();
        conn.mouseButtons.clear();
        MotionEvent mouseDown = mouseMotion(MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.BUTTON_TERTIARY);
        MotionEvent stylusMove = stylusMotion(MotionEvent.ACTION_HOVER_MOVE, MotionEvent.TOOL_TYPE_STYLUS, 0);
        try {
            mouse.handleMouseOrStylusEvent(streamView, mouseDown, InputDevice.SOURCE_MOUSE, null);
            mouse.handleMouseOrStylusEvent(streamView, stylusMove, InputDevice.SOURCE_STYLUS, null);
        } finally {
            mouseDown.recycle();
            stylusMove.recycle();
        }
        assertEquals(Arrays.asList(
                MouseButtonPacket.BUTTON_MIDDLE + ":down",
                MouseButtonPacket.BUTTON_MIDDLE + ":up"), conn.mouseButtons);
        assertTrue("Mouse middle-button release must not trigger stylus tertiary mapping", conn.keys.isEmpty());
    }

    @Test
    public void cancelNativePenSendsCancelAllOnFocusLossAndUngrabWithoutDuplicates() {
        RecordingConn conn = new RecordingConn();
        conn.penSupported = true;
        Game game = createGame(conn);
        game.inputCaptureProvider.enableCapture();
        com.limelight.ui.StreamView streamView = new com.limelight.ui.StreamView(game);
        streamView.layout(0, 0, 1000, 500);
        ReflectionHelpers.setField(game, "streamView", streamView);

        GameMouseInput mouse = ReflectionHelpers.getField(game.touchInput, "mouseInput");
        String expectedCancel = com.limelight.nvstream.jni.MoonBridge.LI_TOUCH_EVENT_CANCEL_ALL
                + ":" + com.limelight.nvstream.jni.MoonBridge.LI_TOOL_TYPE_UNKNOWN + ":0";

        // 1. Active native pen contact followed by window focus loss sends LI_TOUCH_EVENT_CANCEL_ALL once.
        MotionEvent down = stylusMotion(MotionEvent.ACTION_DOWN, MotionEvent.TOOL_TYPE_STYLUS, 0);
        try {
            mouse.handleMouseOrStylusEvent(streamView, down, InputDevice.SOURCE_STYLUS, null);
        } finally {
            down.recycle();
        }
        assertEquals(1, conn.penEvents.size());
        conn.penEvents.clear();

        GameLifecycle lifecycle = ReflectionHelpers.getField(game, "lifecycle");
        lifecycle.onWindowFocusChanged(false);
        assertEquals("Focus loss must send LI_TOUCH_EVENT_CANCEL_ALL once for active native pen",
                Arrays.asList(expectedCancel), conn.penEvents);

        // Calling cancelNativePen again while inactive must not emit duplicate cancel packets.
        conn.penEvents.clear();
        mouse.cancelNativePen();
        assertTrue("Inactive pen must not emit duplicate LI_TOUCH_EVENT_CANCEL_ALL", conn.penEvents.isEmpty());

        // 2. Active native pen hover followed by ungrabbing input sends LI_TOUCH_EVENT_CANCEL_ALL once.
        MotionEvent hover = stylusMotion(MotionEvent.ACTION_HOVER_MOVE, MotionEvent.TOOL_TYPE_STYLUS, 0);
        try {
            mouse.handleMouseOrStylusEvent(streamView, hover, InputDevice.SOURCE_STYLUS, null);
        } finally {
            hover.recycle();
        }
        assertEquals(1, conn.penEvents.size());
        conn.penEvents.clear();

        game.touchInput.setInputGrabState(false);
        assertEquals("Input ungrab must send LI_TOUCH_EVENT_CANCEL_ALL for active native pen hover",
                Arrays.asList(expectedCancel), conn.penEvents);
    }

    private static MotionEvent mouseMotion(int action, int buttonState) {
        MotionEvent.PointerProperties[] props = {new MotionEvent.PointerProperties()};
        props[0].id = 0;
        props[0].toolType = MotionEvent.TOOL_TYPE_MOUSE;
        MotionEvent.PointerCoords[] coords = {new MotionEvent.PointerCoords()};
        coords[0].x = 250f;
        coords[0].y = 125f;
        return MotionEvent.obtain(1000, 1000, action, 1, props, coords,
                0, buttonState, 1, 1, 0, 0, InputDevice.SOURCE_MOUSE, 0);
    }

    private static MotionEvent stylusMotion(int action, int toolType, int buttonState) {
        MotionEvent.PointerProperties[] props = {new MotionEvent.PointerProperties()};
        props[0].id = 0;
        props[0].toolType = toolType;
        MotionEvent.PointerCoords[] coords = {new MotionEvent.PointerCoords()};
        coords[0].x = 250f;
        coords[0].y = 125f;
        coords[0].pressure = 0.5f;
        return MotionEvent.obtain(1000, 1000, action, 1, props, coords,
                0, buttonState, 1, 1, 0, 0, InputDevice.SOURCE_STYLUS, 0);
    }

    private static KeyEvent stylusKey(int keyCode, int action, int repeat) {
        return new KeyEvent(0, 10, action, keyCode, repeat, 0, -1, 0, 0, InputDevice.SOURCE_STYLUS);
    }

    private static Game createGame(RecordingConn connection) {
        Game game = Robolectric.buildActivity(Game.class).get();
        ReflectionHelpers.setField(game, "conn", connection);
        ReflectionHelpers.setField(game, "prefConfig", new PreferenceConfiguration());
        ReflectionHelpers.setField(game, "keyboardTranslator", new KeyboardTranslator());
        ReflectionHelpers.setField(game, "inputCaptureProvider", new InputCaptureProvider() {});
        ReflectionHelpers.setField(game, "grabbedInput", true);
        ReflectionHelpers.setField(game, "connected", true);
        return game;
    }

    private static final class RecordingConn extends NvConnection {
        final List<String> keys = new ArrayList<>();
        final List<String> mouseButtons = new ArrayList<>();
        final List<String> penEvents = new ArrayList<>();
        boolean allowInput = true;
        boolean penSupported = false;

        RecordingConn() {
            super(null, new ComputerDetails.AddressTuple("127.0.0.1", 47989), 47984, "test",
                    new StreamConfiguration.Builder().build(), null, null);
        }

        @Override public boolean canSendInput() { return allowInput; }

        @Override public void sendKeyboardInput(short keyMap, byte keyDirection, byte modifier, byte flags) {
            keys.add(keyMap + ":" + (keyDirection == KeyboardPacket.KEY_DOWN ? "down" : "up"));
        }

        @Override public void sendMouseButtonDown(byte button) {
            mouseButtons.add(button + ":down");
        }

        @Override public void sendMouseButtonUp(byte button) {
            mouseButtons.add(button + ":up");
        }

        @Override public void sendMousePosition(short x, short y, short referenceWidth, short referenceHeight) {}

        @Override public int sendPenEvent(byte eventType, byte toolType, byte penButtons, float x, float y,
                                          float pressureOrDistance, float contactAreaMajor, float contactAreaMinor,
                                          short rotation, byte tilt) {
            if (!penSupported) {
                return com.limelight.nvstream.jni.MoonBridge.LI_ERR_UNSUPPORTED;
            }
            penEvents.add(eventType + ":" + toolType + ":" + penButtons);
            return 0;
        }
    }
}
