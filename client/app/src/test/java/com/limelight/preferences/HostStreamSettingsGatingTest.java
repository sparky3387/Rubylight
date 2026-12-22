package com.limelight.preferences;

import android.app.Application;
import android.content.Intent;
import android.preference.Preference;

import androidx.appcompat.app.AlertDialog;

import com.limelight.R;
import com.limelight.computers.HostCapabilityCache;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.http.TestHosts;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowDialog;
import org.robolectric.util.ReflectionHelpers;

import java.util.function.Consumer;

import static org.junit.Assert.*;

/** Per-PC settings show what the PC can use, explain what it can't yet, and leave out the rest. */
@RunWith(org.robolectric.RobolectricTestRunner.class)
@Config(sdk = 28, application = Application.class,
        shadows = com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class HostStreamSettingsGatingTest {
    private final Application app = RuntimeEnvironment.getApplication();

    private void withSettings(String uuid, HostCapabilities caps, Consumer<HostStreamSettings.SettingsFragment> check) {
        if (caps != null) {
            HostCapabilityCache.save(app, uuid, caps);
        }
        Intent intent = new Intent(app, HostStreamSettings.class).putExtra("host_uuid", uuid).putExtra("host_name", "PC");
        ActivityController<HostStreamSettings> controller = Robolectric.buildActivity(HostStreamSettings.class, intent).setup();
        try {
            check.accept((HostStreamSettings.SettingsFragment)
                    controller.get().getFragmentManager().findFragmentById(R.id.host_profile_settings));
        } finally {
            controller.pause().stop().destroy();
        }
    }

    private static String summary(Preference preference) {
        return preference.getSummary() == null ? "" : preference.getSummary().toString();
    }

    private int offeredCodecs(HostStreamSettings.SettingsFragment fragment) {
        ReflectionHelpers.callInstanceMethod(fragment, "showCodec");
        AlertDialog dialog = (AlertDialog) ShadowDialog.getLatestDialog();
        int count = dialog.getListView().getAdapter().getCount();
        dialog.dismiss();
        return count;
    }

    @Test
    public void sunshineHasNoDisplayRowsAndNoPyroWaveChoice() {
        withSettings("sunshine-pc", TestHosts.fixture("sunshine-serverinfo.xml"), fragment -> {
            assertNull(fragment.findPreference("host_display"));
            assertNull(fragment.findPreference("virtual"));
            assertNull(fragment.findPreference("scale"));
            assertNull(fragment.findPreference("dpi"));
            assertEquals(app.getString(R.string.settings_section_video),
                    fragment.getPreferenceScreen().getPreference(1).getTitle().toString());
            // "Same as all PCs", Automatic, AV1, HEVC and H.264
            assertEquals(5, offeredCodecs(fragment));
        });
    }

    @Test
    public void apolloGetsAPlainVirtualDisplaySwitchEvenWithASavedDisplayMode() {
        HostDisplayChoice.save(app, "apollo-pc", HostDisplayChoice.EXCLUSIVE);
        withSettings("apollo-pc", TestHosts.fixture("apollo-serverinfo.xml"), fragment -> {
            assertNull(fragment.findPreference("host_display"));
            Preference virtual = fragment.findPreference("virtual");
            assertTrue(virtual.isEnabled());
            assertFalse(summary(virtual).contains(app.getString(R.string.host_display_exclusive)));
            assertTrue(fragment.findPreference("scale").isEnabled());
            // Apollo has a virtual display but never reads rlDisplayScale.
            assertNull(fragment.findPreference("dpi"));
        });
    }

    @Test
    public void rubylightGetsThePickerWithVirtualDisplayAsAChoiceWithoutNotes() {
        withSettings("rubylight-pc", TestHosts.rubylight(), fragment -> {
            Preference display = fragment.findPreference("host_display");
            assertTrue(display.isEnabled());
            assertFalse(summary(display).contains(app.getString(R.string.host_feature_unknown)));
            assertNull(fragment.findPreference("virtual"));
            assertTrue(fragment.findPreference("scale").isEnabled());
            assertTrue(summary(fragment.findPreference("scale")).contains(app.getString(R.string.summary_virtual_display_scale)));
            assertEquals(6, offeredCodecs(fragment));
        });
    }

    @Test
    public void pyroWaveSaysWhyWhenThisDeviceCanNeverRunIt() {
        // The JVM has no PyroWave renderer library, like a 32-bit app: the list for all PCs labels
        // PyroWave with the reason, and so does the per-PC picker.
        int reason = com.limelight.binding.video.PyroWaveDecoderRenderer.neverAvailableReason();
        assertNotEquals(0, reason);
        withSettings("rubylight-pc", TestHosts.rubylight(), fragment -> {
            ReflectionHelpers.callInstanceMethod(fragment, "showCodec");
            AlertDialog dialog = (AlertDialog) ShadowDialog.getLatestDialog();
            int pyroWave = PreferenceConfiguration.FormatOption.FORCE_PYROWAVE.ordinal() + 1;
            String item = dialog.getListView().getAdapter().getItem(pyroWave).toString();
            String other = dialog.getListView().getAdapter().getItem(pyroWave - 1).toString();
            dialog.dismiss();
            assertTrue(item, item.endsWith(" · " + app.getString(reason)));
            assertFalse(other, other.contains(app.getString(reason)));
        });
    }

    @Test
    public void aPcThatTurnsVrrOffShowsThePacingItsStreamsUse() {
        android.content.SharedPreferences main = android.preference.PreferenceManager.getDefaultSharedPreferences(app);
        com.limelight.binding.video.DisplayFrameRatePolicy.vrrOfferedOverride = true;
        try {
            PreferenceConfiguration.readPreferences(app);
            main.edit().putBoolean(PreferenceConfiguration.VRR_PREF_STRING, true).putString("frame_pacing", "balanced")
                    .putString("list_resolution", "1920x1080").putString("list_fps", "60")
                    .putBoolean(PreferenceConfiguration.RESOLUTION_FOLLOWS_SCREEN_PREF_STRING, false).commit();
            HostStreamProfile.deserialize("v2;res=3840x2160;refresh=12000;vrr=false").save(app, "vrr-off-pc");
            withSettings("vrr-off-pc", TestHosts.rubylightWithDisplayScale(), fragment -> {
                String pacing = summary(fragment.findPreference("pacing"));
                assertTrue(pacing, pacing.contains(app.getString(R.string.pacing_balanced)));
                assertFalse(pacing, pacing.contains(app.getString(R.string.layers_pacing_vrr)));
                // The bitrate nobody chose is the one for this PC's size and frame rate.
                String bitrate = summary(fragment.findPreference("bitrate"));
                assertTrue(bitrate, bitrate.contains(HostStreamProfile.formatBitrateMbps(
                        PreferenceConfiguration.getDefaultBitrate("3840x2160", "120")) + " Mbps"));
            });
        } finally {
            com.limelight.binding.video.DisplayFrameRatePolicy.vrrOfferedOverride = null;
            main.edit().clear().commit();
            app.getSharedPreferences("HostStreamProfiles", android.content.Context.MODE_PRIVATE).edit().clear().commit();
        }
    }

    @Test
    public void aPcChoosesItsOwnDisplayScaleApartFromTheRenderResolution() {
        withSettings("rubylight-dpi-pc", TestHosts.rubylightWithDisplayScale(), fragment -> {
            Preference dpi = fragment.findPreference("dpi");
            assertTrue(dpi.isEnabled());
            assertTrue(summary(dpi).startsWith(app.getString(R.string.layers_value_from,
                    app.getString(R.string.virtual_display_dpi_pc_own), app.getString(R.string.settings_from_main))));
            ReflectionHelpers.callInstanceMethod(fragment, "showDisplayScale");
            AlertDialog dialog = (AlertDialog) ShadowDialog.getLatestDialog();
            // "Same as all PCs", the PC's own and the twelve Windows scales
            assertEquals(14, dialog.getListView().getAdapter().getCount());
            assertEquals("175%", dialog.getListView().getAdapter().getItem(5).toString());
            dialog.getListView().performItemClick(null, 5, 5);
            assertTrue(summary(dpi), summary(dpi).startsWith("175%\n"));
            assertTrue(summary(fragment.findPreference("scale")).startsWith(
                    app.getString(R.string.layers_value_from, "100%", app.getString(R.string.settings_from_main))));
        });
    }

    @Test
    public void aRubylightWithoutDisplayScaleExplainsWhyTheRowIsUnavailable() {
        // 2.6.x and 3.0.0-rc.5 send no DisplayScaleVersion and ignore rlDisplayScale.
        withSettings("no-dpi-pc", TestHosts.rubylight(), fragment -> {
            Preference dpi = fragment.findPreference("dpi");
            assertFalse(dpi.isEnabled());
            assertTrue(summary(dpi), summary(dpi).endsWith(app.getString(R.string.host_feature_reason_update)));
            assertTrue(fragment.findPreference("scale").isEnabled());
        });
    }

    @Test
    public void olderRubylightExplainsWhyThePickerIsUnavailableAndKeepsTheSwitch() {
        withSettings("old-rubylight-pc", TestHosts.fixture("butterpollo-serverinfo.xml"), fragment -> {
            Preference display = fragment.findPreference("host_display");
            assertFalse(display.isEnabled());
            assertTrue(summary(display).endsWith(app.getString(R.string.host_feature_reason_update)));
            assertTrue(fragment.findPreference("virtual").isEnabled());
        });
    }

    @Test
    public void aVirtualDisplayTurnedOffOnTheHostDisablesItsRowsWithTheReason() {
        HostCapabilities off = TestHosts.caps(TestHosts.serverInfo("rubylight-serverinfo.xml")
                .replace("<VirtualDisplayCapable>true", "<VirtualDisplayCapable>false")
                .replace("</root>", "<DisplayScaleVersion>1</DisplayScaleVersion></root>"));
        withSettings("display-off-pc", off, fragment -> {
            String reason = app.getString(R.string.host_feature_reason_virtual_display_off);
            for (String key : new String[] {"host_display", "virtual", "scale", "dpi"}) {
                Preference row = fragment.findPreference(key);
                assertFalse(key, row.isEnabled());
                assertTrue(key, summary(row).endsWith(reason));
            }
        });
    }

    @Test
    public void aPcNeverReachedKeepsEveryRowWithANote() {
        withSettings("new-pc", null, fragment -> {
            String note = app.getString(R.string.host_feature_unknown);
            // Display arrangement may be taken, so it holds the virtual display switch.
            assertNull(fragment.findPreference("virtual"));
            for (String key : new String[] {"host_display", "scale", "dpi"}) {
                Preference row = fragment.findPreference(key);
                assertTrue(key, row.isEnabled());
                assertTrue(key, summary(row).endsWith(note));
            }
            assertEquals(6, offeredCodecs(fragment));
        });
    }

    @Test
    public void aPyroWaveChoiceOnAHostWithoutItSaysWhichCodecIsUsed() {
        HostStreamProfile profile = new HostStreamProfile();
        profile.codec = PreferenceConfiguration.FormatOption.FORCE_PYROWAVE;
        profile.save(app, "no-pyrowave-pc");
        withSettings("no-pyrowave-pc", TestHosts.fixture("apollo-serverinfo.xml"), fragment -> {
            String automatic = app.getResources().getStringArray(R.array.host_profile_codecs)[0];
            assertTrue(summary(fragment.findPreference("codec"))
                    .endsWith(app.getString(R.string.host_pyrowave_unavailable, automatic)));
        });
    }

    @Test
    @Config(qualifiers = "television")
    public void withARemoteTheFirstRowTakesFocusNotTheHelpButton() {
        Intent intent = new Intent(app, HostStreamSettings.class).putExtra("host_uuid", "focus-pc").putExtra("host_name", "PC");
        ActivityController<HostStreamSettings> controller = Robolectric.buildActivity(HostStreamSettings.class, intent)
                .setup().visible();
        try {
            org.robolectric.Shadows.shadowOf(android.os.Looper.getMainLooper()).idle();
            android.view.View list = controller.get().findViewById(android.R.id.list);
            assertFalse(list.isInTouchMode());
            assertTrue("the rows have focus", list.hasFocus());
        } finally {
            controller.pause().stop().destroy();
        }
    }

    private static ActivityController<StreamSettings> openStreamSettings() {
        ActivityController<StreamSettings> controller = Robolectric.buildActivity(StreamSettings.class).create();
        controller.get().savedPcReader = Runnable::run;
        return controller.start().postCreate(null).resume().visible();
    }

    @Test
    public void globalRtxEnhancementsGateByPairedPcsAndInheritIntoPcSettings() {
        android.content.SharedPreferences main = android.preference.PreferenceManager.getDefaultSharedPreferences(app);
        String uuid = "rtx-pc";
        try {
            // Without any paired PC advertising NvidiaEnhancements, global Video hides both rows.
            try (ActivityController<StreamSettings> controller = openStreamSettings()) {
                StreamSettings screen = controller.get();
                SettingsStructureTest.settle(screen);
                StreamSettings.SettingsFragment video = SettingsStructureTest.open(screen, "video");
                org.robolectric.Shadows.shadowOf(android.os.Looper.getMainLooper()).idle();
                assertFalse(screen.anyRtxHdrPc);
                assertFalse(screen.anyRtxVideoPc);
                assertNull(video.getPreferenceScreen().findPreference(PreferenceConfiguration.RTX_HDR_PREF_STRING));
                assertNull(video.getPreferenceScreen().findPreference(PreferenceConfiguration.RTX_VIDEO_PREF_STRING));
            }

            // Once a saved PC advertises RTX HDR + RTX Video, both appear globally, read into PreferenceConfiguration,
            // and per-PC settings inherit the global choice when left unset.
            com.limelight.nvstream.http.ComputerDetails pc = new com.limelight.nvstream.http.ComputerDetails();
            pc.uuid = uuid;
            pc.name = "RTX PC";
            com.limelight.computers.ComputerDatabaseManager db = new com.limelight.computers.ComputerDatabaseManager(app);
            try {
                assertTrue(db.updateComputer(pc));
            } finally {
                db.close();
            }
            HostCapabilities rtx = TestHosts.caps(TestHosts.serverInfo("rubylight-serverinfo.xml")
                    .replace("</root>", "<NvidiaEnhancements>3</NvidiaEnhancements></root>"));
            HostCapabilityCache.save(app, uuid, rtx);
            main.edit()
                    .putString(PreferenceConfiguration.RTX_HDR_PREF_STRING, "on")
                    .putString(PreferenceConfiguration.RTX_VIDEO_PREF_STRING, "off")
                    .commit();

            PreferenceConfiguration cfg = PreferenceConfiguration.readPreferences(app);
            assertEquals(Boolean.TRUE, cfg.rtxHdr);
            assertEquals(Boolean.FALSE, cfg.rtxVideo);

            try (ActivityController<StreamSettings> controller = openStreamSettings()) {
                StreamSettings screen = controller.get();
                SettingsStructureTest.settle(screen);
                StreamSettings.SettingsFragment video = SettingsStructureTest.open(screen, "video");
                org.robolectric.Shadows.shadowOf(android.os.Looper.getMainLooper()).idle();
                assertTrue(screen.anyRtxHdrPc);
                assertTrue(screen.anyRtxVideoPc);
                assertNotNull(video.getPreferenceScreen().findPreference(PreferenceConfiguration.RTX_HDR_PREF_STRING));
                assertNotNull(video.getPreferenceScreen().findPreference(PreferenceConfiguration.RTX_VIDEO_PREF_STRING));
            }

            withSettings(uuid, rtx, fragment -> {
                assertTrue(summary(fragment.findPreference("rtx_hdr")).contains(
                        app.getString(R.string.layers_value_from, app.getString(R.string.host_profile_on),
                                app.getString(R.string.settings_from_main))));
                assertTrue(summary(fragment.findPreference("rtx_video")).contains(
                        app.getString(R.string.layers_value_from, app.getString(R.string.host_profile_off),
                                app.getString(R.string.settings_from_main))));
            });
        } finally {
            main.edit().clear().commit();
            HostCapabilityCache.forget(app, uuid);
        }
    }

    @Test
    public void globalEmulatedControllerOffersExtendedModelsOnlyWhenAnySavedPcSupportsGamepadOverride() {
        android.content.SharedPreferences main = android.preference.PreferenceManager.getDefaultSharedPreferences(app);
        String uuid = "gamepad-override-pc";
        com.limelight.nvstream.http.ComputerDetails pc = new com.limelight.nvstream.http.ComputerDetails();
        pc.uuid = uuid;
        pc.name = "Rubylight PC";
        com.limelight.computers.ComputerDatabaseManager db = new com.limelight.computers.ComputerDatabaseManager(app);
        try {
            // Without any saved PC supporting GAMEPAD_OVERRIDE, only the 5 base choices are listed.
            try (ActivityController<StreamSettings> controller = openStreamSettings()) {
                StreamSettings screen = controller.get();
                SettingsStructureTest.settle(screen);
                StreamSettings.SettingsFragment ctrl = SettingsStructureTest.open(screen, StreamSettings.CONTROLLER_SECTION);
                org.robolectric.Shadows.shadowOf(android.os.Looper.getMainLooper()).idle();
                assertFalse(screen.anyGamepadOverridePc);
                android.preference.ListPreference pref = (android.preference.ListPreference)
                        ctrl.getPreferenceScreen().findPreference(PreferenceConfiguration.EMULATED_CONTROLLER_PREF_STRING);
                assertNotNull(pref);
                assertEquals(5, pref.getEntryValues().length);
            }

            // Once a saved PC advertises GamepadOverrideVersion=1, all 11 choices are offered.
            assertTrue(db.updateComputer(pc));
            HostCapabilities caps = TestHosts.caps(TestHosts.serverInfo("rubylight-serverinfo.xml")
                    .replace("</root>", "<GamepadOverrideVersion>1</GamepadOverrideVersion></root>"));
            HostCapabilityCache.save(app, uuid, caps);
            try (ActivityController<StreamSettings> controller = openStreamSettings()) {
                StreamSettings screen = controller.get();
                SettingsStructureTest.settle(screen);
                StreamSettings.SettingsFragment ctrl = SettingsStructureTest.open(screen, StreamSettings.CONTROLLER_SECTION);
                org.robolectric.Shadows.shadowOf(android.os.Looper.getMainLooper()).idle();
                assertTrue(screen.anyGamepadOverridePc);
                android.preference.ListPreference pref = (android.preference.ListPreference)
                        ctrl.getPreferenceScreen().findPreference(PreferenceConfiguration.EMULATED_CONTROLLER_PREF_STRING);
                assertNotNull(pref);
                assertEquals(EmulatedControllerPolicy.ALL_VALUES.length, pref.getEntryValues().length);
            }
        } finally {
            main.edit().clear().commit();
            HostCapabilityCache.forget(app, uuid);
            db.deleteComputer(pc);
            db.close();
        }
    }
}
