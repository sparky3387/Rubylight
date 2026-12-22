/**
 * Regression tests for AAU-38 ({@link StreamSettingsChrome}), AAU-41 ({@link AddComputerManually}),
 * AAU-42 ({@link HostFrontendExporter}), and AAU-45 ({@link StickCalibrationActivity}).
 */
package com.limelight.preferences;

import android.app.Application;
import android.content.Intent;
import android.os.Bundle;
import android.os.Looper;
import android.widget.EditText;

import androidx.appcompat.app.AlertDialog;

import com.google.android.material.textfield.TextInputLayout;
import com.limelight.PcViewLifecycleTest;
import com.limelight.R;
import com.limelight.binding.input.GamepadStickCalibration;
import com.limelight.binding.input.driver.AbstractController;
import com.limelight.binding.video.MediaCodecDecoderRenderer;
import com.limelight.nvstream.input.ControllerPacket;
import com.limelight.utils.FrontendLauncher;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.Shadows;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowDialog;
import org.robolectric.util.ReflectionHelpers;

import java.io.File;
import java.lang.reflect.Constructor;
import java.util.Map;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 33, application = Application.class,
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class PreferencesMediumFixesTest {
    public static final class NoBindAddComputerManually extends AddComputerManually {
        @Override
        public boolean bindService(Intent service, android.content.ServiceConnection conn, int flags) {
            return false;
        }
    }

    private static final class BurstUsbPad extends AbstractController {
        BurstUsbPad(int id) {
            super(id, null, 0x045e, 0x0b12);
        }
        @Override public boolean start() { return true; }
        @Override public void stop() { }
        @Override public void rumble(short low, short high) { }
        @Override public void rumbleTriggers(short left, short right) { }
    }

    @Test
    public void addComputerManuallyAcceptsUnderscoreHostnamesInSubmitValidation() {
        try (ActivityController<NoBindAddComputerManually> controller =
                     Robolectric.buildActivity(NoBindAddComputerManually.class).setup().visible()) {
            NoBindAddComputerManually activity = controller.get();
            EditText hostText = activity.findViewById(R.id.hostTextView);
            TextInputLayout hostInput = ReflectionHelpers.getField(activity, "hostInput");
            android.view.View addButton = activity.findViewById(R.id.addPcButton);

            hostText.setText("gaming_pc");
            addButton.performClick();
            assertEquals("Valid underscore hostname should pass parseHostInput and reach service check",
                    activity.getString(R.string.add_pc_service_unavailable),
                    String.valueOf(hostInput.getError()));

            hostText.setText("my_pc:47989");
            addButton.performClick();
            assertEquals(activity.getString(R.string.add_pc_service_unavailable),
                    String.valueOf(hostInput.getError()));

            hostText.setText("bad host");
            addButton.performClick();
            assertEquals(activity.getString(R.string.add_pc_address_error),
                    String.valueOf(hostInput.getError()));
        }
    }

    @Test
    public void hostFrontendExporterDeliversPendingResultAfterActivityRecreation() throws Exception {
        Intent intent = new Intent(RuntimeEnvironment.getApplication(), HostStreamSettings.class)
                .putExtra("host_uuid", "fe-host-uuid")
                .putExtra("host_name", "FE-Host");
        try (ActivityController<HostStreamSettings> c1 =
                     Robolectric.buildActivity(HostStreamSettings.class, intent).setup().visible();
             ActivityController<HostStreamSettings> c2 =
                     Robolectric.buildActivity(HostStreamSettings.class, intent).setup().visible()) {
            HostStreamSettings oldAct = c1.get();
            HostStreamSettings newAct = c2.get();
            HostFrontendExporter oldExporter = new HostFrontendExporter(oldAct, () -> {});
            oldExporter.bind();
            c1.pause().stop().destroy();
            oldExporter.destroy();

            Map<String, Object> pending = ReflectionHelpers.getStaticField(
                    HostFrontendExporter.class, "PENDING_RESULTS");
            Class<?> pendingCls = Class.forName(
                    "com.limelight.preferences.HostFrontendExporter$PendingResult");
            Constructor<?> ctor = pendingCls.getDeclaredConstructor(
                    FrontendLauncher.class, String.class, boolean.class);
            ctor.setAccessible(true);
            pending.put("fe-host-uuid", ctor.newInstance(FrontendLauncher.ES_DE, "Export failed", false));

            HostFrontendExporter newExporter = new HostFrontendExporter(newAct, () -> {});
            Bundle state = new Bundle();
            state.putBoolean("exporting", false);
            newExporter.restoreState(state);
            Shadows.shadowOf(Looper.getMainLooper()).idle();

            assertFalse("Pending export result must be drained once new exporter binds",
                    pending.containsKey("fe-host-uuid"));
            AlertDialog shown = (AlertDialog) ShadowDialog.getLatestDialog();
            assertNotNull("Expected buffered failure dialog on recreated activity", shown);
            assertTrue(shown.isShowing());
            newExporter.destroy();
        }
    }

    @Test
    public void stickCalibrationCoalescesRapidUsbBurstWhilePreservingRangeAndButtonEdges() {
        BurstUsbPad pad = new BurstUsbPad(12);
        try (ActivityController<StickCalibrationActivity> controller =
                     Robolectric.buildActivity(StickCalibrationActivity.class).setup()) {
            StickCalibrationActivity activity = controller.get();
            activity.deviceAdded(pad);
            Shadows.shadowOf(Looper.getMainLooper()).idle();

            // Advance from center to range step.
            activity.reportControllerState(12, ControllerPacket.A_FLAG, 0f, 0f, 0f, 0f, 0f, 0f);
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertEquals(1, activity.currentStepForTest());

            // Blast rapid consecutive USB axis updates in a single batch; min/max extremes must survive coalescing.
            activity.reportControllerState(12, 0, -0.96f, 0.94f, 0f, 0f, 0f, 0f);
            activity.reportControllerState(12, 0, 0.0f, 0.0f, 0f, 0f, 0f, 0f);
            activity.reportControllerState(12, 0, 0.95f, -0.93f, 0f, 0f, 0f, 0f);
            activity.reportControllerState(12, ControllerPacket.PLAY_FLAG, 0.1f, -0.1f, 0f, 0f, 0f, 0f);
            Shadows.shadowOf(Looper.getMainLooper()).idle();

            assertEquals("Button edge (Start) must be processed cleanly after burst",
                    0, activity.currentStepForTest());
            GamepadStickCalibration saved = GamepadStickCalibration.load(
                    RuntimeEnvironment.getApplication(), 0x045e, 0x0b12, null, null);
            assertTrue("Extreme stick samples from burst must be preserved after coalescing",
                    saved.isCalibrated());
        } finally {
            GamepadStickCalibration.clear(RuntimeEnvironment.getApplication(), 0x045e, 0x0b12, null, null);
        }
    }

    @Test
    @Config(qualifiers = "television")
    public void streamSettingsChromeDialogsDismissSafelyOnActivityDestroy() throws Exception {
        File csv = null;
        try (ActivityController<StreamSettings> controller =
                     Robolectric.buildActivity(StreamSettings.class).setup().visible()) {
            StreamSettings activity = controller.get();
            csv = new File(activity.getFilesDir(), MediaCodecDecoderRenderer.LATENCY_CSV_NAME);
            assertTrue(csv.exists() || csv.createNewFile());
            StreamSettingsChrome chrome = ReflectionHelpers.getField(activity, "ui");
            assertNotNull(chrome);
            chrome.exportLatencyCsv();
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            AlertDialog dialog = (AlertDialog) ShadowDialog.getLatestDialog();
            assertNotNull(dialog);
            assertTrue(dialog.isShowing());

            controller.pause().stop().destroy();
            assertFalse("UiHelper.showDialog must dismiss StreamSettingsChrome dialog on destroy",
                    dialog.isShowing());
        } finally {
            if (csv != null) csv.delete();
        }
    }
}
