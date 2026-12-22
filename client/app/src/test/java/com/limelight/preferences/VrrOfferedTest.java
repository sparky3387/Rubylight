package com.limelight.preferences;

import android.app.Application;
import android.content.Intent;
import android.content.SharedPreferences;
import android.preference.Preference;
import android.preference.PreferenceManager;
import android.view.Display;

import com.limelight.R;
import com.limelight.binding.video.DisplayFrameRatePolicy;
import com.limelight.computers.HostCapabilityCache;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.http.TestHosts;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.Implementation;
import org.robolectric.annotation.Implements;
import org.robolectric.shadows.ShadowDisplay;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

/**
 * Variable refresh rate is offered only on Android 16+ displays that report ARR support;
 * elsewhere it is hidden (both main and per-PC settings), reads as off, and preserves any
 * previously saved choice if an ARR display is used later.
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 36, application = Application.class,
        shadows = {VrrOfferedTest.ArrDisplay.class, com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class},
        instrumentedPackages = "com.limelight.nvstream.jni")
public class VrrOfferedTest {
    @Implements(Display.class)
    public static class ArrDisplay extends ShadowDisplay {
        static boolean supported;

        @Implementation protected boolean hasArrSupport() {
            return supported;
        }
    }

    @After
    public void reset() {
        ArrDisplay.supported = false;
        DisplayFrameRatePolicy.vrrOfferedOverride = null;
        prefs().edit().clear().commit();
    }

    private static SharedPreferences prefs() {
        return PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication());
    }

    @Test
    public void aScreenWithArrOffersVrrAndTheSavedChoiceHolds() {
        ArrDisplay.supported = true;
        prefs().edit().putBoolean(PreferenceConfiguration.VRR_PREF_STRING, true).commit();
        assertTrue(DisplayFrameRatePolicy.vrrOffered(RuntimeEnvironment.getApplication()));
        assertTrue(PreferenceConfiguration.readPreferences(RuntimeEnvironment.getApplication()).vrr);
    }

    @Test
    public void aScreenWithoutArrDoesNotOfferOrActivateVrr() {
        ArrDisplay.supported = false;
        prefs().edit().putBoolean(PreferenceConfiguration.VRR_PREF_STRING, true).commit();
        assertFalse(DisplayFrameRatePolicy.vrrOffered(RuntimeEnvironment.getApplication()));
        assertFalse(PreferenceConfiguration.readPreferences(RuntimeEnvironment.getApplication()).vrr);
        try (ActivityController<HostStreamSettings> pc = openPc("no-arr-pc")) {
            HostStreamSettings.SettingsFragment fragment = (HostStreamSettings.SettingsFragment)
                    pc.get().getFragmentManager().findFragmentById(R.id.host_profile_settings);
            assertNull("per-PC settings hides VRR on non-ARR displays", fragment.findPreference("vrr"));
        }
        assertTrue("saved choice stays intact for an ARR display",
                prefs().getBoolean(PreferenceConfiguration.VRR_PREF_STRING, false));
    }

    @Test
    @Config(sdk = 35)
    public void androidBefore16DoesNotOfferVrr() {
        ArrDisplay.supported = true;
        assertFalse(DisplayFrameRatePolicy.vrrOffered(RuntimeEnvironment.getApplication()));
    }

    @Test
    public void whereNotOfferedTheSettingIsHiddenAndPacingShows() {
        ArrDisplay.supported = true;
        DisplayFrameRatePolicy.vrrOfferedOverride = false;
        prefs().edit().putBoolean(PreferenceConfiguration.VRR_PREF_STRING, true).commit();
        try (ActivityController<StreamSettings> controller = Robolectric.buildActivity(StreamSettings.class).setup()) {
            StreamSettings.SettingsFragment display = SettingsStructureTest.open(controller.get(), "display");
            // Shown only where it works: no greyed row and no sentence.
            assertNull(display.findPreference(PreferenceConfiguration.VRR_PREF_STRING));
            java.util.List<String> shown = new java.util.ArrayList<>();
            android.preference.PreferenceScreen screen = display.getPreferenceScreen();
            for (int i = 0; i < screen.getPreferenceCount(); i++) {
                shown.addAll(SettingsStructureTest.keys((android.preference.PreferenceGroup) screen.getPreference(i)));
            }
            assertTrue("frame pacing applies again", shown.contains("frame_pacing"));
            assertTrue("so does the lower refresh rate", shown.contains("checkbox_reduce_refresh_rate"));
            // Another setting's change reruns the rules; the stored VRR choice still doesn't hide pacing.
            prefs().edit().putBoolean(PreferenceConfiguration.REDUCE_REFRESH_RATE_PREF_STRING, false).commit();
            assertTrue(SettingRules.framePacingApplies(controller.get(), prefs()));
        }
        assertTrue("opening Settings keeps the saved choice for when it is offered",
                prefs().getBoolean(PreferenceConfiguration.VRR_PREF_STRING, false));
        assertTrue(SettingRules.framePacingApplies(RuntimeEnvironment.getApplication(), prefs()));
        DisplayFrameRatePolicy.vrrOfferedOverride = null;
        assertTrue(PreferenceConfiguration.readPreferences(RuntimeEnvironment.getApplication()).vrr);
        assertFalse(SettingRules.framePacingApplies(RuntimeEnvironment.getApplication(), prefs()));
    }

    @Test
    public void whereNotOfferedAPcOrGameLayerCantTurnVrrOn() {
        ArrDisplay.supported = true;
        DisplayFrameRatePolicy.vrrOfferedOverride = false;
        prefs().edit().putString(PreferenceConfiguration.FRAME_PACING_PREF_STRING, "balanced")
                .putBoolean("checkbox_reduce_refresh_rate", true).commit();
        HostStreamProfile.deserialize("v2;vrr=true").save(RuntimeEnvironment.getApplication(), "vrr-pc");
        AppStreamSettings.save(RuntimeEnvironment.getApplication(), "plain-pc", "game", 1,
                HostStreamProfile.deserialize("v2;vrr=true"));
        for (String[] stream : new String[][] {{"vrr-pc", "desktop"}, {"plain-pc", "game"}}) {
            PreferenceConfiguration config = stream(stream[0], stream[1]);
            assertFalse(stream[0], config.vrr);
            assertEquals("pacing stays the chosen one", PreferenceConfiguration.FRAME_PACING_BALANCED, config.framePacing);
            assertTrue("the lower refresh rate stays allowed", config.reduceRefreshRate);
        }
        DisplayFrameRatePolicy.vrrOfferedOverride = null;
        assertTrue(stream("vrr-pc", "desktop").vrr);
        assertTrue(stream("plain-pc", "game").vrr);
    }

    @Test
    public void aPcOrGameLayerThatTurnsVrrOnOrOffUpdatesPacing() {
        Application app = RuntimeEnvironment.getApplication();
        ArrDisplay.supported = true;
        HostStreamProfile.deserialize("v2;vrr=true").save(app, "vrr-pc");
        HostStreamProfile.deserialize("v2;vrr=false").save(app, "flat-pc");
        PreferenceConfiguration config = stream("vrr-pc", "desktop");
        assertTrue("a PC that turns VRR on gets VRR", config.vrr);
        assertEquals(PreferenceConfiguration.FRAME_PACING_MIN_LATENCY, config.framePacing);
        prefs().edit().putBoolean(PreferenceConfiguration.VRR_PREF_STRING, true)
                .putString(PreferenceConfiguration.FRAME_PACING_PREF_STRING, "balanced").commit();
        config = stream("flat-pc", "desktop");
        assertFalse("a PC that turns VRR off disables it", config.vrr);
        assertEquals("and its pacing back", PreferenceConfiguration.FRAME_PACING_BALANCED, config.framePacing);
    }

    @Test
    public void vrrIsASimpleSwitchThatHidesFramePacing() {
        ArrDisplay.supported = true;
        try (ActivityController<StreamSettings> controller = Robolectric.buildActivity(StreamSettings.class).setup()) {
            // The screen holds only the rows shown; the fragment also finds the hidden ones.
            android.preference.PreferenceScreen display =
                    SettingsStructureTest.open(controller.get(), "display").getPreferenceScreen();
            assertTrue(display.findPreference(PreferenceConfiguration.FRAME_PACING_PREF_STRING) != null);
            android.preference.SwitchPreference vrr = (android.preference.SwitchPreference) display.findPreference(
                    PreferenceConfiguration.VRR_PREF_STRING);
            vrr.setChecked(true);
            assertNull(display.findPreference(PreferenceConfiguration.FRAME_PACING_PREF_STRING));
            assertTrue(vrr.isChecked());
        }
    }

    private static PreferenceConfiguration stream(String pc, String game) {
        return PreferenceConfiguration.readPreferences(RuntimeEnvironment.getApplication(), pc,
                HostCapabilities.UNKNOWN, game, 1, StreamLayers.Network.WIFI);
    }

    private static ActivityController<HostStreamSettings> openPc(String uuid) {
        Application app = RuntimeEnvironment.getApplication();
        HostCapabilityCache.save(app, uuid, TestHosts.rubylight());
        Intent intent = new Intent(app, HostStreamSettings.class).putExtra("host_uuid", uuid).putExtra("host_name", "Den PC");
        return Robolectric.buildActivity(HostStreamSettings.class, intent).setup();
    }

    @Test
    public void whereNotOfferedTheStoredChoiceIsKeptAndReadsAsOff() {
        ArrDisplay.supported = true;
        DisplayFrameRatePolicy.vrrOfferedOverride = false;
        prefs().edit().putBoolean(PreferenceConfiguration.VRR_PREF_STRING, true).commit();
        assertFalse(PreferenceConfiguration.readPreferences(RuntimeEnvironment.getApplication()).vrr);
        try (ActivityController<StreamSettings> controller = Robolectric.buildActivity(StreamSettings.class).setup()) {
            SettingsStructureTest.open(controller.get(), "display");
        }
        assertTrue(prefs().getBoolean(PreferenceConfiguration.VRR_PREF_STRING, false));
        DisplayFrameRatePolicy.vrrOfferedOverride = null;
        assertTrue(PreferenceConfiguration.readPreferences(RuntimeEnvironment.getApplication()).vrr);
    }

    @Test
    public void withArrTheSettingCanBeTurnedOn() {
        ArrDisplay.supported = true;
        try (ActivityController<StreamSettings> controller = Robolectric.buildActivity(StreamSettings.class).setup()) {
            StreamSettings.SettingsFragment display = SettingsStructureTest.open(controller.get(), "display");
            assertTrue(display.findPreference(PreferenceConfiguration.VRR_PREF_STRING).isEnabled());
        }
    }

    @Test
    public void resolveVrrForDisplayFollowsOutputDisplayInBothDirectionsAndOnFallback() {
        Application app = RuntimeEnvironment.getApplication();
        Display display = app.getSystemService(android.view.WindowManager.class).getDefaultDisplay();

        // ARR handset -> fixed external output: must disable VRR and restore user's pacing,
        // reduce-refresh-rate, FPS, and launchRefreshRateX100.
        ArrDisplay.supported = true;
        prefs().edit()
                .putBoolean(PreferenceConfiguration.VRR_PREF_STRING, true)
                .putString(PreferenceConfiguration.FRAME_PACING_PREF_STRING, "balanced")
                .putBoolean(PreferenceConfiguration.REDUCE_REFRESH_RATE_PREF_STRING, true)
                .putString(PreferenceConfiguration.FPS_PREF_STRING, "60")
                .commit();
        PreferenceConfiguration config = PreferenceConfiguration.readPreferences(app);
        assertTrue(config.vrr);
        assertEquals(PreferenceConfiguration.FRAME_PACING_MIN_LATENCY, config.framePacing);
        assertFalse(config.reduceRefreshRate);
        int requestedFps = config.fps;
        int baseLaunchX100 = config.baseLaunchRefreshRateX100;
        // Simulate VRR launch override before resolving against a fixed-refresh external display.
        config.fps = 120;
        config.launchRefreshRateX100 = 12000;
        ArrDisplay.supported = false;
        config.resolveVrrForDisplay(display, requestedFps);
        assertFalse("fixed external output disables VRR", config.vrr);
        assertEquals("restores Balanced pacing", PreferenceConfiguration.FRAME_PACING_BALANCED, config.framePacing);
        assertTrue("restores reduceRefreshRate", config.reduceRefreshRate);
        assertEquals("restores requested FPS", requestedFps, config.fps);
        assertEquals("restores launchRefreshRateX100", baseLaunchX100, config.launchRefreshRateX100);

        // Fixed handset -> ARR external output (and fallback back to fixed handset): saved VRR
        // activates on the ARR output and reverts cleanly if presentation falls back.
        ArrDisplay.supported = false;
        PreferenceConfiguration reverse = PreferenceConfiguration.readPreferences(app);
        assertFalse("activity display has no ARR", reverse.vrr);
        assertTrue("saved VRR choice is preserved for ARR output", reverse.vrrRequested);
        assertEquals(PreferenceConfiguration.FRAME_PACING_BALANCED, reverse.framePacing);
        int reverseFps = reverse.fps;
        ArrDisplay.supported = true;
        reverse.resolveVrrForDisplay(display, reverseFps);
        assertTrue("ARR external output activates saved VRR", reverse.vrr);
        assertEquals(PreferenceConfiguration.FRAME_PACING_MIN_LATENCY, reverse.framePacing);
        assertFalse(reverse.reduceRefreshRate);
        // Simulate presentation fallback back to the fixed handset display.
        reverse.fps = 120;
        reverse.launchRefreshRateX100 = 12000;
        ArrDisplay.supported = false;
        reverse.resolveVrrForDisplay(display, reverseFps);
        assertFalse("fallback to fixed handset disables VRR again", reverse.vrr);
        assertEquals(PreferenceConfiguration.FRAME_PACING_BALANCED, reverse.framePacing);
        assertTrue(reverse.reduceRefreshRate);
        assertEquals(reverseFps, reverse.fps);
    }
}
