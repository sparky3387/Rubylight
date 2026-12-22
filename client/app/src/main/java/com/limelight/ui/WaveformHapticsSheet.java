package com.limelight.ui;

import android.app.Activity;
import android.content.Context;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.TextView;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;
import com.limelight.binding.input.haptics.WaveformBackendRegistry;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * In-stream Control Center sheet displaying discovered USB waveform haptics controllers
 * (Sony DualSense USB and Razer Kishi V2 / Ultra Sensa HD), route status, USB permission
 * request triggers, cancellable L -> R test pulses, and the opt-in waveform-to-rumble fallback switch.
 *
 * <p>Patches route status notes and test-pulse buttons in place whenever route structure is
 * unchanged, and preserves D-pad focus across structural rebuilds so live playback/test updates
 * never drop controller focus.
 */
public final class WaveformHapticsSheet {
    private static final String KEY_FALLBACK = "fallback";

    /** Callback sink for route permission/test triggers and fallback toggle. */
    public interface Callbacks {
        void onRequestPermission(String deviceKey);
        void onToggleTestPulse(String deviceKey);
        void onFallbackToggled(boolean enabled);
        void onClosed();
    }

    private static final class RouteBinding {
        final String deviceKey;
        final boolean hasGrantButton;
        final boolean hasTestButton;
        final TextView statusNote;
        final MaterialButton testButton;

        RouteBinding(
                String deviceKey,
                boolean hasGrantButton,
                boolean hasTestButton,
                TextView statusNote,
                MaterialButton testButton) {
            this.deviceKey = deviceKey;
            this.hasGrantButton = hasGrantButton;
            this.hasTestButton = hasTestButton;
            this.statusNote = statusNote;
            this.testButton = testButton;
        }
    }

    private final Context context;
    private final ActionSheet sheet;
    private final LinearLayout root;
    private final Callbacks callbacks;

    private List<WaveformBackendRegistry.RouteSnapshot> routes = new ArrayList<>();
    private boolean fallbackEnabled;
    private final List<RouteBinding> routeBindings = new ArrayList<>();
    private final Map<String, View> focusables = new LinkedHashMap<>();
    private MaterialButton fallbackToggle;

    public WaveformHapticsSheet(
            Activity activity,
            List<WaveformBackendRegistry.RouteSnapshot> initialRoutes,
            boolean initialFallbackEnabled,
            Callbacks callbacks) {
        this.context = activity;
        this.routes = initialRoutes != null ? new ArrayList<>(initialRoutes) : new ArrayList<>();
        this.fallbackEnabled = initialFallbackEnabled;
        this.callbacks = callbacks;

        this.sheet = new ActionSheet(activity, activity.getString(R.string.stream_waveform_haptics_menu));
        this.root = sheet.addGroup();
        this.sheet.setOnClosed(() -> {
            if (callbacks != null) callbacks.onClosed();
        });
        rebuild();
    }

    public ActionSheet dialog() {
        return sheet;
    }

    MaterialButton testButtonFor(String deviceKey) {
        for (RouteBinding b : routeBindings) {
            if (b.deviceKey.equals(deviceKey)) {
                return b.testButton;
            }
        }
        return null;
    }

    public void update(List<WaveformBackendRegistry.RouteSnapshot> nextRoutes, boolean nextFallbackEnabled) {
        List<WaveformBackendRegistry.RouteSnapshot> next =
                nextRoutes != null ? new ArrayList<>(nextRoutes) : new ArrayList<>();
        this.routes = next;
        this.fallbackEnabled = nextFallbackEnabled;
        if (matchesStructure(next)) {
            patchInPlace();
        } else {
            rebuild();
        }
    }

    private boolean matchesStructure(List<WaveformBackendRegistry.RouteSnapshot> next) {
        if (fallbackToggle == null || routeBindings.size() != next.size()) {
            return false;
        }
        for (int i = 0; i < next.size(); i++) {
            RouteBinding b = routeBindings.get(i);
            WaveformBackendRegistry.RouteSnapshot r = next.get(i);
            if (!b.deviceKey.equals(r.deviceKey)
                    || b.hasGrantButton != r.canRequestPermission
                    || b.hasTestButton != r.canTest) {
                return false;
            }
        }
        return true;
    }

    private void patchInPlace() {
        for (int i = 0; i < routes.size(); i++) {
            WaveformBackendRegistry.RouteSnapshot route = routes.get(i);
            RouteBinding b = routeBindings.get(i);
            b.statusNote.setText(formatStatusLine(route));
            if (b.testButton != null) {
                b.testButton.setText(context.getString(route.testing
                        ? R.string.waveform_haptics_stop_test
                        : R.string.waveform_haptics_test_pulse));
                b.testButton.setIconResource(route.testing ? R.drawable.ic_stop : R.drawable.ic_play);
                StreamMenuCatalog.markToggleRow(b.testButton, route.testing);
            }
        }
        if (fallbackToggle != null) {
            StreamMenuCatalog.markToggleRow(fallbackToggle, fallbackEnabled);
        }
    }

    private String focusedKey() {
        View current = root.findFocus();
        if (current == null) {
            return null;
        }
        for (Map.Entry<String, View> entry : focusables.entrySet()) {
            if (entry.getValue() == current) {
                return entry.getKey();
            }
        }
        return null;
    }

    private void rebuild() {
        String restoreKey = focusedKey();
        root.removeAllViews();
        routeBindings.clear();
        focusables.clear();

        sheet.addSection(root, R.string.waveform_haptics_sheet_routes);
        if (routes.isEmpty()) {
            sheet.addNote(root, context.getString(R.string.waveform_haptics_sheet_none), false);
        } else {
            for (WaveformBackendRegistry.RouteSnapshot route : routes) {
                addRouteCard(route);
            }
        }

        sheet.addSection(root, R.string.waveform_haptics_fallback_section);
        fallbackToggle = sheet.addAction(root, R.drawable.ic_gamepad,
                context.getString(R.string.title_waveform_rumble_fallback));
        StreamMenuCatalog.markToggleRow(fallbackToggle, fallbackEnabled);
        fallbackToggle.setOnClickListener(v -> {
            fallbackEnabled = !fallbackEnabled;
            StreamMenuCatalog.markToggleRow(fallbackToggle, fallbackEnabled);
            if (callbacks != null) {
                callbacks.onFallbackToggled(fallbackEnabled);
            }
        });
        focusables.put(KEY_FALLBACK, fallbackToggle);
        sheet.addNote(root, context.getString(R.string.waveform_haptics_fallback_note), false);

        for (View focusable : focusables.values()) {
            if (focusable instanceof MaterialButton) {
                sheet.setFirstAction((MaterialButton) focusable);
                break;
            }
        }

        if (restoreKey != null) {
            View target = focusables.get(restoreKey);
            if (target != null) {
                target.requestFocus();
            }
        }
    }

    private void addRouteCard(WaveformBackendRegistry.RouteSnapshot route) {
        TextView note = sheet.addNote(
                root,
                formatStatusLine(route),
                route.availability == WaveformBackendRegistry.Availability.FAILED);

        if (route.canRequestPermission) {
            MaterialButton grant = sheet.addAction(root, R.drawable.ic_usb,
                    context.getString(R.string.waveform_haptics_grant_permission));
            grant.setOnClickListener(v -> {
                if (callbacks != null) callbacks.onRequestPermission(route.deviceKey);
            });
            focusables.put("grant:" + route.deviceKey, grant);
        }
        MaterialButton testBtn = null;
        if (route.canTest) {
            testBtn = sheet.addAction(root,
                    route.testing ? R.drawable.ic_stop : R.drawable.ic_play,
                    context.getString(route.testing
                            ? R.string.waveform_haptics_stop_test
                            : R.string.waveform_haptics_test_pulse));
            StreamMenuCatalog.markToggleRow(testBtn, route.testing);
            testBtn.setOnClickListener(v -> {
                if (callbacks != null) callbacks.onToggleTestPulse(route.deviceKey);
            });
            focusables.put("test:" + route.deviceKey, testBtn);
        }
        routeBindings.add(new RouteBinding(
                route.deviceKey, route.canRequestPermission, route.canTest, note, testBtn));
    }

    private String formatStatusLine(WaveformBackendRegistry.RouteSnapshot route) {
        StringBuilder statusLine = new StringBuilder();
        statusLine.append(route.displayName);
        if (route.transportDetail != null && !route.transportDetail.isEmpty()) {
            statusLine.append(" · ").append(route.transportDetail);
        }
        if (route.playerSlot >= 0) {
            statusLine.append(" · ").append(context.getString(
                    R.string.waveform_haptics_player_slot, route.playerSlot + 1));
        }
        statusLine.append(" — ").append(statusLabel(route));
        return statusLine.toString();
    }

    private String statusLabel(WaveformBackendRegistry.RouteSnapshot route) {
        if (route.availability == WaveformBackendRegistry.Availability.READY && route.playbackActive) {
            return context.getString(R.string.waveform_haptics_status_active);
        }
        switch (route.availability) {
            case READY: return context.getString(R.string.waveform_haptics_status_ready);
            case INITIALIZING: return context.getString(R.string.waveform_haptics_status_initializing);
            case NEEDS_PERMISSION: return context.getString(R.string.waveform_haptics_status_permission);
            case NEEDS_ASSOCIATION: return context.getString(R.string.waveform_haptics_status_association);
            case BUSY: return context.getString(R.string.waveform_haptics_status_busy);
            case UNSUPPORTED_PATH: return context.getString(R.string.waveform_haptics_status_unsupported);
            case FAILED:
            default: return context.getString(R.string.waveform_haptics_status_failed);
        }
    }
}
