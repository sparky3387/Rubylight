/**
 * Interactive 2-step Hardware Analog Stick Calibration Wizard reachable from Controller settings
 * and Controller Studio. Samples stick rest center and full-circle outer range per connected
 * Android or USB-driver gamepad, previews live raw vs. calibrated deflection, and persists
 * per-controller normalization applied before deadzone math.
 *
 * <p>Inspired by Moonlight V+'s {@code StickCalibrationActivity} (qiin2333/moonlight-vplus, GPL-3.0).
 */
package com.limelight.preferences;

import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.hardware.input.InputManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.Toast;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;
import com.limelight.binding.input.ControllerTestModel;
import com.limelight.binding.input.GamepadStickCalibration;
import com.limelight.binding.input.driver.AbstractController;
import com.limelight.binding.input.driver.UsbDriverListener;
import com.limelight.binding.input.driver.UsbDriverService;
import com.limelight.nvstream.input.ControllerPacket;
import com.limelight.ui.NightjarActivity;
import com.limelight.ui.StickCalibrationView;
import com.limelight.ui.TopAppBar;
import com.limelight.utils.UiHelper;

import java.util.Locale;
import java.util.Set;
import java.util.TreeSet;

/** Guided per-controller analog stick center & outer-range calibration activity. */
public class StickCalibrationActivity extends NightjarActivity
        implements UsbDriverListener, InputManager.InputDeviceListener {

    private static final int STEP_CENTER = 0;
    private static final int STEP_RANGE = 1;
    private static final long RENDER_INTERVAL_MS = 16L;

    private final Handler handler = new Handler(Looper.getMainLooper());
    private final GamepadStickCalibration.Sampler sampler = new GamepadStickCalibration.Sampler();
    private final Object usbPendingLock = new Object();
    private final Runnable drainUsbSample = this::drainPendingUsbState;
    private final Runnable deferredRender = this::runDeferredRender;

    private TextView deviceView;
    private TextView stepBadgeView;
    private TextView stepHelpView;
    private TextView readoutView;
    private StickCalibrationView stickView;
    private MaterialButton primaryButton;
    private MaterialButton resetButton;

    private InputManager inputManager;
    private InputDevice device;
    private AbstractController usbController;
    private ControllerTestModel.Layout layout = new ControllerTestModel.Layout();
    private GamepadStickCalibration savedCalibration = GamepadStickCalibration.IDENTITY;

    private int currentStep = STEP_CENTER;
    private float rawLx, rawLy, rawRx, rawRy;
    private int lastHat;
    private int lastUsbButtons;
    private boolean hasSignal;

    private volatile int activeUsbControllerId = -1;
    private boolean usbSamplePending;
    private boolean usbDrainPosted;
    private int pendingUsbControllerId = -1;
    private int pendingUsbButtons;
    private int pendingUsbPressedEdges;
    private int lastSeenUsbButtons;
    private float pendingUsbLx, pendingUsbLy, pendingUsbRx, pendingUsbRy;
    private float pendingMinLx, pendingMaxLx, pendingMinLy, pendingMaxLy;
    private float pendingMinRx, pendingMaxRx, pendingMinRy, pendingMaxRy;

    private boolean renderScheduled;
    private long lastRenderUptimeMs = -RENDER_INTERVAL_MS;
    private String renderedDeviceLabel;
    private int renderedStep = -1;
    private Boolean renderedActive;
    private String renderedReadout;

    private boolean usbBound;
    private UsbDriverService.UsbDriverBinder usbBinder;
    private final ServiceConnection usbConnection = new ServiceConnection() {
        @Override
        public void onServiceConnected(ComponentName name, IBinder service) {
            if (!(service instanceof UsbDriverService.UsbDriverBinder)) {
                return;
            }
            usbBinder = (UsbDriverService.UsbDriverBinder) service;
            usbBinder.setListener(StickCalibrationActivity.this);
            usbBinder.start();
        }

        @Override
        public void onServiceDisconnected(ComponentName name) {
            usbBinder = null;
        }
    };

    @Override
    protected boolean compactOnTelevision() {
        return true;
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        UiHelper.setLocale(this);
        super.onCreate(savedInstanceState);
        FrameLayout page = TopAppBar.setUpPage(this, R.string.stick_calibration_title, this::finish);

        float density = getResources().getDisplayMetrics().density;
        int gap = Math.round(12f * density);

        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);

        deviceView = new TextView(this);
        deviceView.setTextAppearance(this, R.style.TextAppearance_Nightjar_Label);
        deviceView.setPadding(0, 0, 0, gap / 2);
        root.addView(deviceView);

        stepBadgeView = new TextView(this);
        stepBadgeView.setTextAppearance(this, R.style.TextAppearance_Nightjar_Label);
        stepBadgeView.setTextColor(0xFFFF7596);
        stepBadgeView.setPadding(0, 0, 0, gap / 3);
        root.addView(stepBadgeView);

        stepHelpView = new TextView(this);
        stepHelpView.setTextAppearance(this, R.style.TextAppearance_Nightjar_Body);
        stepHelpView.setPadding(0, 0, 0, gap);
        root.addView(stepHelpView);

        stickView = new StickCalibrationView(this);
        LinearLayout.LayoutParams stickParams = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, Math.round(204f * density));
        stickParams.bottomMargin = gap;
        root.addView(stickView, stickParams);

        readoutView = new TextView(this);
        readoutView.setTextAppearance(this, R.style.TextAppearance_Nightjar_Mono);
        readoutView.setPadding(0, 0, 0, gap);
        root.addView(readoutView);

        primaryButton = new MaterialButton(this);
        primaryButton.setOnClickListener(v -> onPrimaryAction());
        root.addView(primaryButton);

        resetButton = new MaterialButton(this, null, R.attr.nightjarButtonTonalStyle);
        resetButton.setText(R.string.stick_calibration_reset);
        resetButton.setOnClickListener(v -> onResetAction());
        LinearLayout.LayoutParams btnParams = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        btnParams.topMargin = gap / 2;
        root.addView(resetButton, btnParams);

        MaterialButton closeButton = new MaterialButton(this, null, R.attr.nightjarButtonTonalStyle);
        closeButton.setText(R.string.stick_calibration_close);
        closeButton.setOnClickListener(v -> finish());
        root.addView(closeButton, btnParams);

        TopAppBar.addScrollingBody(page, root);
        UiHelper.notifyNewRootView(this);

        inputManager = (InputManager) getSystemService(Context.INPUT_SERVICE);
        if (inputManager != null) {
            inputManager.registerInputDeviceListener(this, handler);
        }
        usbBound = bindService(new Intent(this, UsbDriverService.class), usbConnection, Context.BIND_AUTO_CREATE);
        selectInitialController();
        render();
        primaryButton.requestFocus();
    }

    @Override
    protected void onDestroy() {
        if (inputManager != null) {
            inputManager.unregisterInputDeviceListener(this);
        }
        if (usbBinder != null) {
            usbBinder.setListener(null);
            usbBinder.stop();
            usbBinder = null;
        }
        if (usbBound) {
            unbindService(usbConnection);
            usbBound = false;
        }
        handler.removeCallbacksAndMessages(null);
        activeUsbControllerId = -1;
        super.onDestroy();
    }

    private void selectInitialController() {
        for (int id : InputDevice.getDeviceIds()) {
            InputDevice dev = InputDevice.getDevice(id);
            if (dev != null && !dev.isVirtual()
                    && (dev.getSources() & InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD) {
                selectInputDevice(dev);
                return;
            }
        }
    }

    private void selectInputDevice(InputDevice dev) {
        if (device != null && device.getId() == dev.getId()) {
            return;
        }
        usbController = null;
        activeUsbControllerId = -1;
        lastUsbButtons = 0;
        clearPendingUsbState();
        device = dev;
        Set<Integer> axes = new TreeSet<>();
        for (InputDevice.MotionRange range : dev.getMotionRanges()) {
            if ((range.getSource() & InputDevice.SOURCE_CLASS_JOYSTICK) != 0) {
                axes.add(range.getAxis());
            }
        }
        boolean nonStandardDs4 = dev.getVendorId() == 0x054c && dev.hasKeys(KeyEvent.KEYCODE_BUTTON_C)[0];
        layout = ControllerTestModel.layout(axes, nonStandardDs4);
        savedCalibration = GamepadStickCalibration.load(this, dev.getVendorId(), dev.getProductId(),
                dev.getName(), dev.getDescriptor());
        restartWizard();
        if (primaryButton != null && primaryButton.isEnabled()) {
            primaryButton.requestFocus();
        }
    }

    private void selectUsbController(AbstractController controller) {
        if (usbController == controller) {
            return;
        }
        device = null;
        usbController = controller;
        activeUsbControllerId = controller.getControllerId();
        lastUsbButtons = 0;
        clearPendingUsbState();
        savedCalibration = GamepadStickCalibration.load(this, controller.getVendorId(),
                controller.getProductId(), null, null);
        restartWizard();
        if (primaryButton != null && primaryButton.isEnabled()) {
            primaryButton.requestFocus();
        }
    }

    private void restartWizard() {
        currentStep = STEP_CENTER;
        sampler.reset();
        rawLx = rawLy = rawRx = rawRy = 0f;
        hasSignal = false;
        render();
    }

    private void onPrimaryAction() {
        if (!hasController()) {
            return;
        }
        if (currentStep == STEP_CENTER) {
            sampler.commitCenter(rawLx, rawLy, rawRx, rawRy);
            currentStep = STEP_RANGE;
            render();
        } else {
            GamepadStickCalibration built = sampler.build();
            saveForActiveController(built);
            savedCalibration = built;
            Toast.makeText(this, R.string.stick_calibration_saved, Toast.LENGTH_SHORT).show();
            currentStep = STEP_CENTER;
            sampler.reset();
            render();
        }
    }

    private void onResetAction() {
        if (!hasController()) {
            return;
        }
        clearForActiveController();
        savedCalibration = GamepadStickCalibration.IDENTITY;
        sampler.reset();
        currentStep = STEP_CENTER;
        Toast.makeText(this, R.string.stick_calibration_reset_done, Toast.LENGTH_SHORT).show();
        render();
    }

    private boolean hasController() {
        return device != null || usbController != null;
    }

    private void saveForActiveController(GamepadStickCalibration calibration) {
        if (usbController != null) {
            calibration.save(this, usbController.getVendorId(), usbController.getProductId(),
                    null, null);
        } else if (device != null) {
            calibration.save(this, device.getVendorId(), device.getProductId(),
                    device.getName(), device.getDescriptor());
        }
    }

    private void clearForActiveController() {
        if (usbController != null) {
            GamepadStickCalibration.clear(this, usbController.getVendorId(), usbController.getProductId(),
                    null, null);
        } else if (device != null) {
            GamepadStickCalibration.clear(this, device.getVendorId(), device.getProductId(),
                    device.getName(), device.getDescriptor());
        }
    }

    private void recordSample(float lx, float ly, float rx, float ry) {
        recordSample(lx, ly, rx, ry, true);
    }

    private void recordSample(float lx, float ly, float rx, float ry, boolean scheduleRender) {
        boolean firstSignal = !hasSignal;
        rawLx = lx;
        rawLy = ly;
        rawRx = rx;
        rawRy = ry;
        hasSignal = true;
        if (currentStep == STEP_CENTER) {
            sampler.addCenterSample(lx, ly, rx, ry);
        } else {
            sampler.addRangeSample(lx, ly, rx, ry);
        }
        if (scheduleRender) {
            if (firstSignal) {
                render();
            } else {
                scheduleRender();
            }
        }
    }

    private void scheduleRender() {
        long now = SystemClock.uptimeMillis();
        long elapsed = now - lastRenderUptimeMs;
        if (elapsed >= RENDER_INTERVAL_MS) {
            render();
            return;
        }
        if (!renderScheduled) {
            renderScheduled = true;
            handler.postAtTime(deferredRender, lastRenderUptimeMs + RENDER_INTERVAL_MS);
        }
    }

    private void runDeferredRender() {
        renderScheduled = false;
        if (!isFinishing() && !isDestroyed()) {
            render();
        }
    }

    private void render() {
        renderScheduled = false;
        handler.removeCallbacks(deferredRender);
        lastRenderUptimeMs = SystemClock.uptimeMillis();

        String deviceLabel;
        if (usbController != null) {
            deviceLabel = String.format(Locale.US, "USB %04X:%04X",
                    usbController.getVendorId(), usbController.getProductId());
        } else if (device != null) {
            deviceLabel = device.getName();
        } else {
            deviceLabel = getString(R.string.stick_calibration_waiting);
        }
        if (!deviceLabel.equals(renderedDeviceLabel)) {
            renderedDeviceLabel = deviceLabel;
            deviceView.setText(deviceLabel);
        }

        boolean active = hasController();
        if (renderedActive == null || renderedActive != active) {
            renderedActive = active;
            primaryButton.setEnabled(active);
            resetButton.setEnabled(active);
        }

        if (renderedStep != currentStep) {
            renderedStep = currentStep;
            if (currentStep == STEP_CENTER) {
                stepBadgeView.setText(R.string.stick_calibration_step_center_badge);
                stepHelpView.setText(R.string.stick_calibration_step_center_help);
                primaryButton.setText(R.string.stick_calibration_capture_center);
            } else {
                stepBadgeView.setText(R.string.stick_calibration_step_range_badge);
                stepHelpView.setText(R.string.stick_calibration_step_range_help);
                primaryButton.setText(R.string.stick_calibration_save);
            }
        }

        GamepadStickCalibration preview = currentStep == STEP_RANGE ? sampler.build() : savedCalibration;
        float calLx = preview.normalizeLeftX(rawLx);
        float calLy = preview.normalizeLeftY(rawLy);
        float calRx = preview.normalizeRightX(rawRx);
        float calRy = preview.normalizeRightY(rawRy);

        float cLx = currentStep == STEP_RANGE ? sampler.centerLx()
                : (sampler.centerSampleCount() > 0 ? sampler.centerLx() : savedCalibration.leftX.center);
        float cLy = currentStep == STEP_RANGE ? sampler.centerLy()
                : (sampler.centerSampleCount() > 0 ? sampler.centerLy() : savedCalibration.leftY.center);
        float cRx = currentStep == STEP_RANGE ? sampler.centerRx()
                : (sampler.centerSampleCount() > 0 ? sampler.centerRx() : savedCalibration.rightX.center);
        float cRy = currentStep == STEP_RANGE ? sampler.centerRy()
                : (sampler.centerSampleCount() > 0 ? sampler.centerRy() : savedCalibration.rightY.center);

        float minLx = currentStep == STEP_RANGE ? sampler.minLx() : savedCalibration.leftX.min;
        float maxLx = currentStep == STEP_RANGE ? sampler.maxLx() : savedCalibration.leftX.max;
        float minLy = currentStep == STEP_RANGE ? sampler.minLy() : savedCalibration.leftY.min;
        float maxLy = currentStep == STEP_RANGE ? sampler.maxLy() : savedCalibration.leftY.max;
        float minRx = currentStep == STEP_RANGE ? sampler.minRx() : savedCalibration.rightX.min;
        float maxRx = currentStep == STEP_RANGE ? sampler.maxRx() : savedCalibration.rightX.max;
        float minRy = currentStep == STEP_RANGE ? sampler.minRy() : savedCalibration.rightY.min;
        float maxRy = currentStep == STEP_RANGE ? sampler.maxRy() : savedCalibration.rightY.max;

        stickView.updateState(rawLx, rawLy, rawRx, rawRy, calLx, calLy, calRx, calRy,
                cLx, cLy, cRx, cRy, minLx, maxLx, minLy, maxLy, minRx, maxRx, minRy, maxRy,
                currentStep == STEP_RANGE || savedCalibration.isCalibrated());

        String nextReadout;
        if (!hasSignal && !active) {
            nextReadout = getString(R.string.stick_calibration_waiting);
        } else {
            nextReadout = String.format(Locale.US,
                    "LS raw (%+.3f, %+.3f) -> cal (%+.3f, %+.3f)\n"
                            + "   center (%+.3f, %+.3f)  X [%+.2f..%+.2f]  Y [%+.2f..%+.2f]\n"
                            + "RS raw (%+.3f, %+.3f) -> cal (%+.3f, %+.3f)\n"
                            + "   center (%+.3f, %+.3f)  X [%+.2f..%+.2f]  Y [%+.2f..%+.2f]",
                    rawLx, rawLy, calLx, calLy, cLx, cLy, minLx, maxLx, minLy, maxLy,
                    rawRx, rawRy, calRx, calRy, cRx, cRy, minRx, maxRx, minRy, maxRy);
        }
        if (!nextReadout.equals(renderedReadout)) {
            renderedReadout = nextReadout;
            readoutView.setText(nextReadout);
        }
    }

    @Override
    public boolean dispatchGenericMotionEvent(MotionEvent event) {
        if ((event.getSource() & InputDevice.SOURCE_JOYSTICK) != InputDevice.SOURCE_JOYSTICK
                || event.getAction() != MotionEvent.ACTION_MOVE) {
            return super.dispatchGenericMotionEvent(event);
        }
        InputDevice dev = event.getDevice();
        if (dev == null || dev.isVirtual()) {
            return super.dispatchGenericMotionEvent(event);
        }
        selectInputDevice(dev);
        int hat = ControllerTestModel.hatFlags(event.getAxisValue(MotionEvent.AXIS_HAT_X),
                event.getAxisValue(MotionEvent.AXIS_HAT_Y));
        if (hat != lastHat) {
            moveFocusForHat(hat & ~lastHat);
            lastHat = hat;
        }
        float lx = event.getAxisValue(MotionEvent.AXIS_X);
        float ly = event.getAxisValue(MotionEvent.AXIS_Y);
        float rx = layout.rightStickX != -1 ? event.getAxisValue(layout.rightStickX) : 0f;
        float ry = layout.rightStickY != -1 ? event.getAxisValue(layout.rightStickY) : 0f;
        recordSample(lx, ly, rx, ry);
        return true;
    }

    private void moveFocusForHat(int newlyPressed) {
        int direction;
        if ((newlyPressed & ControllerPacket.UP_FLAG) != 0) direction = View.FOCUS_UP;
        else if ((newlyPressed & ControllerPacket.DOWN_FLAG) != 0) direction = View.FOCUS_DOWN;
        else if ((newlyPressed & ControllerPacket.LEFT_FLAG) != 0) direction = View.FOCUS_LEFT;
        else if ((newlyPressed & ControllerPacket.RIGHT_FLAG) != 0) direction = View.FOCUS_RIGHT;
        else return;
        View focused = getCurrentFocus();
        if (focused == null) {
            getWindow().getDecorView().requestFocus(direction);
            return;
        }
        View next = focused.focusSearch(direction);
        if (next != null) {
            next.requestFocus(direction);
        }
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        if (event.getAction() == KeyEvent.ACTION_DOWN
                && event.getRepeatCount() == 0
                && (event.getKeyCode() == KeyEvent.KEYCODE_BUTTON_A
                || event.getKeyCode() == KeyEvent.KEYCODE_DPAD_CENTER)) {
            View focused = getCurrentFocus();
            if (focused != null && focused.isClickable()) {
                focused.performClick();
                return true;
            }
        }
        return super.dispatchKeyEvent(event);
    }

    @Override
    public void reportControllerTouch(int controllerId, byte eventType, int pointerId,
                                      float x, float y, float pressure) {
    }

    @Override
    public void reportControllerMotion(int controllerId, byte motionType, float x, float y, float z) {
    }

    @Override
    public void reportControllerBattery(int controllerId, byte state, byte percentage) {
    }

    @Override
    public void reportControllerState(int controllerId, int buttonFlags,
                                      float leftStickX, float leftStickY,
                                      float rightStickX, float rightStickY,
                                      float leftTrigger, float rightTrigger) {
        if (controllerId != activeUsbControllerId) {
            return;
        }
        synchronized (usbPendingLock) {
            pendingUsbControllerId = controllerId;
            pendingUsbButtons = buttonFlags;
            pendingUsbPressedEdges |= (buttonFlags & ~lastSeenUsbButtons);
            lastSeenUsbButtons = buttonFlags;
            pendingUsbLx = leftStickX;
            pendingUsbLy = leftStickY;
            pendingUsbRx = rightStickX;
            pendingUsbRy = rightStickY;
            if (!usbSamplePending) {
                pendingMinLx = pendingMaxLx = leftStickX;
                pendingMinLy = pendingMaxLy = leftStickY;
                pendingMinRx = pendingMaxRx = rightStickX;
                pendingMinRy = pendingMaxRy = rightStickY;
                usbSamplePending = true;
            } else {
                pendingMinLx = Math.min(pendingMinLx, leftStickX);
                pendingMaxLx = Math.max(pendingMaxLx, leftStickX);
                pendingMinLy = Math.min(pendingMinLy, leftStickY);
                pendingMaxLy = Math.max(pendingMaxLy, leftStickY);
                pendingMinRx = Math.min(pendingMinRx, rightStickX);
                pendingMaxRx = Math.max(pendingMaxRx, rightStickX);
                pendingMinRy = Math.min(pendingMinRy, rightStickY);
                pendingMaxRy = Math.max(pendingMaxRy, rightStickY);
            }
            if (!usbDrainPosted) {
                usbDrainPosted = true;
                handler.post(drainUsbSample);
            }
        }
    }

    private void clearPendingUsbState() {
        handler.removeCallbacks(drainUsbSample);
        synchronized (usbPendingLock) {
            usbSamplePending = false;
            usbDrainPosted = false;
            pendingUsbPressedEdges = 0;
            lastSeenUsbButtons = 0;
            pendingUsbButtons = 0;
        }
    }

    private void drainPendingUsbState() {
        int controllerId;
        int buttons;
        int pressedEdges;
        float lx, ly, rx, ry;
        float minLx, maxLx, minLy, maxLy, minRx, maxRx, minRy, maxRy;
        synchronized (usbPendingLock) {
            usbDrainPosted = false;
            if (!usbSamplePending) {
                return;
            }
            usbSamplePending = false;
            controllerId = pendingUsbControllerId;
            buttons = pendingUsbButtons;
            pressedEdges = pendingUsbPressedEdges;
            pendingUsbPressedEdges = 0;
            lx = pendingUsbLx;
            ly = pendingUsbLy;
            rx = pendingUsbRx;
            ry = pendingUsbRy;
            minLx = pendingMinLx;
            maxLx = pendingMaxLx;
            minLy = pendingMinLy;
            maxLy = pendingMaxLy;
            minRx = pendingMinRx;
            maxRx = pendingMaxRx;
            minRy = pendingMinRy;
            maxRy = pendingMaxRy;
        }
        if (isFinishing() || isDestroyed()) {
            return;
        }
        if (usbController == null || usbController.getControllerId() != controllerId) {
            return;
        }
        if (currentStep == STEP_RANGE) {
            sampler.addRangeSample(minLx, minLy, minRx, minRy);
            sampler.addRangeSample(maxLx, maxLy, maxRx, maxRy);
        }
        boolean stepChangedBeforeButtons = (pressedEdges != 0);
        recordSample(lx, ly, rx, ry, !stepChangedBeforeButtons);
        handleUsbButtons(buttons | pressedEdges);
        lastUsbButtons = buttons;
        if (stepChangedBeforeButtons && !isFinishing() && !isDestroyed()) {
            scheduleRender();
        }
    }

    /**
     * Edge-triggered USB gamepad navigation for devices claimed by {@link UsbDriverService}
     * (where Android's kernel input driver is detached and {@link #dispatchKeyEvent} receives no
     * gamepad events).
     */
    void handleUsbButtons(int buttonFlags) {
        int newlyPressed = buttonFlags & ~lastUsbButtons;
        lastUsbButtons = buttonFlags;
        if (newlyPressed == 0) {
            return;
        }
        int dpadMask = ControllerPacket.UP_FLAG | ControllerPacket.DOWN_FLAG
                | ControllerPacket.LEFT_FLAG | ControllerPacket.RIGHT_FLAG;
        if ((newlyPressed & dpadMask) != 0) {
            moveFocusForHat(newlyPressed & dpadMask);
        }
        if ((newlyPressed & ControllerPacket.A_FLAG) != 0) {
            View focused = getCurrentFocus();
            if (focused != null && focused.isClickable()) {
                focused.performClick();
            } else if (primaryButton != null && primaryButton.isEnabled()) {
                onPrimaryAction();
            }
        } else if ((newlyPressed & ControllerPacket.PLAY_FLAG) != 0) {
            if (primaryButton != null && primaryButton.isEnabled()) {
                onPrimaryAction();
            }
        } else if ((newlyPressed & (ControllerPacket.B_FLAG | ControllerPacket.BACK_FLAG)) != 0) {
            if (currentStep == STEP_RANGE) {
                restartWizard();
            } else {
                finish();
            }
        }
    }

    int currentStepForTest() {
        return currentStep;
    }

    @Override
    public void deviceAdded(AbstractController controller) {
        handler.post(() -> {
            if (!isFinishing() && !isDestroyed()) {
                selectUsbController(controller);
            }
        });
    }

    @Override
    public void deviceRemoved(AbstractController controller) {
        handler.post(() -> {
            if (usbController == controller) {
                usbController = null;
                activeUsbControllerId = -1;
                lastUsbButtons = 0;
                clearPendingUsbState();
                restartWizard();
                selectInitialController();
            }
        });
    }

    @Override
    public void onInputDeviceAdded(int deviceId) {
        if (!hasController()) {
            InputDevice dev = InputDevice.getDevice(deviceId);
            if (dev != null && !dev.isVirtual()
                    && (dev.getSources() & InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD) {
                selectInputDevice(dev);
            }
        }
    }

    @Override
    public void onInputDeviceRemoved(int deviceId) {
        if (device != null && device.getId() == deviceId) {
            device = null;
            restartWizard();
            selectInitialController();
        }
    }

    @Override
    public void onInputDeviceChanged(int deviceId) {
    }
}
