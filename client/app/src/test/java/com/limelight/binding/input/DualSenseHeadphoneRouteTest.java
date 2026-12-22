package com.limelight.binding.input;

import android.app.Activity;
import android.app.Application;
import android.hardware.usb.UsbDevice;
import android.hardware.usb.UsbDeviceConnection;
import android.hardware.usb.UsbManager;

import com.limelight.binding.audio.AndroidAudioRenderer;
import com.limelight.binding.input.driver.DualSenseController;
import com.limelight.binding.input.driver.UsbDriverListener;
import com.limelight.binding.input.driver.UsbPads;
import com.limelight.nvstream.NvConnection;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.MoonBridge;
import com.limelight.preferences.PreferenceConfiguration;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.Implementation;
import org.robolectric.annotation.Implements;
import org.robolectric.shadow.api.Shadow;
import org.robolectric.util.ReflectionHelpers;

import java.lang.reflect.Constructor;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(
        sdk = 34,
        application = Application.class,
        shadows = DualSenseHeadphoneRouteTest.MoonBridgeWithUsbAudio.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class DualSenseHeadphoneRouteTest {
    @Implements(MoonBridge.class)
    public static class MoonBridgeWithUsbAudio extends com.limelight.PcViewLifecycleTest.NoNativeMoonBridge {
        @Implementation
        protected static boolean writeUsbHaptics(long handle, byte[] samples) {
            return true;
        }

        @Implementation
        protected static boolean hostSupportsControlMessage(int type) {
            return true;
        }
    }

    private static final class RecordingConnection extends NvConnection {
        RecordingConnection() {
            super(null, new ComputerDetails.AddressTuple("127.0.0.1", 47989), 47984, "test",
                    new StreamConfiguration.Builder().build(), null, null);
        }

        @Override public boolean canSendInput() { return true; }
        @Override public boolean canSendControllerInput() { return true; }
    }

    private static AutoCloseable newReadyDualSenseHaptics() throws Exception {
        Class<?> usbAudioClass = Class.forName("com.limelight.binding.input.driver.DualSenseUsbAudio");
        Constructor<?> usbAudioCtor = usbAudioClass.getDeclaredConstructor(
                UsbManager.class, UsbDevice.class, UsbDeviceConnection.class);
        usbAudioCtor.setAccessible(true);
        Object usbAudio = usbAudioCtor.newInstance(
                null, null, Shadow.newInstanceOf(UsbDeviceConnection.class));

        Class<?> hapticsClass = Class.forName("com.limelight.binding.input.driver.DualSenseHaptics");
        Constructor<?> hapticsCtor = hapticsClass.getDeclaredConstructor(
                usbAudioClass, java.util.function.Consumer.class);
        hapticsCtor.setAccessible(true);
        return (AutoCloseable) hapticsCtor.newInstance(
                usbAudio, (java.util.function.Consumer<Boolean>) ignored -> {});
    }

    @Test
    public void usbDualSenseWithoutHeadphonesDoesNotDefeatDirectAAudioOrActivateSink() throws Exception {
        try (ActivityController<Activity> activity = Robolectric.buildActivity(Activity.class).create()) {
            RecordingConnection conn = new RecordingConnection();
            ControllerHandler handler = new ControllerHandler(
                    activity.get(), conn, null, new PreferenceConfiguration());
            UsbDriverListener listener = new UsbDriverListener() {
                @Override public void reportControllerState(int id, int buttons, float lx, float ly,
                                                            float rx, float ry, float lt, float rt) {}
                @Override public void reportControllerTouch(int id, byte eventType, int pointerId,
                                                            float x, float y, float pressure) {}
                @Override public void reportControllerMotion(int id, byte motionType, float x, float y, float z) {}
                @Override public void reportControllerBattery(int id, byte state, byte percentage) {}
                @Override public void deviceRemoved(com.limelight.binding.input.driver.AbstractController dev) {}
                @Override public void deviceAdded(com.limelight.binding.input.driver.AbstractController dev) {}
            };

            UsbDevice device = UsbPads.dualSense("/dev/bus/usb/001/060");
            DualSenseController pad = new DualSenseController(
                    device, Shadow.newInstanceOf(UsbDeviceConnection.class), 60, listener, null);
            AutoCloseable haptics = newReadyDualSenseHaptics();
            try {
                ReflectionHelpers.setField(pad, "haptics", haptics);
                ReflectionHelpers.setField(pad, "capabilities",
                        (short) (MoonBridge.LI_CCAP_RUMBLE | MoonBridge.LI_CCAP_HAPTICS_PCM));
                pad.bindAudio(conn, 0);

                handler.waveformControllers.put((short) 0, pad);
                handler.refreshWaveformControllerSnapshot();

                AndroidAudioRenderer.HeadphoneSink sink = handler.headphoneAudioSink();
                AndroidAudioRenderer renderer = new AndroidAudioRenderer(null, false, sink);
                ReflectionHelpers.setField(renderer, "nativeAudio", 1L);
                ReflectionHelpers.setField(renderer, "channels", 2);
                ReflectionHelpers.setField(renderer, "sampleRate", 48000);
                ReflectionHelpers.setField(renderer, "trimHeadSamples", 0);

                // Attached USB DualSense with NO headphones plugged and NO audio negotiated
                // must keep headphoneSink inactive so stereo stays direct and surround skips downmix.
                assertFalse(pad.isHeadphoneAudioActive());
                assertFalse(sink.active());

                // Even after host negotiates audio channel, without 3.5mm jack plugged it stays inactive.
                byte[] negotiated = {1, 3, 0, 0, 3, 0, 0, 0};
                pad.controllerAudio(0x5535, negotiated);
                assertFalse(pad.isHeadphoneAudioActive());
                assertFalse(sink.active());

                // When headphones ARE plugged AND audio is negotiated, sink activates and direct defers (0).
                ReflectionHelpers.setField(pad, "headphonesConnected", true);
                ReflectionHelpers.callInstanceMethod(pad, "refreshHeadphoneAudioActive");
                assertTrue(pad.isHeadphoneAudioActive());
                assertTrue(sink.active());
                assertEquals(0, renderer.playDecodedAudioDirect(0x1234L, 480, 5));

                // Unplugging headphones immediately deactivates the headphone sink again.
                ReflectionHelpers.setField(pad, "headphonesConnected", false);
                ReflectionHelpers.callInstanceMethod(pad, "refreshHeadphoneAudioActive");
                assertFalse(pad.isHeadphoneAudioActive());
                assertFalse(sink.active());
            } finally {
                pad.stop();
                haptics.close();
                handler.destroy();
            }
        }
    }
}
