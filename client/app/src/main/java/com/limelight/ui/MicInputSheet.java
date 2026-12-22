package com.limelight.ui;

import android.app.Activity;
import android.content.Context;
import android.view.View;
import android.widget.LinearLayout;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;
import com.limelight.binding.audio.MicRoute;

import java.util.LinkedHashMap;
import java.util.Map;

/**
 * In-stream Control Center sheet allowing mid-stream switching of the active Android microphone
 * input device (Automatic / Built-in / Wired headset / USB mic / Bluetooth headset) and explicit
 * opt-in for classic Bluetooth HFP/SCO microphone capture with a clear A2DP stereo trade-off note.
 */
public final class MicInputSheet {
    /** Callback sink when the user picks a microphone input mode or toggles Bluetooth capture. */
    public interface Callbacks {
        void onSelectionChanged(MicRoute.InputMode mode, boolean allowBluetoothMic);
        void onClosed();
    }

    private final Context context;
    private final ActionSheet sheet;
    private final LinearLayout root;
    private final MicRoute route;
    private final Callbacks callbacks;

    private static final String KEY_BT_OPT_IN = "bt_opt_in";

    private MicRoute.InputMode selectedMode;
    private boolean allowBluetoothMic;
    private final Map<String, View> focusables = new LinkedHashMap<>();

    public MicInputSheet(
            Activity activity,
            MicRoute route,
            Callbacks callbacks) {
        this.context = activity;
        this.route = route != null ? route : new MicRoute(activity);
        this.selectedMode = this.route.getInputMode();
        this.allowBluetoothMic = this.route.isAllowBluetoothMic();
        this.callbacks = callbacks;

        this.sheet = new ActionSheet(activity, activity.getString(R.string.stream_mic_input_menu));
        this.root = sheet.addGroup();
        this.sheet.setOnClosed(() -> {
            if (callbacks != null) callbacks.onClosed();
        });
        rebuild();
    }

    public ActionSheet dialog() {
        return sheet;
    }

    public MicRoute.InputMode currentMode() {
        return selectedMode;
    }

    public boolean isBluetoothAllowed() {
        return allowBluetoothMic;
    }

    private String focusedKey() {
        View current = root.findFocus();
        if (current == null) return null;
        for (Map.Entry<String, View> entry : focusables.entrySet()) {
            if (entry.getValue() == current) return entry.getKey();
        }
        return null;
    }

    private void rebuild() {
        String restoreKey = focusedKey();
        root.removeAllViews();
        focusables.clear();
        route.setSelection(selectedMode, allowBluetoothMic);
        MicRoute.Resolution resolution = route.resolveCurrentInput();

        String activeLabel = describeResolution(resolution);
        sheet.addNote(root, context.getString(R.string.mic_input_sheet_active, activeLabel), false);

        if (resolution.bluetoothBlockedByPolicy) {
            sheet.addNote(root, context.getString(R.string.mic_input_sheet_bt_blocked), true);
        } else if (resolution.needsBluetoothSco) {
            sheet.addNote(root, context.getString(R.string.mic_input_sheet_bt_sco_active), true);
        } else if (resolution.a2dpGuardActive) {
            sheet.addNote(root, context.getString(R.string.mic_input_sheet_a2dp_protected), false);
        }

        MaterialButton first = addModeRow(MicRoute.InputMode.AUTO, R.string.mic_input_auto, R.drawable.ic_mic);
        addModeRow(MicRoute.InputMode.BUILTIN, R.string.mic_input_builtin, R.drawable.ic_mic);
        addModeRow(MicRoute.InputMode.WIRED, R.string.mic_input_wired, R.drawable.ic_headphones);
        addModeRow(MicRoute.InputMode.USB, R.string.mic_input_usb, R.drawable.ic_usb);
        addModeRow(MicRoute.InputMode.BLUETOOTH, R.string.mic_input_bluetooth, R.drawable.ic_headphones);

        MaterialButton btOptIn = sheet.addAction(root, R.drawable.ic_headphones,
                context.getString(R.string.title_checkbox_mic_allow_bluetooth));
        StreamMenuCatalog.markToggleRow(btOptIn, allowBluetoothMic);
        btOptIn.setOnClickListener(v -> apply(selectedMode, !allowBluetoothMic));
        focusables.put(KEY_BT_OPT_IN, btOptIn);
        sheet.addNote(root, context.getString(R.string.mic_input_sheet_bt_tradeoff), false);

        sheet.setFirstAction(first);
        if (restoreKey != null) {
            View target = focusables.get(restoreKey);
            if (target != null) target.requestFocus();
        }
    }

    private MaterialButton addModeRow(MicRoute.InputMode mode, int labelRes, int iconRes) {
        String label = context.getString(labelRes);
        if (mode != MicRoute.InputMode.AUTO) {
            String deviceName = route.connectedDeviceNameFor(mode);
            if (deviceName != null && !deviceName.isEmpty()) {
                label = label + " (" + deviceName + ")";
            } else if (!route.hasConnectedDeviceFor(mode)) {
                label = label + " — " + context.getString(R.string.mic_input_sheet_not_connected);
            }
        }
        MaterialButton row = sheet.addAction(root, iconRes, label);
        StreamMenuCatalog.markToggleRow(row, selectedMode == mode);
        row.setOnClickListener(v -> apply(mode, allowBluetoothMic));
        focusables.put("mode:" + mode.name(), row);
        return row;
    }

    private void apply(MicRoute.InputMode nextMode, boolean nextAllowBt) {
        selectedMode = nextMode;
        allowBluetoothMic = nextAllowBt;
        route.setSelection(selectedMode, allowBluetoothMic);
        if (callbacks != null) {
            callbacks.onSelectionChanged(selectedMode, allowBluetoothMic);
        }
        rebuild();
    }

    private String describeResolution(MicRoute.Resolution res) {
        String categoryLabel = labelForMode(res.resolvedCategory);
        if (!res.productName.isEmpty()) {
            return categoryLabel + " (" + res.productName + ")";
        }
        return categoryLabel;
    }

    private String labelForMode(MicRoute.InputMode mode) {
        switch (mode) {
            case BUILTIN: return context.getString(R.string.mic_input_builtin);
            case WIRED: return context.getString(R.string.mic_input_wired);
            case USB: return context.getString(R.string.mic_input_usb);
            case BLUETOOTH: return context.getString(R.string.mic_input_bluetooth);
            case AUTO:
            default: return context.getString(R.string.mic_input_auto);
        }
    }
}
