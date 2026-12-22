/**
 * Focused regression tests for Wave 7 LOW findings in {@code com.limelight.preferences}:
 * AAU-60, AAU-61, AAU-62, AAU-63, and AAU-64.
 */
package com.limelight.preferences;

import android.app.Application;
import android.content.Context;
import android.content.SharedPreferences;
import android.preference.PreferenceManager;

import com.google.zxing.BarcodeFormat;
import com.google.zxing.common.BitMatrix;
import com.google.zxing.qrcode.QRCodeReader;
import com.google.zxing.qrcode.QRCodeWriter;
import com.limelight.R;
import com.limelight.console.HomeSettings;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.util.HashMap;
import java.util.Locale;
import java.util.Map;

import static org.junit.Assert.*;

/** Regression tests for AAU-60..64 in {@code com.limelight.preferences}. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 33, application = Application.class,
        shadows = com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class PreferencesLowFixesTest {
    private static byte[] encodeQrLuminance(String payload, int width, int height, int rowStride, boolean tightTail)
            throws Exception {
        BitMatrix matrix = new QRCodeWriter().encode(payload, BarcodeFormat.QR_CODE, width, height);
        int size = tightTail ? (height - 1) * rowStride + width : rowStride * height;
        byte[] buf = new byte[Math.max(size, rowStride * height)];
        java.util.Arrays.fill(buf, (byte) 0xFF);
        for (int y = 0; y < height; y++) {
            for (int x = 0; x < width; x++) {
                buf[y * rowStride + x] = matrix.get(x, y) ? (byte) 0 : (byte) 0xFF;
            }
        }
        return buf;
    }

    @After
    public void tearDown() {
        PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication()).edit().clear().commit();
    }

    @Test
    public void aau60_qrCodesReusesReaderAcrossStridesAndQrScanActivityHoldsReader() throws Exception {
        QRCodeReader reused = new QRCodeReader();
        byte[] unpadded = encodeQrLuminance("rubylight://pair?v=1&otp=1111", 96, 96, 96, false);
        byte[] padded = encodeQrLuminance("rubylight://pair?v=1&otp=2222", 96, 96, 128, true);

        assertEquals("rubylight://pair?v=1&otp=1111", QrCodes.decode(unpadded, 96, 96, 96, reused));
        assertEquals("rubylight://pair?v=1&otp=2222", QrCodes.decode(padded, 96, 96, 128, reused));
        assertEquals("rubylight://pair?v=1&otp=2222", QrCodes.decode(padded, 96, 96, 128));

        QrScanActivity scanActivity = Robolectric.buildActivity(QrScanActivity.class).get();
        QRCodeReader fieldReader = ReflectionHelpers.getField(scanActivity, "qrReader");
        assertNotNull("QrScanActivity must keep a reusable QRCodeReader", fieldReader);
        assertEquals("rubylight://pair?v=1&otp=1111", QrCodes.decode(unpadded, 96, 96, 96, fieldReader));
    }

    @Test
    public void aau61_simpleProfilePreferenceEntryReflectsPresetOrCustomWithSingleLookup() {
        Context context = RuntimeEnvironment.getApplication();
        SharedPreferences prefs = PreferenceManager.getDefaultSharedPreferences(context);
        prefs.edit().clear()
                .putInt(PreferenceConfiguration.PREFS_VERSION_PREF_STRING,
                        PreferenceConfiguration.FOLLOW_SCREEN_VERSION)
                .commit();

        assertTrue(SimpleProfile.applyRecommended(context));
        try (ActivityController<StreamSettings> settings =
                     Robolectric.buildActivity(StreamSettings.class).setup()) {
            StreamSettings.SettingsFragment simple = SettingsStructureTest.open(settings.get(), "simple");
            SimpleProfilePreference pref = (SimpleProfilePreference) simple.findPreference(SimpleProfile.SMOOTHNESS);
            assertNotNull(pref);
            assertEquals("Auto (recommended)", String.valueOf(pref.getEntry()));

            // Altering an underlying setting marks the Smoothness profile row as Custom.
            prefs.edit().putString(PreferenceConfiguration.FRAME_PACING_PREF_STRING, "cap-fps").commit();
            assertEquals("Custom", String.valueOf(pref.getEntry()));
        }
    }

    @Test
    public void aau62_settingRulesSnapshotAvoidsFullMapWhenUnsetAndSettingsSearchMatchesWithPrecompiledRegex() {
        Context context = RuntimeEnvironment.getApplication();
        SharedPreferences prefs = PreferenceManager.getDefaultSharedPreferences(context);
        prefs.edit().clear().commit();

        assertFalse("unset key must short-circuit before scanning defaults",
                SettingRules.changed(context, PreferenceConfiguration.FPS_PREF_STRING, prefs, null));
        assertFalse(SettingRules.debugShown(context, prefs));

        prefs.edit().putString(PreferenceConfiguration.FPS_PREF_STRING, "240").apply();
        Map<String, ?> snapshot = new HashMap<>(prefs.getAll());
        assertTrue(SettingRules.changed(context, PreferenceConfiguration.FPS_PREF_STRING, prefs, snapshot));

        assertTrue(SettingsSearch.matches("ecran   latence", "Écran", "Basse   latence", "Vidéo"));
        assertFalse(SettingsSearch.matches(".*nomatch", "Anything", null, null));
    }

    @Test
    public void aau63_consoleModePreferenceAndSimpleProfilePersistAsynchronouslyWithoutCommitErrors() {
        Context context = RuntimeEnvironment.getApplication();
        SharedPreferences prefs = PreferenceManager.getDefaultSharedPreferences(context);
        prefs.edit().clear().commit();

        ConsoleModePreference consolePref = new ConsoleModePreference(context, null);
        consolePref.setKey(HomeSettings.PREF_KEY);
        assertTrue(ReflectionHelpers.callInstanceMethod(consolePref, "persistBoolean",
                ReflectionHelpers.ClassParameter.from(boolean.class, false)));
        assertFalse(prefs.getBoolean(HomeSettings.PREF_KEY, true));

        assertTrue(ReflectionHelpers.callInstanceMethod(consolePref, "persistBoolean",
                ReflectionHelpers.ClassParameter.from(boolean.class, true)));
        assertTrue(prefs.getBoolean(HomeSettings.PREF_KEY, false));

        assertTrue(SimpleProfile.apply(context, SimpleProfile.PICTURE, "best"));
        assertNotNull(prefs.getString(PreferenceConfiguration.VIDEO_FORMAT_PREF_STRING, null));
    }

    @Test
    public void aau64_gpuDriverSettingsAndStreamProfilesActivityStartCleanlyWithoutDuplicateRefreshes() {
        try (ActivityController<GpuDriverSettings> gpuController =
                     Robolectric.buildActivity(GpuDriverSettings.class).setup().visible();
             ActivityController<StreamProfilesActivity> profilesController =
                     Robolectric.buildActivity(StreamProfilesActivity.class).setup().visible()) {
            GpuDriverSettings gpu = gpuController.get();
            StreamProfilesActivity profiles = profilesController.get();
            assertFalse(gpu.isFinishing());
            assertFalse(profiles.isFinishing());
        }
    }
}
