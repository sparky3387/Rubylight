package com.limelight;

import android.app.Application;
import android.os.Bundle;
import android.os.Looper;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;

import com.limelight.binding.input.AutomaticMouse;
import com.limelight.binding.input.touch.TrackpadPointer;
import com.limelight.nvstream.NvConnection;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.util.concurrent.atomic.AtomicInteger;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;
import static org.robolectric.Shadows.shadowOf;

/**
 * Regression tests for {@code grabbedInput} initialization & input null guards (AAU-05)
 * and {@link Game#cursorState} UI-thread coalescing (AAU-06).
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class,
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class GameInputGuardsAndCursorStateTest {
    @Test
    public void grabbedInputStartsFalseAndAbortedCreateKeepsInputHandlersSafe() {
        try (ActivityController<Game> controller = Robolectric.buildActivity(Game.class)) {
            Game game = controller.get();
            assertFalse("grabbedInput must start false before onCreate completes", game.grabbedInput);

            // Missing EXTRA_HOST returns false from GameStreamUiSetup.onCreate without flipping grabbedInput.
            assertFalse(GameStreamUiSetup.onCreate(game, game.streamConnection, null));
            assertFalse(game.grabbedInput);

            // Non-null savedInstanceState aborts setup early and leaves grabbedInput false.
            assertFalse(GameStreamUiSetup.onCreate(game, game.streamConnection, new Bundle()));
            assertFalse(game.grabbedInput);

            // Focus/key/motion/touch callbacks with uninitialized fields must not NPE.
            game.onWindowFocusChanged(true);
            assertFalse(game.handleKeyDown(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_A)));
            assertFalse(game.handleKeyUp(new KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_A)));

            MotionEvent mouseMove = MotionEvent.obtain(100, 100, MotionEvent.ACTION_HOVER_MOVE, 20f, 30f, 0);
            mouseMove.setSource(InputDevice.SOURCE_MOUSE);
            assertFalse(game.onGenericMotionEvent(mouseMove));
            mouseMove.recycle();

            MotionEvent touchDown = MotionEvent.obtain(100, 100, MotionEvent.ACTION_DOWN, 20f, 30f, 0);
            assertFalse(game.onTouch(null, touchDown));
            assertFalse(game.onTouch(new com.limelight.ui.StreamView(game), touchDown));
            touchDown.recycle();

            game.touchInput.notePhysicalMouseUsed();
            game.touchInput.onInputDevicesChanged();
            game.touchInput.setInputGrabState(false);
        }
    }

    @Test
    public void cursorStateCoalescesRapidBackgroundUpdatesIntoSingleUiPassWithLatestState() throws Exception {
        try (ActivityController<Game> controller = Robolectric.buildActivity(Game.class)) {
            Game game = controller.get();
            assertFalse(game.isFinishing());
            NvConnection conn = new NvConnection(
                    null,
                    new ComputerDetails.AddressTuple("127.0.0.1", 47989),
                    47984,
                    "test",
                    new StreamConfiguration.Builder().build(),
                    null,
                    null);
            com.limelight.ui.StreamView streamView = new com.limelight.ui.StreamView(game);
            TrackpadPointer pointer = new TrackpadPointer(conn, streamView, null, false, null, null);
            AutomaticMouse mouse = new AutomaticMouse(1920, 1080);
            AtomicInteger decisions = new AtomicInteger();
            pointer.setAutomaticMouse(mouse, decisions::incrementAndGet);

            ReflectionHelpers.setField(game, "streamView", streamView);
            ReflectionHelpers.setField(game, "automaticMouse", mouse);
            ReflectionHelpers.setField(game, "trackpadPointer", pointer);

            // Emit 10 rapid alternating cursorState updates from a background thread before UI drains.
            Thread bg = new Thread(() -> {
                for (int i = 1; i <= 9; i++) {
                    int flags = (i % 2 == 0) ? AutomaticMouse.VISIBLE : 0;
                    game.cursorState(flags, i * 100, i * 200, 0, 0, 65535, 65535, i);
                }
                game.cursorState(
                        AutomaticMouse.VISIBLE | AutomaticMouse.CLIPPED,
                        12345,
                        23456,
                        100,
                        200,
                        10000,
                        20000,
                        10);
            }, "cursor-state-coalesce-test");
            bg.start();
            bg.join(2000);

            assertTrue("first background update schedules applyCursorState",
                    (Boolean) ReflectionHelpers.getField(game, "cursorStatePosted"));
            assertEquals(0, decisions.get());
            assertEquals(12345, (int) ReflectionHelpers.getField(game, "pendingCursorXNorm"));
            assertEquals(23456, (int) ReflectionHelpers.getField(game, "pendingCursorYNorm"));

            // One UI drain processes only the coalesced final snapshot.
            shadowOf(Looper.getMainLooper()).idle();
            assertFalse((Boolean) ReflectionHelpers.getField(game, "cursorStatePosted"));
            assertEquals("all 10 updates coalesced into one decision pass", 1, decisions.get());
            assertTrue(pointer.mouseDecision() != 0);
            int[] clip = new int[4];
            assertTrue(mouse.confinement(SystemClock.uptimeMillis(), clip));
            assertEquals(100, clip[0]);
            assertEquals(200, clip[1]);
            assertEquals(10000, clip[2]);
            assertEquals(20000, clip[3]);

            // Once finishing/destroyed, queued cursor updates are safely ignored.
            game.finish();
            game.cursorState(0, 0, 0, 0, 0, 65535, 65535, 11);
            shadowOf(Looper.getMainLooper()).idle();
            assertEquals(1, decisions.get());
        }
    }
}
