/**
 * Regression tests for AAU-33, AAU-34, and AAU-38 across {@link AppView}, {@link AppViewMenu},
 * {@link AppViewChrome}, {@link PcView}, and {@link PcViewActions}: UI-thread confinement,
 * volatile cross-thread state, unified sheet tracking without async suspend clobbering, and
 * {@code onDestroy()} sheet dismissal.
 */
package com.limelight;

import android.app.Application;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.os.Looper;
import android.view.View;

import com.limelight.grid.AppGridAdapter;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.preferences.PreferenceConfiguration;
import com.limelight.ui.ActionSheet;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.Shadows;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.lang.reflect.Modifier;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 28, application = Application.class,
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class AppViewMenuAndStateTest {
    @Test
    public void appViewCrossThreadStateFieldsAreVolatile() throws NoSuchFieldException {
        for (String field : new String[] {"computer", "lastRawApplist", "hostRunningGame", "suspendGridUpdates"}) {
            assertTrue(field + " must be volatile",
                    Modifier.isVolatile(AppView.class.getDeclaredField(field).getModifiers()));
        }
    }

    @Test
    public void appViewMenuPreservesSuspendGridUpdatesAcrossProfilePickerTransitionAndDismissesOnDestroy() {
        Intent intent = new Intent(RuntimeEnvironment.getApplication(), AppViewLifecycleTest.Library.class)
                .putExtra(AppView.UUID_EXTRA, "menu-host")
                .putExtra(AppView.NAME_EXTRA, "MenuHost");
        try (ActivityController<AppViewLifecycleTest.Library> controller =
                     Robolectric.buildActivity(AppViewLifecycleTest.Library.class, intent).setup()) {
            AppViewLifecycleTest.Library activity = controller.get();
            ComputerDetails computer = new ComputerDetails();
            computer.uuid = "menu-host";
            computer.name = "MenuHost";
            computer.state = ComputerDetails.State.ONLINE;
            ReflectionHelpers.setField(activity, "computer", computer);
            AppGridAdapter adapter = new AppGridAdapter(
                    activity, PreferenceConfiguration.readPreferences(activity), computer, "u", false);
            ReflectionHelpers.setField(activity, "appGridAdapter", adapter);

            AppViewMenu menu = ReflectionHelpers.getField(activity, "viewMenu");
            AppViewChrome chrome = ReflectionHelpers.getField(activity, "viewChrome");
            assertNotNull(chrome);

            AppView.AppObject appObj = new AppView.AppObject(new NvApp("Halo", 101, false));
            menu.showAppMenu(appObj, new View(activity));
            ActionSheet firstSheet = ReflectionHelpers.getField(menu, "activeSheet");
            assertNotNull(firstSheet);
            assertTrue(firstSheet.isShowing());
            assertTrue(activity.suspendGridUpdates);

            // Simulate transitioning to a nested profile sheet while the old sheet dismiss callback fires later.
            ActionSheet picker = new ActionSheet(activity, "Profiles");
            ReflectionHelpers.setField(menu, "activeSheet", picker);
            picker.setOnDismissListener(d -> {
                if (ReflectionHelpers.getField(menu, "activeSheet") == picker) {
                    ReflectionHelpers.setField(menu, "activeSheet", null);
                    activity.suspendGridUpdates = false;
                }
            });
            picker.show();
            firstSheet.dismiss();
            Shadows.shadowOf(Looper.getMainLooper()).idle();

            assertSame("First sheet dismiss must not clear nested activeSheet",
                    picker, ReflectionHelpers.getField(menu, "activeSheet"));
            assertTrue("suspendGridUpdates must stay true while nested picker is open",
                    activity.suspendGridUpdates);

            controller.pause().stop().destroy();
            assertNull("onDestroy must clear activeSheet", ReflectionHelpers.getField(menu, "activeSheet"));
            assertFalse("nested picker must be dismissed on destroy", picker.isShowing());
            assertNull("AppViewChrome libraryMenu must stay null/dismissed on destroy",
                    ReflectionHelpers.getField(chrome, "libraryMenu"));
        }
    }

    @Test
    public void pcViewActionsAddPcSheetIsDismissedOnPcViewDestroy() {
        Application app = RuntimeEnvironment.getApplication();
        Shadows.shadowOf(app.getPackageManager()).setSystemFeature(PackageManager.FEATURE_CAMERA_ANY, true);
        try (ActivityController<PcViewLifecycleTest.Library> controller =
                     Robolectric.buildActivity(PcViewLifecycleTest.Library.class).setup()) {
            PcViewLifecycleTest.Library activity = controller.get();
            PcViewActions actions = new PcViewActions(activity);
            actions.offerAddPc();
            Shadows.shadowOf(Looper.getMainLooper()).idle();

            ActionSheet addSheet = ReflectionHelpers.getField(activity, "addPcSheet");
            assertNotNull(addSheet);
            assertTrue(addSheet.isShowing());

            controller.pause().stop().destroy();
            assertNull("PcView.onDestroy must dismiss and clear addPcSheet",
                    ReflectionHelpers.getField(activity, "addPcSheet"));
            assertFalse(addSheet.isShowing());
        }
    }
}
