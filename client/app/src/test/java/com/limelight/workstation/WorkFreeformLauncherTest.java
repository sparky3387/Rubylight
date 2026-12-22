/** Offline tests for freeform application-window launching and switcher fallback. */
package com.limelight.workstation;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;
import static org.robolectric.Shadows.shadowOf;

import android.app.Application;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Rect;
import android.os.Bundle;
import android.widget.FrameLayout;

import androidx.appcompat.app.AppCompatActivity;

import com.limelight.R;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.Json;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;

import java.util.concurrent.atomic.AtomicBoolean;

/** Covers freeform capability detection, token-free intents and in-app switcher fallback. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class WorkFreeformLauncherTest {
    public static final class TestScreen extends AppCompatActivity {
        @Override
        protected void onCreate(Bundle savedInstanceState) {
            setTheme(R.style.AppTheme);
            super.onCreate(savedInstanceState);
            setContentView(new FrameLayout(this));
        }
    }

    private WorkHostState state() {
        NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
        ComputerDetails host = NativeApiFixtures.nativeHost("pc", "PC", true);
        HostEndpoint endpoint = HostEndpoint.of(host, "unique", NativeApiFixtures.crypto());
        WorkHostState state = new WorkHostState(new NativeApiClient(transport, endpoint),
                Runnable::run, Runnable::run);
        state.applyStatusJson(Json.parseObject(
                "{\"revision\":1,\"generation\":1,\"phase\":\"active\",\"ready\":true}"));
        return state;
    }

    @Test
    public void phonesAndHandheldsWithoutFreeformFallBackToInAppSwitcher() throws Exception {
        try (ActivityController<TestScreen> controller =
                     Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            shadowOf(activity.getPackageManager()).setSystemFeature(
                    PackageManager.FEATURE_FREEFORM_WINDOW_MANAGEMENT, false);
            assertFalse(WorkFreeformLauncher.isSupported(activity));
            assertFalse(WorkFreeformLauncher.canLaunchApplicationWindow(activity));
            assertFalse(WorkFreeformLauncher.launch(activity, 303, null));

            WorkWindowSwitcher switcher = new WorkWindowSwitcher(activity, state());
            AtomicBoolean fellBack = new AtomicBoolean();
            assertFalse(WorkFreeformLauncher.launchSurface(activity,
                    new WorkSessionBridge.Surface(1, WorkSessionBridge.SurfaceKind.APPLICATION,
                            303, WorkSessionBridge.Surface.NO_DISPLAY, 1280, 720, true),
                    new Rect(10, 20, 300, 400), () -> fellBack.set(true)));
            assertTrue(fellBack.get());

            assertFalse(WorkFreeformLauncher.launchOrSwitch(activity, 303, null, switcher));
            assertTrue("Switcher opens as the explicit fallback", switcher.isOpen());
        }
    }

    @Test
    public void freeformIntentIsExplicitScopedAndNeverCarriesAttachmentTokens() throws Exception {
        try (ActivityController<TestScreen> controller =
                     Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            Intent intent = WorkFreeformLauncher.freeformWindowIntent(activity, 8080);
            assertEquals(WorkWindowSwitcher.ACTION_WORK_APP_WINDOW, intent.getAction());
            assertEquals(activity.getPackageName(), intent.getPackage());
            assertEquals(8080L, intent.getLongExtra(WorkWindowSwitcher.EXTRA_APP_ID, 0L));
            String rendered = intent.toUri(Intent.URI_INTENT_SCHEME);
            assertFalse(rendered.contains("attachment"));
            assertTrue(intent.getExtras() == null || intent.getExtras().size() == 1);
        }
    }

    @Test
    public void nonApplicationSurfaceNeverLaunchesAFreeformWindow() throws Exception {
        try (ActivityController<TestScreen> controller =
                     Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            shadowOf(activity.getPackageManager()).setSystemFeature(
                    PackageManager.FEATURE_FREEFORM_WINDOW_MANAGEMENT, true);
            AtomicBoolean fellBack = new AtomicBoolean();
            assertFalse(WorkFreeformLauncher.launchSurface(activity,
                    new WorkSessionBridge.Surface(1, WorkSessionBridge.SurfaceKind.DISPLAY,
                            WorkSessionBridge.Surface.NO_APP, 10, 1920, 1080, true),
                    null, () -> fellBack.set(true)));
            assertTrue(fellBack.get());
            assertTrue(WorkFreeformLauncher.isSupported(activity));
        }
    }
}
