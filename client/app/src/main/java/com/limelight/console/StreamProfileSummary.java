package com.limelight.console;

import android.content.Context;

import com.limelight.R;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.preferences.PreferenceConfiguration;
import com.limelight.preferences.StreamLayersText;

import java.util.Locale;

/**
 * The stream settings a game would start with on a host, for the detail screen: the values the existing
 * layers resolve (main settings, a profile, the host's and the game's own values) and which layers apply.
 */
public final class StreamProfileSummary {
    public final String values;
    public final String layers;

    private StreamProfileSummary(String values, String layers) {
        this.values = values;
        this.layers = layers;
    }

    public static StreamProfileSummary of(Context context, ComputerDetails host, String appUuid, int appId) {
        return of(context, host, appUuid, null, appId);
    }

    public static StreamProfileSummary of(Context context, ComputerDetails host, String appUuid, String stableId, int appId) {
        PreferenceConfiguration config = PreferenceConfiguration.readPreferences(context, host.uuid, host.caps,
                appUuid, stableId, appId, null, null);
        String layers = config.layers == null ? null : StreamLayersText.applied(context, config.layers);
        if (config.layers != null) {
            if (config.layers.gameApplied) {
                String own = context.getString(R.string.game_uses_overrides);
                // Keep network decisions, PC layers and mobile data limits visible when combined.
                layers = config.layers.pcApplied || config.layers.profileName != null || config.layers.bitrateLimited
                        ? context.getString(R.string.settings_joined, own, layers) : own;
            } else if (config.layers.pcApplied && config.layers.profileName == null && !config.layers.bitrateLimited) {
                layers = context.getString(R.string.game_uses_pc);
            }
        }
        return new StreamProfileSummary(values(context, config.width, config.height, config.fps, config.bitrate), layers);
    }

    static String values(Context context, int width, int height, int fps, int bitrateKbps) {
        String mbps = bitrateKbps % 1000 == 0 ? Integer.toString(bitrateKbps / 1000)
                : String.format(Locale.getDefault(), "%.1f", bitrateKbps / 1000f);
        return context.getString(R.string.console_profile_values, width, height, fps, mbps);
    }

    /** The second line: the layers in force, or a note that the main settings apply. */
    public String layersOrMain(Context context) {
        return layers != null ? layers : context.getString(R.string.game_uses_defaults);
    }
}
