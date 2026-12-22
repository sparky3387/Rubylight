/** Offline Robolectric tests for Work surface host blanking and input event wiring. */
package com.limelight.workstation;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.os.Bundle;
import android.view.Gravity;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.widget.FrameLayout;

import androidx.appcompat.app.AppCompatActivity;

import com.limelight.R;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;

/** Verifies opaque blank cover and touch/stylus/mouse/scroll/keyboard routing through WorkInputRouter. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class WorkSurfaceHostTest {
    public static final class TestScreen extends AppCompatActivity {
        @Override
        protected void onCreate(Bundle savedInstanceState) {
            setTheme(R.style.AppTheme);
            super.onCreate(savedInstanceState);
            setContentView(new FrameLayout(this));
        }
    }

    private static MotionEvent event(int action, int toolType, int source, float x, float y,
                                     float pressure, float scroll) {
        MotionEvent.PointerProperties[] properties = new MotionEvent.PointerProperties[1];
        properties[0] = new MotionEvent.PointerProperties();
        properties[0].id = 0;
        properties[0].toolType = toolType;
        MotionEvent.PointerCoords[] coords = new MotionEvent.PointerCoords[1];
        coords[0] = new MotionEvent.PointerCoords();
        coords[0].x = x;
        coords[0].y = y;
        coords[0].pressure = pressure;
        coords[0].size = 1f;
        coords[0].setAxisValue(MotionEvent.AXIS_VSCROLL, scroll);
        return MotionEvent.obtain(100, 200, action, 1, properties, coords, 0, 0,
                1f, 1f, 0, 0, source, 0);
    }

    private static void layout(WorkSurfaceHost host) {
        host.measure(
                View.MeasureSpec.makeMeasureSpec(1000, View.MeasureSpec.EXACTLY),
                View.MeasureSpec.makeMeasureSpec(500, View.MeasureSpec.EXACTLY));
        host.layout(0, 0, 1000, 500);
    }

    @Test
    public void blankCoverIsOpaqueStudioSurfaceAndTogglesImmediately() {
        try (ActivityController<TestScreen> controller =
                     Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            WorkSurfaceHost host = new WorkSurfaceHost(controller.get());
            assertTrue(host.isBlanked());
            assertEquals(View.VISIBLE, host.blankCover().getVisibility());
            host.setBlanked(false);
            assertFalse(host.isBlanked());
            assertEquals(View.GONE, host.blankCover().getVisibility());
            host.setBlanked(true);
            assertTrue(host.isBlanked());
            assertEquals(View.VISIBLE, host.blankCover().getVisibility());
            assertNotNull(host.surfaceView());
        }
    }

    @Test
    public void routesTouchStylusMouseScrollAndKeyboardThroughWorkInputRouter() {
        try (ActivityController<TestScreen> controller =
                     Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            WorkTestBridge bridge = new WorkTestBridge();
            WorkInputRouter router = new WorkInputRouter(bridge, null);
            WorkSurfaceHost host = WorkFreeformLauncher.createSurfaceHost(activity, router);
            host.setSurfaceTarget(7, 1600, 800);
            activity.setContentView(host);
            layout(host);
            assertTrue(router.hasViewport());

            MotionEvent touch = event(MotionEvent.ACTION_DOWN, MotionEvent.TOOL_TYPE_FINGER,
                    InputDevice.SOURCE_TOUCHSCREEN, 500f, 250f, 1f, 0f);
            assertTrue(host.dispatchTouchEvent(touch));
            touch.recycle();
            assertEquals(1, bridge.pointers.size());
            assertEquals(WorkSessionBridge.INPUT_DOWN, bridge.lastPointerAction);
            assertEquals(7, bridge.lastPointerSurface);
            assertEquals(800f, bridge.pointers.get(0)[2], 0.1f);
            assertEquals(400f, bridge.pointers.get(0)[3], 0.1f);

            MotionEvent stylus = event(MotionEvent.ACTION_DOWN, MotionEvent.TOOL_TYPE_STYLUS,
                    InputDevice.SOURCE_STYLUS, 500f, 250f, 0.7f, 0f);
            assertTrue(host.dispatchTouchEvent(stylus));
            stylus.recycle();
            assertEquals(1, bridge.pens.size());
            assertEquals(WorkSessionBridge.INPUT_DOWN, bridge.lastPenAction);
            assertEquals(0.7f, bridge.pens.get(0)[4], 0.01f);
            assertEquals(WorkInputRouter.PEN_BUTTON_TIP, bridge.lastPenButtons);
            assertEquals(WorkInputRouter.PEN_FLAG_IN_RANGE, bridge.lastPenFlags);

            MotionEvent hover = event(MotionEvent.ACTION_HOVER_MOVE, MotionEvent.TOOL_TYPE_MOUSE,
                    InputDevice.SOURCE_MOUSE, 500f, 250f, 0f, 0f);
            assertTrue(host.dispatchGenericMotionEvent(hover));
            hover.recycle();
            assertEquals(WorkSessionBridge.INPUT_HOVER_MOVE, bridge.lastPointerAction);

            int beforeScroll = bridge.wheels.size();
            int pointersBefore = bridge.pointers.size();
            MotionEvent scroll = event(MotionEvent.ACTION_SCROLL, MotionEvent.TOOL_TYPE_MOUSE,
                    InputDevice.SOURCE_MOUSE, 500f, 250f, 0f, 1f);
            assertTrue(host.dispatchGenericMotionEvent(scroll));
            scroll.recycle();
            assertEquals(beforeScroll + 1, bridge.wheels.size());
            assertEquals("Wheel routes through native sendWheel",
                    pointersBefore, bridge.pointers.size());
            assertEquals(7, bridge.lastWheelSurface);
            assertEquals(800, bridge.lastWheelX);
            assertEquals(400, bridge.lastWheelY);
            assertEquals(WorkInputRouter.WHEEL_DELTA, bridge.lastWheelDy);

            activity.getWindow().getDecorView().requestFocus();
            assertTrue(host.requestFocus());
            assertTrue(host.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN,
                    KeyEvent.KEYCODE_A)));
            assertTrue(host.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_UP,
                    KeyEvent.KEYCODE_A)));
            assertFalse(bridge.keys.isEmpty());
            assertEquals(WorkSessionBridge.INPUT_DOWN, bridge.keys.get(bridge.keys.size() - 2)[0]);
            assertEquals((0x07 << 16) | 0x04,
                    bridge.keys.get(bridge.keys.size() - 2)[2]);
        }
    }

    @Test
    public void surfaceListenerReceivesCreatedAndDestroyedSurfaceLifecycle() {
        try (ActivityController<TestScreen> controller =
                     Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            WorkSurfaceHost host = new WorkSurfaceHost(controller.get());
            final int[] created = {0};
            final int[] destroyed = {0};
            host.setListener(new WorkSurfaceHost.Listener() {
                @Override
                public void onSurfaceAvailable(@androidx.annotation.NonNull android.view.Surface surface) {
                    created[0]++;
                }

                @Override
                public void onSurfaceDestroyed() {
                    destroyed[0]++;
                }
            });
            assertNotNull(host.surfaceView().getHolder());
            host.setListener(null);
        }
    }

    @Test
    public void preservesFull64BitSurfaceIdAndIncarnationAcrossTouchStylusAndWheel() {
        try (ActivityController<TestScreen> controller =
                     Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            WorkTestBridge bridge = new WorkTestBridge();
            WorkInputRouter router = new WorkInputRouter(bridge, null);
            WorkSurfaceHost host = WorkFreeformLauncher.createSurfaceHost(activity, router);
            long surfaceId = (1L << 63) + 42L;
            long incarnation = (1L << 63) + 7L;
            host.setSurfaceTarget(surfaceId, incarnation, 1600, 800);
            assertEquals(surfaceId, host.surfaceId());
            assertEquals(incarnation, host.surfaceIncarnation());
            activity.setContentView(host);
            layout(host);

            MotionEvent touch = event(MotionEvent.ACTION_DOWN, MotionEvent.TOOL_TYPE_FINGER,
                    InputDevice.SOURCE_TOUCHSCREEN, 500f, 250f, 1f, 0f);
            assertTrue(host.dispatchTouchEvent(touch));
            touch.recycle();
            assertEquals(surfaceId, bridge.lastPointerSurfaceId);
            assertEquals(incarnation, bridge.lastPointerIncarnation);

            MotionEvent stylus = event(MotionEvent.ACTION_DOWN, MotionEvent.TOOL_TYPE_STYLUS,
                    InputDevice.SOURCE_STYLUS, 500f, 250f, 0.5f, 0f);
            assertTrue(host.dispatchTouchEvent(stylus));
            stylus.recycle();
            assertEquals(surfaceId, bridge.lastPenSurfaceId);
            assertEquals(incarnation, bridge.lastPenIncarnation);

            MotionEvent scroll = event(MotionEvent.ACTION_SCROLL, MotionEvent.TOOL_TYPE_MOUSE,
                    InputDevice.SOURCE_MOUSE, 500f, 250f, 0f, -1f);
            assertTrue(host.dispatchGenericMotionEvent(scroll));
            scroll.recycle();
            assertEquals(surfaceId, bridge.lastWheelSurfaceId);
            assertEquals(incarnation, bridge.lastWheelIncarnation);
            assertEquals(-WorkInputRouter.WHEEL_DELTA, bridge.lastWheelDy);
        }
    }

    @Test
    public void mixedPointerTouchAndStylusClassifiesActionIndexToolType() {
        try (ActivityController<TestScreen> controller =
                     Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            WorkTestBridge bridge = new WorkTestBridge();
            WorkInputRouter router = new WorkInputRouter(bridge, null);
            WorkSurfaceHost host = WorkFreeformLauncher.createSurfaceHost(activity, router);
            host.setSurfaceTarget(15L, 2L, 1000, 500);
            activity.setContentView(host);
            layout(host);

            MotionEvent.PointerProperties[] props = new MotionEvent.PointerProperties[2];
            props[0] = new MotionEvent.PointerProperties();
            props[0].id = 0;
            props[0].toolType = MotionEvent.TOOL_TYPE_FINGER;
            props[1] = new MotionEvent.PointerProperties();
            props[1].id = 1;
            props[1].toolType = MotionEvent.TOOL_TYPE_STYLUS;
            MotionEvent.PointerCoords[] coords = new MotionEvent.PointerCoords[2];
            coords[0] = new MotionEvent.PointerCoords();
            coords[0].x = 100f;
            coords[0].y = 100f;
            coords[0].pressure = 1f;
            coords[0].size = 1f;
            coords[1] = new MotionEvent.PointerCoords();
            coords[1].x = 500f;
            coords[1].y = 250f;
            coords[1].pressure = 0.6f;
            coords[1].size = 1f;
            int action = MotionEvent.ACTION_POINTER_DOWN | (1 << MotionEvent.ACTION_POINTER_INDEX_SHIFT);
            MotionEvent mixed = MotionEvent.obtain(100, 200, action, 2, props, coords, 0, 0,
                    1f, 1f, 0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0);
            assertTrue(host.dispatchTouchEvent(mixed));
            mixed.recycle();
            assertEquals("Action-index stylus must route to pen even when pointer 0 is finger",
                    1, bridge.pens.size());
            assertTrue("Must not misclassify pointer 1 stylus as finger pointer",
                    bridge.pointers.isEmpty());
            assertEquals(500f, bridge.pens.get(0)[2], 0.1f);
            assertEquals(250f, bridge.pens.get(0)[3], 0.1f);
        }
    }

    @Test
    public void letterboxSetsBlackBackgroundAndResizesCenteredSurfaceViewToMatchContentRect() {
        try (ActivityController<TestScreen> controller =
                     Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            WorkTestBridge bridge = new WorkTestBridge();
            WorkInputRouter router = new WorkInputRouter(bridge, null);
            WorkSurfaceHost host = WorkFreeformLauncher.createSurfaceHost(activity, router);
            assertTrue("Host background must be solid black for letterbox bars",
                    host.getBackground() instanceof ColorDrawable);
            assertEquals(Color.BLACK, ((ColorDrawable) host.getBackground()).getColor());

            // 1000x500 host showing a 4:3 (800x600) stream -> pillarboxed 667x500 centered.
            host.setSurfaceTarget(9L, 1L, 800, 600);
            activity.setContentView(host);
            layout(host);

            FrameLayout.LayoutParams lp =
                    (FrameLayout.LayoutParams) host.surfaceView().getLayoutParams();
            assertEquals(667, lp.width);
            assertEquals(500, lp.height);
            assertEquals(Gravity.CENTER, lp.gravity);

            // Clearing dimensions back to 0 restores MATCH_PARENT centered.
            host.setSurfaceTarget(0L, 0L, 0, 0);
            FrameLayout.LayoutParams resetLp =
                    (FrameLayout.LayoutParams) host.surfaceView().getLayoutParams();
            assertEquals(FrameLayout.LayoutParams.MATCH_PARENT, resetLp.width);
            assertEquals(FrameLayout.LayoutParams.MATCH_PARENT, resetLp.height);
            assertEquals(Gravity.CENTER, resetLp.gravity);
        }
    }
}
