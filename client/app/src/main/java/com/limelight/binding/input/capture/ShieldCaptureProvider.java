package com.limelight.binding.input.capture;


import android.content.Context;
import android.hardware.input.InputManager;
import android.view.MotionEvent;

import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;

/**
 * Mouse capture provider using NVIDIA Shield's reflected relative-axis and cursor-visibility
 * extensions to Android's input APIs without requiring root.
 */
public class ShieldCaptureProvider extends InputCaptureProvider {
    private static boolean nvExtensionSupported;
    private static Method methodSetCursorVisibility;
    private static int AXIS_RELATIVE_X;
    private static int AXIS_RELATIVE_Y;

    private final Context context;

    static {
        try {
            methodSetCursorVisibility = InputManager.class.getMethod("setCursorVisibility", boolean.class);

            Field fieldRelX = MotionEvent.class.getField("AXIS_RELATIVE_X");
            Field fieldRelY = MotionEvent.class.getField("AXIS_RELATIVE_Y");

            AXIS_RELATIVE_X = (Integer) fieldRelX.get(null);
            AXIS_RELATIVE_Y = (Integer) fieldRelY.get(null);

            nvExtensionSupported = true;
        } catch (Exception e) {
            nvExtensionSupported = false;
        }
    }

    public ShieldCaptureProvider(Context context) {
        this.context = context;
    }

    public static boolean isCaptureProviderSupported() {
        return nvExtensionSupported;
    }

    private boolean setCursorVisibility(boolean visible) {
        try {
            methodSetCursorVisibility.invoke(context.getSystemService(Context.INPUT_SERVICE), visible);
            return true;
        } catch (InvocationTargetException e) {
            e.printStackTrace();
        } catch (IllegalAccessException e) {
            e.printStackTrace();
        }

        return false;
    }

    @Override
    public void hideCursor() {
        super.hideCursor();
        setCursorVisibility(false);
    }

    @Override
    public void showCursor() {
        super.showCursor();
        setCursorVisibility(true);
    }

    @Override
    public boolean eventHasRelativeMouseAxes(MotionEvent event) {
        // All mouse events should use relative axes, even if they are zero. This avoids triggering
        // cursor jumps if we get an event with no associated motion, like ACTION_DOWN or ACTION_UP.
        return event.getPointerCount() == 1 && event.getActionIndex() == 0 &&
                event.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE;
    }

    @Override
    public float getRelativeAxisX(MotionEvent event) {
        return event.getAxisValue(AXIS_RELATIVE_X);
    }

    @Override
    public float getRelativeAxisY(MotionEvent event) {
        return event.getAxisValue(AXIS_RELATIVE_Y);
    }
}
