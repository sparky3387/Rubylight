package com.limelight.ui;

import android.app.Activity;
import android.widget.LinearLayout;
import android.widget.Toast;

import com.limelight.R;
import com.limelight.binding.video.UpscalingPolicy;
import com.limelight.nativeapi.HubSyncController;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.Json;
import com.limelight.preferences.HostStreamProfile;
import com.limelight.preferences.PreferenceConfiguration;
import com.limelight.utils.Dialog;

import java.util.LinkedHashSet;
import java.util.Locale;
import java.util.Set;

/**
 * Synced Host Hub profiles, host-override badges, and concurrent-edit conflict chooser rendered
 * in Nightjar's zero-blur Material {@link ActionSheet} with full D-pad/TV and TalkBack support.
 */
public final class HubProfileSheet {
    private HubProfileSheet() {}

    /** Opens the synced profiles & host-overrides sheet for {@code hostUuid} (optional {@code appId}). */
    public static void show(Activity activity, ComputerDetails computer, int appId,
                            HubSyncController.HubBackend backend) {
        show(activity, computer, appId, backend, null);
    }

    /**
     * Opens the synced profiles & host-overrides sheet, invoking {@code onProfileApplied} after
     * a synced profile's stream overrides are applied to the PC's {@link HostStreamProfile}.
     */
    public static void show(Activity activity, ComputerDetails computer, int appId,
                            HubSyncController.HubBackend backend, Runnable onProfileApplied) {
        ActionSheet sheet = buildSheet(activity, computer, appId, backend, onProfileApplied);
        if (sheet != null) {
            sheet.show();
        }
    }

    static ActionSheet buildSheet(Activity activity, ComputerDetails computer, int appId,
                                  HubSyncController.HubBackend backend, Runnable onProfileApplied) {
        if (activity == null || computer == null || computer.uuid == null) return null;
        HubSyncController.HostState state = HubSyncController.stateFor(activity, computer.uuid);
        ActionSheet sheet = new ActionSheet(activity, activity.getString(R.string.hub_sync_sheet_title));
        sheet.setSubtitle(statusText(activity, state));
        LinearLayout group = sheet.addGroup();

        if (state.status == HubSyncController.SyncStatus.PERMISSION_DENIED) {
            sheet.addNote(group, activity.getString(R.string.hub_sync_permission_denied), true);
        } else if (state.status == HubSyncController.SyncStatus.OFFLINE_DEGRADED && !state.outbox.isEmpty()) {
            sheet.addNote(group, activity.getString(R.string.hub_sync_offline_saved), false);
        }

        if (state.pendingConflict != null) {
            HubSyncController.HubBackend effective =
                    backend != null ? backend : HubSyncController.backendFor(activity, computer);
            addConflictSection(activity, sheet, group, computer.uuid, state.pendingConflict, effective);
        }

        addOverrideSection(activity, sheet, group, state.snapshot, appId);
        addProfilesSection(activity, sheet, group, computer.uuid, state.snapshot, onProfileApplied);
        for (int i = 0; i < group.getChildCount(); i++) {
            android.view.View child = group.getChildAt(i);
            if (child instanceof com.google.android.material.button.MaterialButton
                    && child.isFocusable() && child.isEnabled()) {
                sheet.setFirstAction(child);
                break;
            }
        }
        return sheet;
    }

    /**
     * Copies supported fields from a synced profile's {@code stream} JSON object into {@code target}.
     *
     * @return {@code true} if at least one applicable stream override was written.
     */
    public static boolean applyStreamFields(HostStreamProfile target, Json.Obj stream) {
        if (target == null || stream == null) return false;
        boolean applied = false;

        int w = stream.optInt("width", 0);
        int h = stream.optInt("height", 0);
        if (w >= 64 && w <= 16384 && h >= 64 && h <= 16384) {
            target.nativeResolution = false;
            target.width = w;
            target.height = h;
            applied = true;
        }

        int fps = stream.optInt("fps", 0);
        int refreshX100 = fps * 100;
        if (fps > 0 && refreshX100 >= 100 && refreshX100 <= 100000) {
            target.refreshRateX100 = refreshX100;
            applied = true;
        }

        int bitrateKbps = stream.optInt("bitrate_kbps", 0);
        if (bitrateKbps >= 500 && bitrateKbps <= StreamConfiguration.PYROWAVE_MAX_BITRATE_KBPS) {
            target.bitrate = bitrateKbps;
            applied = true;
        }

        PreferenceConfiguration.FormatOption codec = parseCodec(stream.optString("codec", null));
        if (codec != null) {
            target.codec = codec;
            applied = true;
        }

        Object hdrRaw = stream.raw("hdr");
        if (hdrRaw instanceof Boolean) {
            target.hdr = (Boolean) hdrRaw;
            applied = true;
        }

        UpscalingPolicy.Mode upscaling = parseUpscaling(stream.optString("upscaling", null));
        if (upscaling != null) {
            target.upscalingMode = upscaling;
            applied = true;
        }

        int scale = stream.optInt("resolution_scale_pct", 0);
        if (scale >= 50 && scale <= 200) {
            target.renderScale = scale;
            applied = true;
        }

        Object hostAudioRaw = stream.raw("play_audio_on_host");
        if (hostAudioRaw instanceof Boolean) {
            target.playHostAudio = (Boolean) hostAudioRaw;
            applied = true;
        }

        return applied;
    }

    /** Whether {@code stream} contains at least one field applicable to {@link HostStreamProfile}. */
    public static boolean hasApplicableStreamFields(Json.Obj stream) {
        return applyStreamFields(new HostStreamProfile(), stream);
    }

    private static PreferenceConfiguration.FormatOption parseCodec(String raw) {
        if (raw == null || raw.isEmpty()) return null;
        switch (raw.trim().toLowerCase(Locale.ROOT)) {
            case "auto":
                return PreferenceConfiguration.FormatOption.AUTO;
            case "h264":
            case "neverh265":
            case "force_h264":
                return PreferenceConfiguration.FormatOption.FORCE_H264;
            case "hevc":
            case "h265":
            case "forceh265":
            case "force_hevc":
                return PreferenceConfiguration.FormatOption.FORCE_HEVC;
            case "av1":
            case "forceav1":
            case "force_av1":
                return PreferenceConfiguration.FormatOption.FORCE_AV1;
            case "pyrowave":
            case "forcepyrowave":
            case "force_pyrowave":
                return PreferenceConfiguration.FormatOption.FORCE_PYROWAVE;
            default:
                return null;
        }
    }

    private static UpscalingPolicy.Mode parseUpscaling(String raw) {
        if (raw == null || raw.isEmpty()) return null;
        switch (raw.trim().toLowerCase(Locale.ROOT)) {
            case "off":
                return UpscalingPolicy.Mode.OFF;
            case "bilinear":
                return UpscalingPolicy.Mode.BILINEAR;
            case "fsr1":
                return UpscalingPolicy.Mode.FSR1;
            case "sgsr1":
            case "sgsr2":
                return UpscalingPolicy.Mode.SGSR1;
            default:
                return null;
        }
    }

    private static String statusText(Activity activity, HubSyncController.HostState state) {
        if (state.pendingConflict != null) {
            return activity.getString(R.string.hub_sync_conflict_title);
        }
        if (state.snapshot != null) {
            return activity.getString(R.string.hub_sync_revision,
                    state.snapshot.optLong("snapshot_revision", 1L));
        }
        return activity.getString(R.string.hub_sync_not_loaded);
    }

    private static void addConflictSection(Activity activity, ActionSheet sheet, LinearLayout group,
                                           String hostUuid, Json.Obj conflict,
                                           HubSyncController.HubBackend backend) {
        sheet.addSection(group, R.string.hub_sync_conflict_title);
        sheet.addNote(group, activity.getString(R.string.hub_sync_conflict_body), true);
        sheet.addAction(group, R.drawable.ic_arrow_back, activity.getString(R.string.hub_sync_keep_mine))
                .setOnClickListener(v -> {
                    HubSyncController.resolveConflictAsync(activity, hostUuid, "keep_mine", backend);
                    sheet.dismiss();
                });
        sheet.addAction(group, R.drawable.ic_monitor, activity.getString(R.string.hub_sync_use_pc))
                .setOnClickListener(v -> {
                    HubSyncController.resolveConflictAsync(activity, hostUuid, "use_host", backend);
                    sheet.dismiss();
                });
        sheet.addAction(group, R.drawable.ic_copy, activity.getString(R.string.hub_sync_save_copy))
                .setOnClickListener(v -> {
                    HubSyncController.resolveConflictAsync(activity, hostUuid, "save_copy", backend);
                    sheet.dismiss();
                });
    }

    private static void addOverrideSection(Activity activity, ActionSheet sheet, LinearLayout group,
                                           Json.Obj snapshot, int appId) {
        if (snapshot == null) return;
        Json.Arr overrides = snapshot.optArray("host_overrides_summary");
        if (overrides == null || overrides.length() == 0) return;
        Set<String> keys = new LinkedHashSet<>();
        for (int i = 0; i < overrides.length(); i++) {
            Json.Obj entry = overrides.optObject(i);
            if (entry == null) continue;
            long targetApp = entry.optLong("app_id", 0L);
            if (targetApp == appId || targetApp == 0L) {
                Json.Arr locked = entry.optArray("locked_keys");
                if (locked != null) {
                    for (int j = 0; j < locked.length(); j++) {
                        String key = locked.optString(j, "");
                        if (!key.isEmpty()) keys.add(key);
                    }
                }
            }
        }
        if (keys.isEmpty()) return;
        sheet.addSection(group, R.string.hub_override_badge);
        sheet.addAction(group, R.drawable.ic_speed, activity.getString(R.string.hub_override_badge))
                .setOnClickListener(v -> Dialog.displayDialog(
                        activity,
                        activity.getString(R.string.hub_override_badge),
                        activity.getString(R.string.hub_override_explain, String.join(", ", keys)),
                        false));
    }

    private static void addProfilesSection(Activity activity, ActionSheet sheet, LinearLayout group,
                                           String hostUuid, Json.Obj snapshot, Runnable onProfileApplied) {
        if (snapshot == null) return;
        Json.Arr profiles = snapshot.optArray("profiles");
        if (profiles == null || profiles.length() == 0) {
            sheet.addNote(group, activity.getString(R.string.hub_sync_no_profiles), false);
            return;
        }
        sheet.addSection(group, R.string.hub_sync_profiles_section);
        for (int i = 0; i < profiles.length(); i++) {
            Json.Obj p = profiles.optObject(i);
            if (p == null) continue;
            String name = p.optString("name", p.optString("id"));
            Json.Obj stream = p.optObject("stream");
            String desc = summarizeStream(activity, stream);
            if (hasApplicableStreamFields(stream)) {
                String label = desc.isEmpty() ? name : name + " · " + desc;
                sheet.addAction(group, R.drawable.ic_monitor, label).setOnClickListener(v -> {
                    HostStreamProfile existing = HostStreamProfile.load(activity, hostUuid);
                    HostStreamProfile updated = existing != null ? existing : new HostStreamProfile();
                    if (applyStreamFields(updated, stream)) {
                        updated.save(activity, hostUuid);
                        Toast.makeText(activity, R.string.host_profile_saved, Toast.LENGTH_SHORT).show();
                        if (onProfileApplied != null) onProfileApplied.run();
                    }
                    sheet.dismiss();
                });
            } else {
                sheet.addInfo(group, name, desc);
            }
        }
    }

    private static String summarizeStream(Activity activity, Json.Obj stream) {
        if (stream == null) return "";
        int w = stream.optInt("width", 0);
        int h = stream.optInt("height", 0);
        int fps = stream.optInt("fps", 0);
        int bitrateKbps = stream.optInt("bitrate_kbps", 0);
        int scale = stream.optInt("resolution_scale_pct", 0);
        String codec = stream.optString("codec", "");
        Object hdrRaw = stream.raw("hdr");
        Object hostAudioRaw = stream.raw("play_audio_on_host");
        StringBuilder sb = new StringBuilder();
        if (w > 0 && h > 0) sb.append(w).append('×').append(h);
        if (fps > 0) {
            if (sb.length() > 0) sb.append(' ');
            sb.append(fps).append(' ').append(activity.getString(R.string.fps_suffix_fps));
        }
        if (bitrateKbps >= 500) {
            if (sb.length() > 0) sb.append(" · ");
            if (bitrateKbps < 1000) {
                sb.append(bitrateKbps).append(" kbps");
            } else if (bitrateKbps % 1000 == 0) {
                sb.append(bitrateKbps / 1000).append(" Mbps");
            } else {
                sb.append(String.format(Locale.getDefault(), "%.1f Mbps", bitrateKbps / 1000.0));
            }
        }
        if (codec != null && !codec.isEmpty()) {
            if (sb.length() > 0) sb.append(" · ");
            sb.append(codec.toUpperCase(Locale.ROOT));
        }
        if (Boolean.TRUE.equals(hdrRaw)) {
            if (sb.length() > 0) sb.append(" · ");
            sb.append("HDR");
        }
        if (scale > 0) {
            if (sb.length() > 0) sb.append(" · ");
            sb.append(scale).append('%');
        }
        if (hostAudioRaw instanceof Boolean) {
            if (sb.length() > 0) sb.append(" · ");
            sb.append(activity.getString(R.string.title_checkbox_host_audio))
                    .append(": ")
                    .append(activity.getString((Boolean) hostAudioRaw
                            ? R.string.host_profile_on : R.string.host_profile_off));
        }
        return sb.toString();
    }
}
