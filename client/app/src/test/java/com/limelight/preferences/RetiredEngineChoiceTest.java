package com.limelight.preferences;

import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.content.Context;
import android.content.SharedPreferences;

import android.preference.PreferenceManager;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

/** Retired preference keys are cleared on read without touching active settings. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class RetiredEngineChoiceTest {
    @Test
    public void theStoredChoiceAndTheDefaultMigrationsMarkerAreCleared() {
        Context app = RuntimeEnvironment.getApplication();
        SharedPreferences prefs = PreferenceManager.getDefaultSharedPreferences(app);
        prefs.edit().clear().putBoolean("checkbox_rust_engine", false).putBoolean("rust_engine_default_on", true)
                .putBoolean("checkbox_gpu_max_clocks", true).putBoolean("checkbox_codec_low_latency", false)
                .putBoolean("checkbox_client_roaming", false).commit();
        PreferenceMigrations.retireUnusedPrefs(prefs);
        assertFalse(prefs.contains("checkbox_rust_engine"));
        assertFalse(prefs.contains("rust_engine_default_on"));
        assertFalse(prefs.contains("checkbox_gpu_max_clocks"));
        assertFalse(prefs.contains("checkbox_codec_low_latency"));
        // Other settings are left as they were.
        assertTrue(prefs.contains("checkbox_client_roaming"));
    }
}
