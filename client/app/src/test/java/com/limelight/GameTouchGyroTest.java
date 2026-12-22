/** Stream overlays must release the complete touch report and invalidate pending gyro samples. */
package com.limelight;

import android.app.Application;
import android.hardware.Sensor;
import android.hardware.SensorEvent;
import android.hardware.SensorEventListener;
import android.hardware.SensorManager;
import android.os.SystemClock;
import android.view.View;

import com.limelight.binding.input.LayoutGamepad;
import com.limelight.binding.input.StartRadialWheelState;
import com.limelight.binding.input.TouchGyroSensor;
import com.limelight.binding.input.TouchLayout;
import com.limelight.binding.input.pad.PadCustomButton;
import com.limelight.binding.input.pad.PadLayout;
import com.limelight.nvstream.http.NvApp;
import com.limelight.ui.RadialQuickWheelView;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowLooper;
import org.robolectric.shadows.ShadowSensor;
import org.robolectric.shadows.ShadowSensorManager;
import org.robolectric.util.ReflectionHelpers;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.TimeUnit;

import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 30, application = Application.class, qualifiers = "w800dp-h360dp-land-xhdpi",
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class GameTouchGyroTest {
    private final List<int[]> reports = new ArrayList<>();
    private Game game;
    private TouchGyroSensor aim;
    private int moves;

    @Before public void connect() {
        shadowOf(org.robolectric.RuntimeEnvironment.getApplication()).declareComponentUnbindable(
                new android.content.ComponentName("com.nvidia.blakepairing", "com.nvidia.blakepairing.AccessoryService"));
        game = GameKeyboardOverlayTest.pcKeyboardGame(new GameKeyboardOverlayTest.RecordingConnection() {
            @Override public boolean canSendControllerInput() { return true; }
            @Override public void sendControllerInput(short slot, short mask, int buttons, byte lt, byte rt,
                                                      short lx, short ly, short rx, short ry) {
                reports.add(new int[]{buttons, lt, rt, lx, ly, rx, ry});
            }
            @Override public void sendMouseMove(short x, short y) { moves++; }
        });
        game.prefConfig.onscreenController = true;
        game.prefConfig.gamepadRadialWheel = true;
        game.prefConfig.width = 1600;
        game.prefConfig.height = 720;
        game.prefConfig.trackpadSpeed = 100;
        game.app = new NvApp("Game", 7, false);
        shadowOf(game.getSystemService(SensorManager.class)).addSensor(ShadowSensor.newInstance(Sensor.TYPE_GYROSCOPE));
        ActivityController<Game> activity = ReflectionHelpers.getField(shadowOf(game), "controller");
        activity.visible().windowFocusChanged(true);
        game.showOnscreenController();
    }

    @After public void disconnect() {
        if (game.modernController != null) game.modernController.destroy();
        game.controllerHandler.destroy();
        game.getWindowManager().removeViewImmediate(game.getWindow().getDecorView());
    }

    private void configure(String kind, boolean hold) {
        PadLayout layout = PadLayout.parse("v1|zone=zone1,look_" + kind
                + ",0.5000,0.0000,1.0000,1.0000,0,0,0.85,0.08,100,0,linear,none,,g1:a:100:0");
        if (hold) {
            layout.addCustomButton(new PadCustomButton("zoom"));
            layout = PadLayout.parse(layout.serialize().replace("g1:a:100:0", "g1:h:100:0:zoom"));
        }
        ReflectionHelpers.callInstanceMethod(game.modernController, "save",
                ReflectionHelpers.ClassParameter.from(PadLayout.class, layout),
                ReflectionHelpers.ClassParameter.from(boolean.class, false));
        ShadowLooper.idleMainLooper();
        aim = ReflectionHelpers.getField(ReflectionHelpers.getField(game.modernController, "overlay"), "gyro");
        assertNotNull(aim);
    }

    private SensorEventListener listener() {
        return ReflectionHelpers.getField(aim, "listener");
    }

    private void sample() {
        SensorEvent event = ShadowSensorManager.createSensorEvent(3);
        event.timestamp = SystemClock.elapsedRealtimeNanos();
        event.values[0] = event.values[1] = 1;
        listener().onSensorChanged(event);
    }

    private void turn() {
        sample();
        ShadowLooper.idleMainLooper(10, TimeUnit.MILLISECONDS);
        sample();
        ShadowLooper.idleMainLooper();
    }

    @Test public void wheelNeutralizesBothSticksAndTriggerAndCancelsResends() {
        game.radialWheel.bindView(new RadialQuickWheelView(game));
        game.radialWheel.onStartDown(this, false);
        configure("stick", false);
        LayoutGamepad pad = ReflectionHelpers.getField(game.modernController, "gamepad");
        pad.setTrigger(PadLayout.Control.RT.ordinal(), TouchLayout.RIGHT, 1);
        pad.setStick(PadLayout.Control.LEFT_STICK.ordinal(), TouchLayout.LEFT, .5f, 0);
        turn();
        int[] held = reports.get(reports.size() - 1);
        assertTrue(held[2] != 0 && held[3] != 0 && held[5] != 0);
        reports.clear();
        // Fire the real hold callback with both sticks still deflected, before the gyro timeout.
        Runnable hold = ReflectionHelpers.getField(game.radialWheel, "pendingHoldRunnable");
        hold.run();
        assertTrue(game.radialWheel.isWheelOpen());
        assertNull(listener());
        assertFalse(reports.isEmpty());
        for (int[] report : reports) assertArrayEquals(new int[7], report);
        int count = reports.size();
        ShadowLooper.idleMainLooper(StartRadialWheelState.HOLD_DELAY_MS + 150, TimeUnit.MILLISECONDS);
        assertEquals(count, reports.size());
    }

    @Test public void pcKeyboardDropsOldAndCapturedHoldsUntilAFreshContact() {
        configure("mouse", true);
        View button = game.streamView;
        aim.contact(button, true);
        turn();
        game.keyboardInput.togglePcKeyboard();
        assertNull(listener());
        aim.contact(button, false);
        aim.contact(button, true);
        assertNull(listener());
        game.keyboardInput.hidePcKeyboard();
        assertNull(listener());
        aim.contact(button, false);
        aim.contact(button, true);
        assertNotNull(listener());
    }

    @Test public void pcKeyboardSuspendsBothAimRoutesAndDismissalStartsFresh() {
        for (String kind : new String[]{"mouse", "stick"}) {
            configure(kind, false);
            turn();
            if (kind.equals("mouse")) assertTrue(moves > 0);
            else assertNotEquals(0, reports.get(reports.size() - 1)[5]);
            SensorEventListener old = listener();
            sample();
            game.keyboardInput.togglePcKeyboard();
            assertTrue(game.keyboardInput.isPcKeyboardVisible());
            game.modernController.refreshGyro();
            assertNull(listener());
            if (kind.equals("stick")) assertArrayEquals(new int[7], reports.get(reports.size() - 1));
            int before = moves;
            game.keyboardInput.hidePcKeyboard();
            assertNotNull(listener());
            assertNotSame(old, listener());
            ShadowLooper.idleMainLooper();
            assertEquals(before, moves);
            if (kind.equals("stick")) assertArrayEquals(new int[7], reports.get(reports.size() - 1));
        }
    }
}
