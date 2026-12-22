/** Whole-screen Home captures with scripted host replies and live UI actions. */
package com.limelight.console;

import static com.limelight.console.HomeEmptyStateTest.createHome;
import static com.limelight.console.HomeEmptyStateTest.label;
import static com.limelight.console.HomeEmptyStateTest.settle;
import static com.limelight.nativeapi.NativeApiFixtures.library;
import static com.limelight.nativeapi.NativeApiFixtures.nativeHost;
import static com.limelight.nativeapi.NativeApiFixtures.ok;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;
import static org.robolectric.Shadows.shadowOf;

import android.app.Application;
import android.content.Intent;
import android.graphics.Rect;
import android.os.Looper;
import android.preference.PreferenceManager;
import android.util.DisplayMetrics;
import android.view.KeyEvent;
import android.view.View;

import androidx.core.graphics.Insets;
import androidx.core.view.ViewCompat;
import androidx.core.view.WindowInsetsCompat;

import com.limelight.PcView;
import com.limelight.PcViewLifecycleTest;
import com.limelight.R;
import com.limelight.console.HomeEmptyStateTest.Home;
import com.limelight.nativeapi.KnownCapabilities;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.ui.AppTheme;
import com.limelight.ui.Motion;
import com.limelight.ui.ScreenShots;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.GraphicsMode;
import org.robolectric.shadows.ShadowDialog;
import org.robolectric.util.ReflectionHelpers;

import java.io.File;
import java.io.IOException;

@RunWith(RobolectricTestRunner.class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = 34, application = Application.class, shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class LibraryRecoveryPreviewTest extends HomeShellCase {
    private static final String PHONE = "w393dp-h851dp-port";
    private static final String TV = "w960dp-h540dp-land-television-night-xhdpi";
    private File directory;
    private ConsoleRig rig;

    @Before public void captures() throws IOException {
        directory = ScreenShots.directory("library");
        rig = new ConsoleRig(temporary.newFolder());
        rig.transport.reply("studio", "library", ok(library("empty")));
        HomeEmptyStateTest.repository = rig.repository;
    }

    @After public void closeRepository() {
        HomeEmptyStateTest.repository = null;
        if (rig != null) rig.close();
        KnownCapabilities.clear();
        RuntimeEnvironment.setFontScale(1f);
    }

    private void capture(Home screen, String name) throws IOException {
        DisplayMetrics size = screen.getResources().getDisplayMetrics();
        ScreenShots.capture(screen, size.widthPixels, size.heightPixels, new File(directory, name + ".png"));
    }

    private void showActions(Home screen, String name) throws IOException {
        capture(screen, name);
        View last = screen.findViewById(R.id.console_empty_hosts);
        last.requestRectangleOnScreen(new Rect(0, 0, last.getWidth(), last.getHeight()), true);
        capture(screen, name + "-actions");
        Rect visible = new Rect();
        assertTrue(last.getGlobalVisibleRect(visible));
        assertTrue(visible.height() >= last.getHeight());
    }

    private ComputerDetails wakeable() {
        ComputerDetails pc = nativeHost("studio", "Studio PC", false);
        pc.macAddress = "02:00:00:00:00:01";
        return pc;
    }

    @Test @Config(qualifiers = PHONE + "-night-xhdpi")
    public void noPcGoesToTheList() throws Exception {
        try (var controller = createHome()) {
            Home home = controller.get();
            settle(home);
            capture(home, "phone-no-pc");
            assertTrue(home.findViewById(R.id.console_empty_hosts).performClick());
            Intent intent = nextStarted(home);
            assertEquals(PcView.class.getName(), intent.getComponent().getClassName());
            assertTrue(intent.getBooleanExtra(HomeSettings.EXTRA_STAY, false));
        }
    }

    @Test @Config(qualifiers = "w412dp-h915dp-port-notnight-xhdpi")
    public void firstPairingIsStillEmptyAfterRefresh() throws Exception {
        SetupCard.offer(context, "studio", 0);
        try (var controller = createHome(nativeHost("studio", "Studio PC", true))) {
            Home home = controller.get();
            settle(home);
            assertEquals(home.getString(R.string.library_no_apps), label(home, R.id.app_list_status));
            capture(home, "phone-day-paired-empty");
            home.findViewById(R.id.library_retry).performClick();
            settle(home);
            assertEquals(java.util.List.of("studio"), home.invalidated);
            assertNull(nextStarted(home));
        }
    }

    @Test @Config(qualifiers = PHONE + "-night-xhdpi")
    public void failedReadThenDeniedThenEmpty() throws Exception {
        RuntimeEnvironment.setFontScale(1.3f);
        PreferenceManager.getDefaultSharedPreferences(context).edit().putBoolean(AppTheme.HIGH_CONTRAST, true).commit();
        rig.transport.replies.clear();
        rig.transport.unreachable("studio");
        ComputerDetails pc = nativeHost("studio", "Studio PC", true);
        try (var controller = createHome(pc)) {
            Home home = controller.get();
            settle(home);
            capture(home, "phone-hc-failed");
            HostFeed feed = ReflectionHelpers.getField(home, "feed");
            ComputerDetails denied = new ComputerDetails(pc);
            denied.permission = 0;
            feed.update(denied);
            settle(home);
            capture(home, "phone-hc-denied");
            rig.transport.reply("studio", "library", ok(library("empty")));
            feed.update(pc);
            home.findViewById(R.id.library_retry).performClick();
            settle(home);
            assertEquals(home.getString(R.string.library_no_apps), label(home, R.id.app_list_status));
            capture(home, "phone-hc-recovered");
        }
    }

    @Test @Config(qualifiers = "de-" + PHONE + "-night-xhdpi")
    public void largePhone() throws Exception {
        RuntimeEnvironment.setFontScale(2f);
        try (var controller = createHome(wakeable())) {
            settle(controller.get());
            showActions(controller.get(), "phone-de-large-offline");
        }
    }

    @Test @Config(qualifiers = "de-w851dp-h393dp-land-night-xhdpi")
    public void reverseLandscape() throws Exception {
        RuntimeEnvironment.setFontScale(2f);
        SetupCard.offer(context, "studio", 0);
        try (var controller = createHome(nativeHost("studio", "Studio PC", true))) {
            Home home = controller.get();
            settle(home);
            ViewCompat.dispatchApplyWindowInsets(home.getWindow().getDecorView(), new WindowInsetsCompat.Builder()
                    .setInsets(WindowInsetsCompat.Type.systemBars(), Insets.of(0, 0, 96, 32)).build());
            showActions(home, "phone-landscape-de-large-empty");
        }
    }

    @Test @Config(qualifiers = "ja-w960dp-h540dp-land-night-xhdpi")
    public void handheldOled() throws Exception {
        PreferenceManager.getDefaultSharedPreferences(context).edit()
                .putString(AppTheme.THEME, AppTheme.THEME_OLED_BLACK)
                .putString(Motion.REDUCE_MOTION, Motion.REDUCE).commit();
        try (var controller = createHome(nativeHost("studio", "Studio PC", false))) {
            Home home = controller.get();
            settle(home);
            home.findViewById(R.id.library_retry).requestFocusFromTouch();
            capture(home, "handheld-ja-offline");
            WorkDestinationTest.press(home, KeyEvent.KEYCODE_DPAD_CENTER);
            settle(home);
            assertTrue(home.woken.isEmpty());
            assertEquals(java.util.List.of("studio"), home.invalidated);
        }
    }

    @Test @Config(qualifiers = TV)
    public void tvNoPc() throws Exception {
        try (var controller = createHome()) {
            Home home = controller.get();
            settle(home);
            assertTrue(home.findViewById(R.id.console_empty_hosts).requestFocusFromTouch());
            capture(home, "tv-no-pc");
        }
    }

    @Test @Config(qualifiers = TV)
    public void tvWakeAndRecover() throws Exception {
        try (var controller = createHome(wakeable())) {
            Home home = controller.get();
            settle(home);
            ScreenShots.fit(home, 1920, 1080);
            assertTrue(home.findViewById(R.id.shell_home).requestFocusFromTouch());
            WorkDestinationTest.press(home, KeyEvent.KEYCODE_DPAD_DOWN);
            assertTrue(home.findViewById(R.id.library_retry).isFocused());
            capture(home, "tv-offline-wake");
            WorkDestinationTest.press(home, KeyEvent.KEYCODE_DPAD_RIGHT);
            assertTrue(home.findViewById(R.id.console_empty_hosts).isFocused());
            capture(home, "tv-offline-pcs");
            WorkDestinationTest.press(home, KeyEvent.KEYCODE_DPAD_LEFT);
            WorkDestinationTest.press(home, KeyEvent.KEYCODE_DPAD_CENTER);
            await(() -> !home.woken.isEmpty());
            assertEquals(java.util.List.of("studio"), home.woken);
            assertTrue(ShadowDialog.getLatestDialog().isShowing());
            ScreenShots.capture(home, ShadowDialog.getLatestDialog(), 1920, 1080, new File(directory, "tv-waking.png"));
            HostFeed feed = ReflectionHelpers.getField(home, "feed");
            feed.update(nativeHost("studio", "Studio PC", true));
            settle(home);
            shadowOf(Looper.getMainLooper()).idle();
            assertFalse(ShadowDialog.getLatestDialog().isShowing());
            assertEquals(home.getString(R.string.library_refresh), label(home, R.id.library_retry));
            capture(home, "tv-online-empty");
            assertNull(nextStarted(home));
        }
    }
}
