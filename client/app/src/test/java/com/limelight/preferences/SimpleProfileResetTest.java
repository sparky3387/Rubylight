/** Recommended settings must keep manual stream choices until the user confirms a reset. */
package com.limelight.preferences;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;

import android.content.SharedPreferences;
import android.preference.Preference;
import android.preference.PreferenceManager;
import android.view.KeyEvent;
import android.widget.ListView;
import android.widget.TextView;

import androidx.appcompat.app.AlertDialog;

import com.limelight.R;
import com.limelight.console.HomeSettings;
import com.limelight.console.OpenPlay;
import com.limelight.ui.ScreenShots;
import com.limelight.ui.TvScreensPreviewTest;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.GraphicsMode;
import org.robolectric.shadows.ShadowDialog;
import org.robolectric.shadows.ShadowLooper;
import org.robolectric.util.ReflectionHelpers;

import java.io.File;
import java.io.IOException;
import java.util.Map;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = android.app.Application.class,
        shadows = com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class SimpleProfileResetTest {
    private ActivityController<StreamSettings> controller;
    private StreamSettings screen;
    private StreamSettings.SettingsFragment simple;
    private Preference reset;
    private SharedPreferences prefs;

    @Before
    public void openWithCustomVideoSettings() {
        SimpleProfile.forgetCapabilities();
        SimpleProfile.forgetCodecs();
        prefs = PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication());
        prefs.edit().clear().putInt(PreferenceConfiguration.PREFS_VERSION_PREF_STRING,
                PreferenceConfiguration.FOLLOW_SCREEN_VERSION).commit();
        controller = Robolectric.buildActivity(StreamSettings.class).setup().visible();
        screen = controller.get();
        simple = SettingsStructureTest.open(screen, "simple");
        reset = simple.getPreferenceScreen().findPreference("simple_back_to_recommended");
        assertNotNull(reset);
        prefs.edit().putString(PreferenceConfiguration.RESOLUTION_PREF_STRING, "1920x1080")
                .putBoolean(PreferenceConfiguration.RESOLUTION_FOLLOWS_SCREEN_PREF_STRING, false)
                .putString(PreferenceConfiguration.FPS_PREF_STRING, "30")
                .putInt(PreferenceConfiguration.BITRATE_PREF_STRING, 12_345)
                .putBoolean(PreferenceConfiguration.BITRATE_USER_SET_PREF_STRING, true)
                .putString(PreferenceConfiguration.FRAME_PACING_PREF_STRING, "cap-fps")
                .putString(PreferenceConfiguration.VIDEO_FORMAT_PREF_STRING, "forceh265")
                .putBoolean(PreferenceConfiguration.ENABLE_HDR_PREF_STRING, true)
                .putString(PreferenceConfiguration.RTX_VIDEO_PREF_STRING, HostStreamProfile.RTX_ENHANCE_ON)
                .putString(AutoBitrateChoice.SETTINGS_KEY, AutoBitrateChoice.PC)
                .putString(SimpleProfile.PICTURE, "best")
                .putString(SimpleProfile.SMOOTHNESS, "smoothest")
                .putString(SimpleProfile.HDR, "off")
                .putBoolean(HomeSettings.PREF_KEY, false)
                .putString(OpenPlay.SETTING, "last")
                .putString("performance_overlay_mode", "debug").commit();
        AutoBitrateChoice.setForPc(screen, "pc", AutoBitrateChoice.KEEP);
        ShadowLooper.idleMainLooper();
    }

    @After
    public void closeSettings() {
        if (controller != null) controller.pause().stop().destroy();
        AutoBitrateChoice.clearPcChoices(RuntimeEnvironment.getApplication());
        prefs.edit().clear().commit();
        SimpleProfile.forgetCapabilities();
        SimpleProfile.forgetCodecs();
    }

    private AlertDialog openReset() {
        assertTrue(reset.getOnPreferenceClickListener().onPreferenceClick(reset));
        ShadowLooper.idleMainLooper();
        AlertDialog confirm = (AlertDialog) ShadowDialog.getLatestDialog();
        assertTrue(confirm.isShowing());
        return confirm;
    }

    private void captureIfRequested(AlertDialog confirm, String device) throws IOException {
        String output = System.getenv("NIGHTJAR_PREVIEW_OUTPUT");
        if (output == null || output.isBlank()) return;
        android.util.DisplayMetrics metrics = screen.getResources().getDisplayMetrics();
        File directory = ScreenShots.directory("stream-reset");
        ScreenShots.capture(screen, metrics.widthPixels, metrics.heightPixels, new File(directory, device + ".png"));
        ScreenShots.capture(screen, confirm, metrics.widthPixels, metrics.heightPixels,
                new File(directory, device + "-confirm.png"));
    }

    @Test @Config(sdk = 34, qualifiers = "en-w360dp-h800dp-port-notnight-xhdpi")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    public void resetAsksOnceAndStartsOnCancelEvenWhenHdrIsHidden() throws IOException {
        assertNull(simple.getPreferenceScreen().findPreference(SimpleProfile.HDR));
        assertEquals(screen.getString(R.string.simple_back_to_recommended), reset.getTitle());
        assertEquals(screen.getString(R.string.summary_simple_back_to_recommended), reset.getSummary());
        Map<String, ?> before = prefs.getAll();
        AlertDialog confirm = openReset();
        assertSame(confirm, openReset());
        assertEquals(screen.getString(R.string.simple_reset_title),
                ((TextView) confirm.findViewById(androidx.appcompat.R.id.alertTitle)).getText());
        assertEquals(screen.getString(R.string.simple_reset_message),
                ((TextView) confirm.findViewById(android.R.id.message)).getText());
        assertTrue(confirm.getButton(AlertDialog.BUTTON_NEGATIVE).isFocusedByDefault());
        assertFalse(confirm.getButton(AlertDialog.BUTTON_POSITIVE).isFocusedByDefault());
        captureIfRequested(confirm, "phone");
        assertEquals(before, prefs.getAll());
        confirm.getButton(AlertDialog.BUTTON_NEGATIVE).performClick();
        ShadowLooper.idleMainLooper();
        assertFalse(confirm.isShowing());
        assertEquals(before, prefs.getAll());
        assertEquals(AutoBitrateChoice.KEEP, AutoBitrateChoice.forPc(screen, "pc"));
    }

    @Test @Config(sdk = 34, qualifiers = "en-w960dp-h540dp-land-television-night-mdpi")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    public void theFirstRemotePressCancelsAndLeavesConsoleModeOn() throws IOException {
        TvScreensPreviewTest.leaveTouchMode(screen);
        prefs.edit().putString(OpenPlay.SETTING, "pcs").putBoolean(HomeSettings.PREF_KEY, true).commit();
        ListView list = simple.getView().findViewById(android.R.id.list);
        assertTrue(list.requestFocus());
        list.setSelection(StreamSettings.RootFragment.positionOf(list, reset.getKey()));
        SettingsStructureTest.settle(screen);
        assertSame(reset, list.getSelectedItem());
        Map<String, ?> before = prefs.getAll();
        TvScreensPreviewTest.key(screen, KeyEvent.KEYCODE_DPAD_CENTER);
        SettingsStructureTest.settle(screen);
        AlertDialog confirm = (AlertDialog) ShadowDialog.getLatestDialog();
        assertNotNull(confirm);
        assertTrue(confirm.isShowing());
        // Robolectric starts each window in touch mode, including the dialog's own window.
        Object root = ReflectionHelpers.callInstanceMethod(confirm.getWindow().getDecorView(), "getViewRootImpl");
        ReflectionHelpers.callInstanceMethod(root, "ensureTouchMode",
                ReflectionHelpers.ClassParameter.from(boolean.class, false));
        captureIfRequested(confirm, "tv");
        assertFalse(confirm.getWindow().getDecorView().isInTouchMode());
        assertSame(confirm.getButton(AlertDialog.BUTTON_NEGATIVE), confirm.getCurrentFocus());
        confirm.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DPAD_CENTER));
        confirm.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_DPAD_CENTER));
        ShadowLooper.idleMainLooper();
        assertFalse(confirm.isShowing());
        assertEquals(before, prefs.getAll());
        assertSame(reset, list.getSelectedItem());
    }

    @Test
    public void backEscapeAndControllerCancelAllKeepTheCustomProfile() {
        Map<String, ?> before = prefs.getAll();
        for (int key : new int[]{KeyEvent.KEYCODE_BACK, KeyEvent.KEYCODE_ESCAPE, KeyEvent.KEYCODE_BUTTON_B}) {
            AlertDialog confirm = openReset();
            confirm.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, key));
            confirm.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, key));
            ShadowLooper.idleMainLooper();
            assertFalse(KeyEvent.keyCodeToString(key), confirm.isShowing());
            assertEquals(before, prefs.getAll());
            assertEquals(AutoBitrateChoice.KEEP, AutoBitrateChoice.forPc(screen, "pc"));
        }
    }

    @Test
    public void sectionChangeOrLeavingSettingsInvalidatesTheDialogAndQueuedClicks() {
        AlertDialog first = openReset();
        first.getButton(AlertDialog.BUTTON_POSITIVE).performClick();
        SettingsStructureTest.open(screen, "video");
        assertFalse(first.isShowing());
        assertEquals(12_345, prefs.getInt(PreferenceConfiguration.BITRATE_PREF_STRING, 0));
        reset.getOnPreferenceClickListener().onPreferenceClick(reset);
        assertFalse(ShadowDialog.getLatestDialog().isShowing());

        SettingsStructureTest.open(screen, "simple");
        AlertDialog second = openReset();
        controller.pause();
        assertFalse(second.isShowing());
        controller.resume();
        second.getButton(AlertDialog.BUTTON_POSITIVE).performClick();
        ShadowLooper.idleMainLooper();
        assertEquals(12_345, prefs.getInt(PreferenceConfiguration.BITRATE_PREF_STRING, 0));
        assertEquals(AutoBitrateChoice.KEEP, AutoBitrateChoice.forPc(screen, "pc"));
    }

    @Test
    public void acceptedResetPersistsRecommendedVideoAndKeepsConsoleModeAndOtherSettings() {
        HostStreamProfile overrides = new HostStreamProfile();
        overrides.bitrate = 45_500;
        overrides.save(screen, "pc");
        AlertDialog confirm = openReset();
        confirm.getButton(AlertDialog.BUTTON_POSITIVE).performClick();
        ShadowLooper.idleMainLooper();
        assertFalse(confirm.isShowing());
        assertEquals("auto", SimpleProfile.rowChoice(screen, SimpleProfile.SMOOTHNESS));
        assertEquals("auto", SimpleProfile.rowChoice(screen, SimpleProfile.PICTURE));
        controller.recreate();
        screen = controller.get();
        SettingsStructureTest.open(screen, "simple");
        String resolution = PreferenceConfiguration.nativeResolution(screen);
        String fps = Integer.toString(SimpleProfile.capabilities(screen).refreshHz);
        assertTrue(prefs.getBoolean(PreferenceConfiguration.RESOLUTION_FOLLOWS_SCREEN_PREF_STRING, false));
        assertEquals(resolution, prefs.getString(PreferenceConfiguration.RESOLUTION_PREF_STRING, null));
        assertEquals(fps, prefs.getString(PreferenceConfiguration.FPS_PREF_STRING, null));
        assertEquals(PreferenceConfiguration.getDefaultBitrate(resolution, fps),
                prefs.getInt(PreferenceConfiguration.BITRATE_PREF_STRING, 0));
        assertFalse(prefs.getBoolean(PreferenceConfiguration.BITRATE_USER_SET_PREF_STRING, true));
        assertEquals("latency", prefs.getString(PreferenceConfiguration.FRAME_PACING_PREF_STRING, null));
        assertEquals("auto", prefs.getString(PreferenceConfiguration.VIDEO_FORMAT_PREF_STRING, null));
        assertFalse(prefs.getBoolean(PreferenceConfiguration.ENABLE_HDR_PREF_STRING, true));
        assertEquals(HostStreamProfile.RTX_ENHANCE_HOST,
                prefs.getString(PreferenceConfiguration.RTX_VIDEO_PREF_STRING, null));
        assertEquals(AutoBitrateChoice.PC, AutoBitrateChoice.forPc(screen, "pc"));
        assertEquals(overrides.bitrate, HostStreamProfile.load(screen, "pc").bitrate);
        assertFalse(prefs.getBoolean(HomeSettings.PREF_KEY, true));
        assertEquals("last", prefs.getString(OpenPlay.SETTING, null));
        assertEquals("debug", prefs.getString("performance_overlay_mode", null));
    }
}
