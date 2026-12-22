package com.limelight.preferences;

import android.app.Application;
import android.content.Context;
import android.content.Intent;
import android.preference.Preference;
import android.preference.PreferenceManager;
import android.view.View;
import android.widget.TextView;

import androidx.appcompat.app.AlertDialog;
import androidx.appcompat.widget.SearchView;

import com.limelight.PcViewLifecycleTest;
import com.limelight.R;
import com.limelight.computers.HostCapabilityCache;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.http.TestHosts;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.Shadows;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowDialog;
import org.robolectric.shadows.ShadowLooper;

import static org.junit.Assert.*;

/** The Settings overhaul: clear scope, inherited-state wording, and discoverable search/details. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 28, qualifiers = "en", application = Application.class,
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class SettingsOverhaulTest {
    private final Application app = RuntimeEnvironment.getApplication();

    @After
    public void clear() {
        PreferenceManager.getDefaultSharedPreferences(app).edit().clear().commit();
        app.getSharedPreferences("SettingsScreenState", Context.MODE_PRIVATE).edit().clear().commit();
        for (String name : new String[] {StreamProfiles.PREFERENCES, "AppStreamSettings", "HostStreamProfiles"}) {
            app.getSharedPreferences(name, Context.MODE_PRIVATE).edit().clear().commit();
        }
        HostCapabilityCache.forget(app, "ux-pc");
    }

    private static void settle(StreamSettings screen) {
        ShadowLooper.idleMainLooper(300, java.util.concurrent.TimeUnit.MILLISECONDS);
        screen.getFragmentManager().executePendingTransactions();
    }

    private static void click(Preference preference) {
        preference.getOnPreferenceClickListener().onPreferenceClick(preference);
        ShadowLooper.idleMainLooper();
    }

    @Test
    public void theLandingPageNamesTheScopeAndItsSearchOpens() {
        StreamSettings.rememberRail(app, false);
        try (ActivityController<StreamSettings> controller = Robolectric.buildActivity(StreamSettings.class).setup().visible()) {
            StreamSettings screen = controller.get();
            settle(screen);
            TextView title = (TextView) screen.findViewById(R.id.settings_title);
            assertEquals(View.VISIBLE, title.getVisibility());
            assertEquals(screen.getString(R.string.settings_blanket_defaults), title.getText().toString());
            assertEquals(screen.getString(R.string.settings_defaults_scope), screen.contextLabel.getText().toString());
            assertTrue(screen.findViewById(R.id.settings_search_button).performClick());
            assertEquals(View.VISIBLE, ((SearchView) screen.findViewById(R.id.settings_search)).getVisibility());
        }
    }

    @Test
    @Config(qualifiers = "w1280dp-h800dp-land-mdpi")
    public void wideScreensShowTheSearchActionWithItsLabel() {
        try (ActivityController<StreamSettings> controller = Robolectric.buildActivity(StreamSettings.class).setup().visible()) {
            StreamSettings screen = controller.get();
            settle(screen);
            View button = screen.findViewById(R.id.settings_search_button);
            TextView label = (TextView) button.findViewById(R.id.settings_search_label);
            assertNotNull(label);
            assertEquals(View.VISIBLE, label.getVisibility());
            assertEquals(screen.getString(R.string.settings_search_hint), label.getText().toString());
            assertTrue(button.performClick());
            assertEquals(View.VISIBLE, ((SearchView) screen.findViewById(R.id.settings_search)).getVisibility());
        }
    }

    @Test
    public void gameAndPcSettingsStateTheirScopeAndDetailsExpandInPlace() {
        HostCapabilityCache.save(app, "ux-pc", TestHosts.rubylight());
        for (boolean game : new boolean[] {true, false}) {
            Intent intent = game ? HostStreamSettings.intentForGame(app, "ux-pc", "Den PC", "game-1", 12, "Racer")
                    : new Intent(app, HostStreamSettings.class).putExtra("host_uuid", "ux-pc").putExtra("host_name", "Den PC");
            try (ActivityController<HostStreamSettings> controller = Robolectric.buildActivity(HostStreamSettings.class, intent).setup()) {
                HostStreamSettings screen = controller.get();
                FoldPreference scope = scope(screen);
                assertEquals(screen.getString(game ? R.string.settings_scope_game : R.string.settings_scope_pc), scope.getTitle());
                assertFalse(scope.isExpanded());
                assertEquals(controller.get().getString(R.string.settings_only_changes), scope.getSummary());
                click(scope);
                assertTrue(scope.isExpanded());
                String help = scope.getSummary().toString();
                assertTrue(help.contains(screen.getString(R.string.profiles_order_no_mobile)));
                assertTrue(help.contains(screen.getString(game ? R.string.layers_footer : R.string.host_profile_footer)));
                controller.recreate();
                scope = scope(controller.get());
                assertTrue("details stay open across recreation", scope.isExpanded());
                assertEquals(help, scope.getSummary());
                click(scope);
                assertFalse(scope.isExpanded());
                assertEquals(controller.get().getString(R.string.settings_only_changes), scope.getSummary());
            }
        }
    }

    private static FoldPreference scope(HostStreamSettings screen) {
        android.preference.PreferenceFragment settings = (android.preference.PreferenceFragment)
                screen.getFragmentManager().findFragmentById(R.id.host_profile_settings);
        return (FoldPreference) settings.getPreferenceScreen().getPreference(0);
    }

    @Test
    public void sectionMoreRowsExposeTheirExpandedStateAndKeepThePlainLabel() {
        try (ActivityController<StreamSettings> controller = Robolectric.buildActivity(StreamSettings.class).setup().visible()) {
            StreamSettings screen = controller.get();
            screen.moreOpen.remove("video");
            screen.showSection("video");
            settle(screen);
            StreamSettings.SettingsFragment fragment = (StreamSettings.SettingsFragment)
                    screen.getFragmentManager().findFragmentById(R.id.stream_settings);
            Preference more = fragment.findPreference(StreamSettings.MORE_PREFIX + "video");
            assertTrue(more instanceof FoldPreference);
            assertFalse(((FoldPreference) more).isExpanded());
            assertEquals(screen.getString(R.string.settings_more), more.getTitle().toString());
            click(more);
            assertTrue(((FoldPreference) more).isExpanded());
            assertEquals(screen.getString(R.string.settings_more), more.getTitle().toString());
            click(more);
            assertFalse(((FoldPreference) more).isExpanded());
        }
    }

    @Test
    public void inheritedRowsPointToMainSettingsAndPickersOfferReturningToIt() {
        HostCapabilityCache.save(app, "ux-pc", TestHosts.rubylight());
        Intent pcIntent = new Intent(app, HostStreamSettings.class).putExtra("host_uuid", "ux-pc").putExtra("host_name", "Den PC");
        ActivityController<HostStreamSettings> controller = Robolectric.buildActivity(HostStreamSettings.class, pcIntent).setup();
        try {
            HostStreamSettings screen = controller.get();
            HostStreamSettings.SettingsFragment fragment = (HostStreamSettings.SettingsFragment)
                    screen.getFragmentManager().findFragmentById(R.id.host_profile_settings);
            Preference resolution = fragment.findPreference("resolution");
            Preference hdr = fragment.findPreference("hdr");
            String fromMain = screen.getString(R.string.settings_from_main);
            assertTrue(String.valueOf(resolution.getSummary()), String.valueOf(resolution.getSummary()).contains(fromMain));
            assertTrue(String.valueOf(hdr.getSummary()), String.valueOf(hdr.getSummary()).contains(fromMain));

            click(resolution);
            AlertDialog resolutionDialog = (AlertDialog) ShadowDialog.getLatestDialog();
            String inherit = resolutionDialog.getListView().getItemAtPosition(0).toString();
            assertTrue(inherit, inherit.startsWith(screen.getString(R.string.settings_using_main)));
            assertEquals(0, resolutionDialog.getListView().getCheckedItemPosition());
            resolutionDialog.dismiss();

            // Pick this PC's own value, then use the picker's first choice to return to inherited main settings.
            click(hdr);
            AlertDialog hdrDialog = (AlertDialog) ShadowDialog.getLatestDialog();
            assertTrue(String.valueOf(hdrDialog.getListView().getAdapter().getItem(0)),
                    String.valueOf(hdrDialog.getListView().getAdapter().getItem(0))
                            .startsWith(screen.getString(R.string.settings_using_main)));
            hdrDialog.getListView().performItemClick(null, 1, 1);
            ShadowLooper.idleMainLooper();
            assertFalse(String.valueOf(hdr.getSummary()).contains(fromMain));
            click(hdr);
            hdrDialog = (AlertDialog) ShadowDialog.getLatestDialog();
            assertEquals(screen.getString(R.string.settings_using_main) + " · " + screen.getString(R.string.host_profile_off),
                    String.valueOf(hdrDialog.getListView().getAdapter().getItem(0)));
            hdrDialog.getListView().performItemClick(null, 0, 0);
            ShadowLooper.idleMainLooper();
            assertTrue("returning to main settings restores the inherited state",
                    String.valueOf(hdr.getSummary()).contains(fromMain));
            assertFalse(screen.findViewById(R.id.host_profile_save).isEnabled());
        } finally {
            controller.pause().stop().destroy();
        }
    }
}
