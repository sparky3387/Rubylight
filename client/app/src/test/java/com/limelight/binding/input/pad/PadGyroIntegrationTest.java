/** Exercises the modern controller, real button contacts, gyro registrations and editor together. */
package com.limelight.binding.input.pad;

import android.app.Activity;
import android.app.Application;
import android.content.Context;
import android.hardware.Sensor;
import android.hardware.SensorEvent;
import android.hardware.SensorEventListener;
import android.hardware.SensorManager;
import android.os.SystemClock;
import android.view.MotionEvent;
import android.view.View;

import androidx.appcompat.app.AlertDialog;

import com.limelight.R;
import com.limelight.binding.input.ControllerHandler;
import com.limelight.binding.input.LayoutGamepad;
import com.limelight.binding.input.TouchLayout;
import com.limelight.nvstream.NvConnection;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.MoonBridge;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowLooper;
import org.robolectric.shadows.ShadowSensor;
import org.robolectric.shadows.ShadowSensorManager;
import org.robolectric.shadows.ShadowToast;
import org.robolectric.util.ReflectionHelpers;

import java.util.Arrays;
import java.util.concurrent.TimeUnit;

import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 30, application = Application.class, qualifiers = "w800dp-h360dp-land-xhdpi",
        shadows = com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class PadGyroIntegrationTest extends ModernControllerHarness {
    private ControllerHandler handler;
    private ModernController pad;
    private ShadowSensorManager sensors;
    private boolean playing = true, controllerAllowed = true;

    @Before public void connect() {
        Activity activity = (Activity) frame.getContext();
        shadowOf(activity.getApplication()).declareComponentUnbindable(
                new android.content.ComponentName("com.nvidia.blakepairing", "com.nvidia.blakepairing.AccessoryService"));
        sensors = shadowOf((SensorManager) activity.getSystemService(Context.SENSOR_SERVICE));
        sensors.addSensor(ShadowSensor.newInstance(Sensor.TYPE_GYROSCOPE));
        NvConnection connection = new NvConnection(null, new ComputerDetails.AddressTuple("127.0.0.1", 47989),
                47984, "test", new StreamConfiguration.Builder().build(), null, null) {
            @Override public boolean canSendControllerInput() { return controllerAllowed; }
        };
        handler = new ControllerHandler(activity, connection, null, prefs);
        pad = controller(GAME);
        pad.setPointerSink(pointerSink);
        pad.setGyroInput(handler, () -> playing);
    }

    @After public void disconnect() {
        if (pad != null) pad.destroy();
        if (handler != null) handler.destroy();
    }

    private SensorEventListener listener() {
        return ReflectionHelpers.getField(pad.customOverlay().gyro, "listener");
    }

    private void save(boolean stick, PadGyroConfig config) {
        PadLayout layout = new PadLayout();
        PadTouchZone zone = new PadTouchZone();
        zone.kind = stick ? PadTouchZone.Kind.LOOK_STICK : PadTouchZone.Kind.LOOK_MOUSE;
        zone.gyro = config;
        zone.tapAction = PadTouchZone.TapAction.LEFT_CLICK;
        layout.addTouchZone(zone);
        for (String id : Arrays.asList("a", "b", "c")) {
            PadCustomButton button = PadCustomButton.key(id, 65, id, .2f, .2f);
            button.toggle = true;
            layout.addCustomButton(button);
        }
        pad.save(layout, false);
        settle();
    }

    private static void press(View button, int action) {
        long now = SystemClock.uptimeMillis();
        MotionEvent event = MotionEvent.obtain(now, now, action, 10, 10, 0);
        button.dispatchTouchEvent(event);
        event.recycle();
    }

    private void post(SensorEventListener listener, float y) {
        SensorEvent e = ShadowSensorManager.createSensorEvent(3);
        e.timestamp = SystemClock.elapsedRealtimeNanos();
        int rotation = frame.getDisplay().getRotation();
        e.values[rotation % 2 == 0 ? 1 : 0] = rotation < 2 ? y : -y;
        listener.onSensorChanged(e);
        Arrays.fill(e.values, Float.NaN);
    }

    private void turn() {
        SensorEventListener active = listener();
        assertTrue(sensors.hasListener(active));
        post(active, -1);
        ShadowLooper.idleMainLooper(10, TimeUnit.MILLISECONDS);
        post(active, -1);
        ShadowLooper.idleMainLooper();
    }

    @Test public void buttonHoldsCoexistWithBothAimSlotsAndNeverFollowAToggle() {
        save(false, null);
        assertNull(pad.customOverlay().gyro);
        save(false, PadGyroConfig.always().hold(Arrays.asList("a", "b")));
        PadCustomOverlay overlay = pad.customOverlay();
        View a = overlay.buttonViews().get(0), b = overlay.buttonViews().get(1);
        press(overlay.buttonViews().get(2), MotionEvent.ACTION_DOWN);
        assertNull(listener());
        press(a, MotionEvent.ACTION_DOWN);
        SensorEventListener first = listener();
        press(b, MotionEvent.ACTION_DOWN);
        press(a, MotionEvent.ACTION_UP);
        assertSame(first, listener());
        assertTrue(overlay.aimForwarder().begin(42, 0, 0));
        assertTrue(overlay.aimForwarder().begin(43, 0, 0));
        turn();
        assertEquals(2, overlay.aimForwarder().activeCount());
        assertEquals(10, pointerMoves.get(0)[0]);
        press(b, MotionEvent.ACTION_CANCEL);
        assertNull(listener());
        assertFalse(sensors.hasListener(first));
        press(a, MotionEvent.ACTION_DOWN);
        post(first, -1);
        post(first, -1);
        ShadowLooper.idleMainLooper();
        assertEquals(1, pointerMoves.size());
        playing = false;
        post(listener(), -1);
        ShadowLooper.idleMainLooper();
        assertNull(listener());
        playing = true;
        pad.refreshGyro();
        assertNull(listener());
        assertTrue(pointerButtons.isEmpty());
    }

    @Test public void lateSamplesCannotMoveOrHoldTheStick() {
        save(true, PadGyroConfig.always());
        turn();
        SensorEvent event = ShadowSensorManager.createSensorEvent(3);
        event.timestamp = SystemClock.elapsedRealtimeNanos() - 150_000_000L;
        event.values[0] = 2;
        listener().onSensorChanged(event);
        ShadowLooper.idleMainLooper();
        assertEquals(0, last()[3]);
        assertEquals(0, last()[4]);
        post(listener(), -1);
        ShadowLooper.idleMainLooper();
        assertEquals(0, last()[3]);
        ShadowLooper.idleMainLooper(10, TimeUnit.MILLISECONDS);
        post(listener(), -1);
        ShadowLooper.idleMainLooper();
        assertEquals(16383, last()[3]);
    }

    @Test public void strongestVectorSurvivesTimeoutAndGyroReleasesOnPermissionLoss() {
        save(true, PadGyroConfig.always());
        LayoutGamepad gamepad = ReflectionHelpers.getField(pad, "gamepad");
        int finger = PadLayout.Control.DPAD.ordinal();
        gamepad.setStick(finger, TouchLayout.RIGHT, 0, .25f);
        turn();
        assertEquals(16383, last()[3]);
        assertEquals(0, last()[4]);
        gamepad.setStick(finger, TouchLayout.RIGHT, 0, .9f);
        assertEquals(0, last()[3]);
        gamepad.setStick(finger, TouchLayout.RIGHT, 0, .25f);
        assertEquals(16383, last()[3]);
        ShadowLooper.idleMainLooper(105, TimeUnit.MILLISECONDS);
        assertEquals(0, last()[3]);
        assertTrue(last()[4] > 0);
        turn();
        controllerAllowed = false;
        post(listener(), -1);
        ShadowLooper.idleMainLooper();
        assertNull(listener());
        assertEquals(0, last()[3]);
        assertTrue(last()[4] > 0);
        save(false, PadGyroConfig.always());
        turn();
        assertFalse(pointerMoves.isEmpty());
    }

    @Test public void hideEditAndStopInvalidateQueuedInputAndCenterStick() {
        save(true, PadGyroConfig.always());
        turn();
        SensorEventListener old = listener();
        post(old, -1);
        pad.hide();
        assertNull(listener());
        assertEquals(0, last()[3]);
        pad.show();
        assertNotSame(old, listener());
        pad.startEditing();
        settle();
        assertNull(listener());
        pad.finishEditing(false);
        settle();
        turn();
        handler.stop();
        assertNull(listener());
        assertEquals(0, last()[3]);
    }

    @Test public void pickerUpdatesDraftAndUndoRestoresOff() {
        save(false, null);
        pad.startEditing();
        settle();
        PadEditor editor = (PadEditor) frame.getChildAt(frame.getChildCount() - 1);
        editor.selectZone("zone1");
        PadGyroPicker.show(frame.getContext(), editor);
        AlertDialog choices = ReflectionHelpers.getField(editor, "activeDialog");
        choices.getListView().performItemClick(null, 1, 1);
        assertEquals(PadGyroConfig.always(), editor.selectedZone().gyro);
        PadGyroPicker.show(frame.getContext(), editor);
        choices = ReflectionHelpers.getField(editor, "activeDialog");
        choices.getListView().performItemClick(null, 2, 2);
        AlertDialog buttons = ReflectionHelpers.getField(editor, "activeDialog");
        buttons.getListView().performItemClick(null, 1, 1);
        buttons.getListView().performItemClick(null, 2, 2);
        buttons.getButton(AlertDialog.BUTTON_POSITIVE).performClick();
        ShadowLooper.idleMainLooper();
        assertEquals(Arrays.asList("b", "c"), editor.draft().touchZone("zone1").gyro.buttons);
        editor.undo();
        assertEquals(PadGyroConfig.always(), editor.draft().touchZone("zone1").gyro);
        editor.undo();
        assertNull(editor.draft().touchZone("zone1").gyro);
        pad.finishEditing(false);
        assertNull(pad.customOverlay().gyro);
    }

    @Test public void namedPresetDoesNotEnableGyroByBorrowingTheOtherOrientation() {
        save(false, PadGyroConfig.always());
        PadLayout saved = pad.layout().copy();
        PadNamedPresets.Entry preset = PadNamedPresets.create(pad.store(), "Scope", !pad.isLandscape(), saved);
        assertTrue(pad.switchToPreset(preset.id, false));
        assertNotNull(pad.layout().touchZone("zone1"));
        assertNull(pad.customOverlay().gyro);
        PadNamedPresets.save(pad.store(), preset.id, "Scope", pad.isLandscape(), saved);
        assertTrue(pad.switchToPreset(preset.id, false));
        assertNotNull(listener());
    }

    @Test public void forwardingPhoneGyroPreemptsOnlyLocalAimAndResumesWithAFreshListener() {
        prefs.onscreenController = true;
        prefs.sendControllers = true;
        prefs.gamepadMotionSensors = true;
        prefs.gamepadMotionSensorsFallbackToDevice = true;
        save(true, PadGyroConfig.always());
        turn();
        SensorEventListener local = listener();
        handler.handleSetMotionEventState((short) 0, MoonBridge.LI_MOTION_TYPE_GYRO, (short) 100);
        ShadowLooper.idleMainLooper();
        assertNull(listener());
        assertFalse(sensors.hasListener(local));
        assertEquals(0, last()[3]);
        assertEquals(frame.getContext().getString(R.string.touch_gyro_forwarded), ShadowToast.getTextOfLatestToast());
        handler.handleSetMotionEventState((short) 0, MoonBridge.LI_MOTION_TYPE_GYRO, (short) 0);
        ShadowLooper.idleMainLooper();
        assertNotSame(local, listener());
        turn();
        assertEquals(16383, last()[3]);
    }

    @Test public void rotationAndSensorPauseCancelAnOldHoldWithoutResurrectingIt() {
        save(true, PadGyroConfig.always().hold(Arrays.asList("a", "b")));
        View button = pad.customOverlay().buttonViews().get(0);
        press(button, MotionEvent.ACTION_DOWN);
        turn();
        SensorEventListener old = listener();
        shadowOf(frame.getDisplay()).setRotation((frame.getDisplay().getRotation() + 2) % 4);
        pad.refreshGyro();
        assertNull(listener());
        assertFalse(sensors.hasListener(old));
        assertEquals(0, last()[3]);
        press(button, MotionEvent.ACTION_UP);
        press(button, MotionEvent.ACTION_DOWN);
        turn();
        post(listener(), -1);
        handler.disableSensors();
        handler.enableSensors();
        ShadowLooper.idleMainLooper();
        assertNull(listener());
        assertEquals(0, last()[3]);
        press(button, MotionEvent.ACTION_UP);
        press(button, MotionEvent.ACTION_DOWN);
        turn();
        assertEquals(16383, last()[3]);
        post(listener(), -1);
        handler.setInputEnabled(false);
        handler.setInputEnabled(true);
        ShadowLooper.idleMainLooper();
        assertNull(listener());
        assertEquals(0, last()[3]);
    }

    @Test public void absentSensorExplainsWhyAndLeavesTouchAlone() {
        sensors.removeSensor(sensors.getSensorList(Sensor.TYPE_GYROSCOPE).get(0));
        save(false, PadGyroConfig.always());
        assertNull(listener());
        assertEquals(frame.getContext().getString(R.string.touch_gyro_unavailable), ShadowToast.getTextOfLatestToast());
        assertTrue(pointerButtons.isEmpty());
    }
}
