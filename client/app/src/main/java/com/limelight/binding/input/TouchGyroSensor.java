/** One opted-in Android Look zone. Only sensor event copying runs off the main thread. */
package com.limelight.binding.input;

import android.hardware.Sensor;
import android.hardware.SensorEvent;
import android.hardware.SensorEventListener;
import android.os.SystemClock;
import android.view.View;
import android.widget.Toast;

import com.limelight.R;

import java.util.HashSet;
import java.util.Set;
import java.util.function.BooleanSupplier;

public final class TouchGyroSensor {
    public interface Output {
        void sample(long timestamp, int rotation, float x, float y);
        void reset();
    }

    public static final long STALE_NS = 100_000_000L;
    private final ControllerHandler handler;
    private final View view;
    private final BooleanSupplier allowed;
    private final Output output;
    private final boolean always, stick;
    private final Set<View> held = new HashSet<>();
    private boolean visible;
    private int notice;
    private Listener listener;

    public TouchGyroSensor(ControllerHandler handler, View view, BooleanSupplier allowed,
                           Output output, boolean always, boolean stick) {
        this.handler = handler;
        this.view = view;
        this.allowed = allowed;
        this.output = output;
        this.always = always;
        this.stick = stick;
        handler.motion.localAim = this;
    }

    public void contact(View button, boolean down) {
        if (down ? held.add(button) : held.remove(button)) refresh();
    }

    public void setVisible(boolean visible) {
        this.visible = visible;
        refresh();
    }

    public void close() {
        setVisible(false);
        if (handler.motion.localAim == this) handler.motion.localAim = null;
    }

    private boolean playing() {
        return visible && handler.motion.localAim == this && !handler.stopped && handler.inputEnabled
                && handler.sensorsEnabled && handler.padCapture == null
                && allowed.getAsBoolean() && (!stick || handler.conn.canSendControllerInput())
                && view.isShown() && view.getDisplay() != null;
    }

    void cancel() {
        held.clear();
        stop();
    }

    public void refresh() {
        if (!playing()) {
            cancel();
            return;
        }
        int rotation = view.getDisplay().getRotation();
        if (listener != null && listener.rotation != rotation) {
            cancel();
        }
        if (!always && held.isEmpty()) {
            stop();
            return;
        }
        if (handler.motion.forwardingDeviceGyro()) {
            stop();
            explain(R.string.touch_gyro_forwarded);
            return;
        }
        if (listener != null) return;
        try {
            Sensor sensor = ControllerMotionBridge.findGyroscopeSensor(handler.deviceSensorManager);
            if (sensor != null) {
                Listener next = new Listener(rotation, sensor.getType() == Sensor.TYPE_GYROSCOPE_UNCALIBRATED);
                if (handler.motionSensorThread.register(handler.deviceSensorManager, sensor, next, 10_000)) {
                    listener = next;
                    notice = 0;
                    return;
                }
            }
        } catch (SecurityException | IllegalArgumentException ignored) {
            // This device or profile disallows access.
        }
        explain(R.string.touch_gyro_unavailable);
    }

    private void explain(int reason) {
        if (notice != reason) Toast.makeText(view.getContext(), reason, Toast.LENGTH_LONG).show();
        notice = reason;
    }

    private void stop() {
        if (listener == null) return;
        Listener old = listener;
        listener = null;
        handler.mainThreadHandler.removeCallbacks(old);
        handler.deviceSensorManager.unregisterListener(old);
        output.reset();
    }

    // The listener identity is the generation. A delayed event from a previous hold, rotation
    // or layout cannot start the new generation, even if the same sensor is registered again.
    private final class Listener implements SensorEventListener, Runnable {
        final int rotation;
        final boolean uncalibrated;
        final long started = SystemClock.elapsedRealtimeNanos();
        long deadline;

        Listener(int rotation, boolean uncalibrated) {
            this.rotation = rotation;
            this.uncalibrated = uncalibrated;
        }

        @Override public void onAccuracyChanged(Sensor sensor, int accuracy) {}

        @Override public void onSensorChanged(SensorEvent event) {
            long time = event.timestamp;
            float[] values = event.values;
            boolean usable = values.length >= (uncalibrated ? 6 : 3) && Float.isFinite(values[2]);
            float x = usable ? values[0] - (uncalibrated ? values[3] : 0) : Float.NaN;
            float y = usable ? values[1] - (uncalibrated ? values[4] : 0) : Float.NaN;
            handler.mainThreadHandler.post(() -> deliver(time, x, y));
        }

        void deliver(long time, float x, float y) {
            if (listener != this) return;
            if (!playing() || handler.motion.forwardingDeviceGyro() || view.getDisplay().getRotation() != rotation) {
                refresh();
                return;
            }
            long now = SystemClock.elapsedRealtimeNanos();
            if (time < started || time > now || now - time >= STALE_NS) {
                output.reset();
                return;
            }
            boolean schedule = deadline == 0;
            deadline = time + STALE_NS;
            output.sample(time, rotation, x, y);
            if (schedule) run();
        }

        @Override public void run() {
            if (listener != this) return;
            long left = deadline - SystemClock.elapsedRealtimeNanos();
            if (left > 0) {
                handler.mainThreadHandler.postDelayed(this, (left + 999_999) / 1_000_000);
            } else {
                deadline = 0;
                output.reset();
                refresh();
            }
        }
    }
}
