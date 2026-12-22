/**
 * Regression tests for AAU-35 verifying safe dialog dismissal on a destroyed {@link android.app.Activity}
 * and graceful handling when install-permission settings cannot be launched in {@link UpdateFlow}.
 */
package com.limelight.update;

import android.app.Activity;
import android.app.Application;
import android.content.ActivityNotFoundException;
import android.content.DialogInterface;
import android.content.Intent;
import android.os.Build;
import android.os.Looper;

import androidx.appcompat.app.AlertDialog;
import androidx.appcompat.app.AppCompatActivity;

import com.limelight.R;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.Shadows;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowDialog;
import org.robolectric.util.ReflectionHelpers;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = Build.VERSION_CODES.O, application = Application.class)
public class UpdateFlowSafetyTest {
    public static final class MissingSettingsScreen extends AppCompatActivity {
        @Override
        protected void onCreate(android.os.Bundle savedInstanceState) {
            setTheme(R.style.AppTheme);
            super.onCreate(savedInstanceState);
        }

        @Override
        public void startActivity(Intent intent) {
            throw new ActivityNotFoundException("No settings activity available");
        }
    }

    @Test
    public void dismissProgressSafelySkipsDestroyedActivityWithoutCrashing() {
        try (ActivityController<MissingSettingsScreen> controller =
                     Robolectric.buildActivity(MissingSettingsScreen.class).setup()) {
            Activity activity = controller.get();
            UpdateFlow.DownloadDialog dialog = UpdateFlow.downloadDialog(activity, "7.0.2", () -> {});
            AlertDialog progress = dialog.dialog;
            progress.show();
            assertTrue(progress.isShowing());

            controller.pause().stop().destroy();
            assertTrue(activity.isDestroyed());

            ReflectionHelpers.callStaticMethod(UpdateFlow.class, "dismissProgressSafely",
                    ReflectionHelpers.ClassParameter.from(Activity.class, activity),
                    ReflectionHelpers.ClassParameter.from(AlertDialog.class, progress));
            Shadows.shadowOf(Looper.getMainLooper()).idle();
        }
    }

    @Test
    public void unknownSourcesPromptShowsErrorInsteadOfCrashingWhenSettingsUnavailable() {
        try (ActivityController<MissingSettingsScreen> controller =
                     Robolectric.buildActivity(MissingSettingsScreen.class).setup()) {
            MissingSettingsScreen activity = controller.get();
            ReleaseInfo release = new ReleaseInfo(
                    "v7.0.2", "notes", false, false, java.util.Collections.emptyList());
            // On SDK 26+ without canRequestPackageInstalls(), startUpdate opens the unknown-sources dialog.
            Shadows.shadowOf(activity.getPackageManager()).setCanRequestPackageInstalls(false);

            ReflectionHelpers.callStaticMethod(UpdateFlow.class, "startUpdate",
                    ReflectionHelpers.ClassParameter.from(Activity.class, activity),
                    ReflectionHelpers.ClassParameter.from(ReleaseInfo.class, release));
            Shadows.shadowOf(Looper.getMainLooper()).idle();

            AlertDialog permissionDialog = (AlertDialog) ShadowDialog.getLatestDialog();
            assertNotNull("Expected unknown-sources permission dialog", permissionDialog);
            assertTrue(permissionDialog.isShowing());

            permissionDialog.getButton(DialogInterface.BUTTON_POSITIVE).performClick();
            Shadows.shadowOf(Looper.getMainLooper()).idle();

            AlertDialog fallbackError = (AlertDialog) ShadowDialog.getLatestDialog();
            assertNotNull("Expected fallback error dialog after ActivityNotFoundException", fallbackError);
            assertNotSame(permissionDialog, fallbackError);
            assertTrue(fallbackError.isShowing());
        }
    }
}
