/** The landing page reuses the actual Video, Display, Controller and Audio preferences and their listeners. */
package com.limelight.preferences;

import android.content.Context;
import android.content.Intent;
import android.preference.Preference;
import android.preference.PreferenceCategory;
import android.preference.PreferenceScreen;
import android.widget.Toast;

import com.limelight.R;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.ui.NavigationDialogBuilder;
import com.limelight.utils.FrontendExporter;
import com.limelight.utils.UiHelper;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

final class SettingsEssentials {
    static final String SECTION = "essentials";
    static final String[] GROUPS = {"category_video_main", "category_basic_settings",
            "category_display_main", "category_controller_main", "category_audio_main"};
    static boolean includesGroup(String category) {
        for (String key : GROUPS) if (key.equals(category)) return true;
        return false;
    }
    static final List<String> KEYS = Arrays.asList(PreferenceConfiguration.RESOLUTION_PREF_STRING,
            PreferenceConfiguration.FPS_PREF_STRING, StreamSettings.AUTOMATIC_BITRATE_KEY,
            PreferenceConfiguration.BITRATE_PREF_STRING, SettingsPreviews.HDR,
            AutoBitrateChoice.SETTINGS_KEY, PreferenceConfiguration.VIDEO_FORMAT_PREF_STRING, SettingRules.FRAME_PACING,
            StreamSettings.CONTROLLERS_KEY, PreferenceConfiguration.AUDIO_CONFIG_PREF_STRING);

    private SettingsEssentials() { }

    static boolean showing(StreamSettings activity) {
        return SECTION.equals(activity.section) && activity.searchQuery.isEmpty();
    }

    /** Keep navigation out of the searchable setting catalog. A phone has no permanent side rail. */
    static void navigation(StreamSettingsFragment fragment, PreferenceScreen screen) {
        StreamSettings activity = (StreamSettings) fragment.getActivity();
        PreferenceCategory actions = new PreferenceCategory(activity);
        actions.setOrder(Integer.MAX_VALUE - 2);
        actions.setLayoutResource(R.layout.settings_category_spacer);
        screen.addPreference(actions);
        if (!activity.twoPane) {
            action(actions, "all_sections", R.string.settings_categories, () -> activity.showSection(null));
        }
        FoldPreference customize = new FoldPreference(activity, null);
        customize.setKey("customize");
        customize.setTitle(R.string.settings_customize);
        customize.setLayoutResource(R.layout.settings_host_fold);
        actions.addPreference(customize);
        PreferenceCategory choices = new PreferenceCategory(activity);
        choices.setOrder(Integer.MAX_VALUE - 1);
        choices.setTitle(R.string.settings_overrides);
        choices.setLayoutResource(R.layout.settings_category);
        customize.setOnPreferenceClickListener(pref -> {
            boolean open = !customize.isExpanded();
            customize.setExpanded(open);
            if (open) {
                screen.addPreference(choices);
                if (choices.getPreferenceCount() == 0) {
                    action(choices, "custom_pc", R.string.pc_settings_title, () -> choosePc(fragment, false));
                    action(choices, "custom_game", R.string.game_settings_title, () -> choosePc(fragment, true));
                    action(choices, StreamSettings.PROFILES_KEY, R.string.profiles_title,
                            () -> fragment.startActivity(new Intent(activity, StreamProfilesActivity.class)));
                }
            } else {
                screen.removePreference(choices);
            }
            return true;
        });
    }

    private static void action(PreferenceCategory group, String key, int title, Runnable open) {
        Preference row = new Preference(group.getContext());
        row.setKey(key);
        row.setPersistent(false);
        row.setTitle(title);
        if (StreamSettings.PROFILES_KEY.equals(key)) {
            row.setSummary(StreamSettingsSearchAndSummaries.profilesSummary(group.getContext()));
        }
        row.setLayoutResource(R.layout.settings_section);
        row.setOnPreferenceClickListener(pref -> {
            open.run();
            return true;
        });
        group.addPreference(row);
    }

    private static void choosePc(StreamSettingsFragment fragment, boolean game) {
        StreamSettingsRowBindings.withSavedPcs(fragment, (saved, ignored) -> {
            StreamSettings activity = (StreamSettings) fragment.getActivity();
            if (activity == null || !showing(activity)) return;
            List<ComputerDetails> pcs = new ArrayList<>();
            for (ComputerDetails pc : saved) if (pc.serverCert != null) pcs.add(pc);
            if (pcs.isEmpty()) {
                Toast.makeText(activity, R.string.files_no_pc, Toast.LENGTH_LONG).show();
                return;
            }
            String[] names = new String[pcs.size()];
            for (int i = 0; i < names.length; i++) names[i] = pcs.get(i).displayName();
            UiHelper.showDialog(activity, new NavigationDialogBuilder(activity)
                    .setTitle(game ? R.string.game_settings_title : R.string.pc_settings_title)
                    .setItems(names, (dialog, which) -> {
                        ComputerDetails pc = pcs.get(which);
                        if (game) chooseGame(fragment, pc);
                        else HostStreamSettings.show(activity, pc.uuid, pc.name);
                    }).setNegativeButton(android.R.string.cancel, null).create());
        });
    }

    /** Use the cached, visible library. Opening Settings never starts a network scan. */
    private static void chooseGame(StreamSettingsFragment fragment, ComputerDetails pc) {
        StreamSettings activity = (StreamSettings) fragment.getActivity();
        Context context = activity.getApplicationContext();
        activity.savedPcReader.execute(() -> {
            List<NvApp> games = new FrontendExporter(context, pc).loadApps();
            games.removeIf(NvApp::isControlAction);
            games.sort((a, b) -> String.CASE_INSENSITIVE_ORDER.compare(a.getAppName(), b.getAppName()));
            activity.runOnUiThread(() -> {
                if (!fragment.isAdded() || activity.isFinishing() || activity.isDestroyed() || !showing(activity)) return;
                if (games.isEmpty()) {
                    Toast.makeText(activity, R.string.frontend_export_no_apps, Toast.LENGTH_LONG).show();
                    return;
                }
                String[] names = new String[games.size()];
                for (int i = 0; i < names.length; i++) names[i] = games.get(i).getAppName();
                UiHelper.showDialog(activity, new NavigationDialogBuilder(activity)
                        .setTitle(pc.displayName()).setItems(names, (dialog, which) -> {
                            NvApp game = games.get(which);
                            HostStreamSettings.showGame(activity, pc.uuid, pc.name, game.getAppUuid(),
                                    game.getAppId(), game.getAppName());
                        }).setNegativeButton(android.R.string.cancel, null).create());
            });
        });
    }
}
