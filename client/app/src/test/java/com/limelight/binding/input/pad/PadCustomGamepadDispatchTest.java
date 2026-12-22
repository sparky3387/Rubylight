/**
 * Unit tests for duplicable custom gamepad buttons (#240): verifies that multiple custom buttons
 * bound to the same shoulder or trigger share LayoutGamepad cleanly without releasing each other.
 */
package com.limelight.binding.input.pad;

import static org.junit.Assert.assertEquals;

import android.app.Application;
import android.view.MotionEvent;

import com.limelight.binding.input.HeldInputState;
import com.limelight.binding.input.LayoutGamepad;
import com.limelight.nvstream.input.ControllerPacket;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 33, application = Application.class)
public class PadCustomGamepadDispatchTest {

    private static final class RecordingSink implements HeldInputState.Sink {
        int buttons;
        byte lt, rt;

        @Override public void key(int vk, boolean down) {}
        @Override public void mouse(int button, boolean down) {}
        @Override public void gamepad(int buttons, short lx, short ly, short rx, short ry, byte lt, byte rt) {
            this.buttons = buttons;
            this.lt = lt;
            this.rt = rt;
        }
    }

    @Test
    public void duplicateShoulderAndTriggerButtonsCombineWithoutInterfering() {
        Application app = RuntimeEnvironment.getApplication();
        RecordingSink sink = new RecordingSink();
        int base = PadLayout.Control.values().length;
        LayoutGamepad gamepad = new LayoutGamepad(sink, base + PadCustomButton.MAX_CUSTOM_BUTTONS);
        PadSkin70 skin = new PadSkin70(app);
        PadHeldInputs held = new PadHeldInputs(sink);

        PadCustomButton lb1 = PadCustomButton.gamepad("lb1", PadCustomButton.GamepadInput.LB, "L1", 0.2f, 0.2f);
        PadCustomButton lb2 = lb1.duplicate("lb2");
        PadCustomButton rt1 = PadCustomButton.gamepad("rt1", PadCustomButton.GamepadInput.RT, "R2", 0.8f, 0.2f);

        PadCustomButtonView vLb1 = new PadCustomButtonView(app, lb1, skin, held, null, 1);
        PadCustomButtonView vLb2 = new PadCustomButtonView(app, lb2, skin, held, null, 2);
        PadCustomButtonView vRt1 = new PadCustomButtonView(app, rt1, skin, held, null, 3);
        vLb1.setGamepad(gamepad, base, null);
        vLb2.setGamepad(gamepad, base + 1, null);
        vRt1.setGamepad(gamepad, base + 2, null);

        MotionEvent down = MotionEvent.obtain(0, 10, MotionEvent.ACTION_DOWN, 10f, 10f, 0);
        MotionEvent up = MotionEvent.obtain(0, 20, MotionEvent.ACTION_UP, 10f, 10f, 0);
        try {
            vLb1.onTouchEvent(down);
            assertEquals(ControllerPacket.LB_FLAG, sink.buttons);

            vLb2.onTouchEvent(down);
            assertEquals(ControllerPacket.LB_FLAG, sink.buttons);

            // Releasing the first copy keeps LB held while the second copy is still pressed.
            vLb1.onTouchEvent(up);
            assertEquals(ControllerPacket.LB_FLAG, sink.buttons);

            vRt1.onTouchEvent(down);
            assertEquals((byte) 0xFF, sink.rt);

            vLb2.onTouchEvent(up);
            assertEquals(0, sink.buttons);
            assertEquals((byte) 0xFF, sink.rt);

            vRt1.releaseInput();
            assertEquals(0, sink.rt);
        } finally {
            down.recycle();
            up.recycle();
        }
    }

    @Test
    public void dynamicSlotGrowthDispatchesPressAndReleasePastSlotTwentyFour() {
        Application app = RuntimeEnvironment.getApplication();
        RecordingSink sink = new RecordingSink();
        int base = PadLayout.Control.values().length;
        // Start smaller than 40 custom slots and dynamically grow via ensureSlotCount (#400).
        LayoutGamepad gamepad = new LayoutGamepad(sink, base + 24);
        gamepad.ensureSlotCount(base + 40);
        PadSkin70 skin = new PadSkin70(app);
        PadHeldInputs held = new PadHeldInputs(sink);

        PadCustomButton highBtn = PadCustomButton.gamepad("btn35", PadCustomButton.GamepadInput.A, "A35", 0.5f, 0.5f);
        PadCustomButtonView highView = new PadCustomButtonView(app, highBtn, skin, held, null, 36);
        highView.setGamepad(gamepad, base + 35, null);

        MotionEvent down = MotionEvent.obtain(0, 10, MotionEvent.ACTION_DOWN, 10f, 10f, 0);
        MotionEvent up = MotionEvent.obtain(0, 20, MotionEvent.ACTION_UP, 10f, 10f, 0);
        try {
            highView.onTouchEvent(down);
            assertEquals(ControllerPacket.A_FLAG, sink.buttons);
            highView.onTouchEvent(up);
            assertEquals(0, sink.buttons);
        } finally {
            down.recycle();
            up.recycle();
        }
    }
}
