/**
 * Obsidian Ruby customization dialog for Nightjar Android's Performance HUD:
 * 4 selectable styles (Mini / Standard / Detailed / Classic), 6 per-metric visibility
 * toggles, HDR contrast boost, and custom drag position reset.
 */
package com.limelight.ui;

import android.app.Activity;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import androidx.appcompat.app.AlertDialog;
import androidx.core.view.ViewCompat;

import com.google.android.material.button.MaterialButton;
import com.google.android.material.chip.Chip;
import com.google.android.material.chip.ChipGroup;
import com.google.android.material.materialswitch.MaterialSwitch;
import com.limelight.R;
import com.limelight.binding.video.PerformanceHudConfig;

/** Builds an interactive Performance HUD customization dialog shared by Settings and Control Center. */
public final class PerformanceHudDialog {
    /** Called whenever any HUD customization option changes. */
    public interface Listener {
        void onConfigChanged(PerformanceHudConfig updated);
    }

    private PerformanceHudDialog() {
    }

    public static AlertDialog create(Activity activity, PerformanceHudConfig initial, Listener listener) {
        final PerformanceHudConfig[] state = { initial != null ? initial : PerformanceHudConfig.defaults() };
        float density = activity.getResources().getDisplayMetrics().density;
        int pad = Math.round(20f * density);
        int gap = Math.round(10f * density);
        int touchMin = activity.getResources().getDimensionPixelSize(R.dimen.nj_size_touch_min);
        int rowPadH = Math.round(12f * density);
        float rowRadius = activity.getResources().getDimension(R.dimen.nj_radius_control);

        ScrollView scroll = new ScrollView(activity);
        LinearLayout root = new LinearLayout(activity);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(pad, Math.round(12f * density), pad, Math.round(12f * density));
        scroll.addView(root);

        TextView styleHeading = new TextView(activity);
        styleHeading.setText(R.string.hud_style_heading);
        styleHeading.setTextAppearance(activity, R.style.TextAppearance_Nightjar_Label);
        ViewCompat.setAccessibilityHeading(styleHeading, true);
        root.addView(styleHeading);

        ChipGroup styleGroup = new ChipGroup(activity);
        styleGroup.setSingleSelection(true);
        styleGroup.setSelectionRequired(true);
        styleGroup.setPadding(0, gap / 2, 0, gap);
        PerformanceHudConfig.Style[] styles = PerformanceHudConfig.Style.values();
        int[] styleLabels = {
                R.string.hud_style_mini,
                R.string.hud_style_standard,
                R.string.hud_style_detailed,
                R.string.hud_style_classic
        };
        for (int i = 0; i < styles.length; i++) {
            PerformanceHudConfig.Style style = styles[i];
            Chip chip = new Chip(activity);
            chip.setId(View.generateViewId());
            chip.setText(styleLabels[i]);
            chip.setCheckable(true);
            chip.setEnsureMinTouchTargetSize(true);
            chip.setMinHeight(touchMin);
            chip.setChecked(state[0].style == style);
            chip.setOnClickListener(v -> {
                state[0] = state[0].withStyle(style);
                if (listener != null) listener.onConfigChanged(state[0]);
            });
            styleGroup.addView(chip);
        }
        root.addView(styleGroup);

        TextView metricsHeading = new TextView(activity);
        metricsHeading.setText(R.string.hud_metrics_heading);
        metricsHeading.setTextAppearance(activity, R.style.TextAppearance_Nightjar_Label);
        metricsHeading.setPadding(0, gap / 2, 0, gap / 2);
        ViewCompat.setAccessibilityHeading(metricsHeading, true);
        root.addView(metricsHeading);

        int[] metricFlags = {
                PerformanceHudConfig.METRIC_FPS,
                PerformanceHudConfig.METRIC_DECODE,
                PerformanceHudConfig.METRIC_CAPTURE_LATENCY,
                PerformanceHudConfig.METRIC_BITRATE,
                PerformanceHudConfig.METRIC_RTT_LOSS,
                PerformanceHudConfig.METRIC_HOST_HW
        };
        int[] metricLabels = {
                R.string.hud_metric_fps,
                R.string.hud_metric_decode,
                R.string.hud_metric_capture_latency,
                R.string.hud_metric_bitrate,
                R.string.hud_metric_rtt_loss,
                R.string.hud_metric_host_hw
        };
        MaterialSwitch[] metricSwitches = new MaterialSwitch[metricFlags.length];
        for (int i = 0; i < metricFlags.length; i++) {
            final int flag = metricFlags[i];
            MaterialSwitch toggle = new MaterialSwitch(activity);
            toggle.setText(metricLabels[i]);
            toggle.setChecked(state[0].hasMetric(flag));
            toggle.setMinHeight(touchMin);
            toggle.setMinimumHeight(touchMin);
            toggle.setPaddingRelative(rowPadH, gap / 2, rowPadH, gap / 2);
            toggle.setBackground(new GlassControlDrawable(activity, GlassControlDrawable.Kind.ROW, rowRadius));
            toggle.setOnCheckedChangeListener((buttonView, isChecked) -> {
                state[0] = state[0].withMetric(flag, isChecked);
                // Keep UI synchronized if sanitizeMask re-enabled FPS as last active metric.
                for (int j = 0; j < metricFlags.length; j++) {
                    boolean active = state[0].hasMetric(metricFlags[j]);
                    if (metricSwitches[j] != null && metricSwitches[j].isChecked() != active) {
                        metricSwitches[j].setChecked(active);
                    }
                }
                if (listener != null) listener.onConfigChanged(state[0]);
            });
            metricSwitches[i] = toggle;
            root.addView(toggle);
        }

        MaterialSwitch hdrSwitch = new MaterialSwitch(activity);
        hdrSwitch.setText(R.string.hud_hdr_contrast);
        hdrSwitch.setChecked(state[0].hdrContrast);
        hdrSwitch.setMinHeight(touchMin);
        hdrSwitch.setMinimumHeight(touchMin);
        hdrSwitch.setPaddingRelative(rowPadH, gap / 2, rowPadH, gap / 2);
        hdrSwitch.setBackground(new GlassControlDrawable(activity, GlassControlDrawable.Kind.ROW, rowRadius));
        hdrSwitch.setOnCheckedChangeListener((buttonView, isChecked) -> {
            state[0] = state[0].withHdrContrast(isChecked);
            if (listener != null) listener.onConfigChanged(state[0]);
        });
        LinearLayout.LayoutParams hdrParams = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        hdrParams.topMargin = gap / 2;
        root.addView(hdrSwitch, hdrParams);

        TextView dragHint = new TextView(activity);
        dragHint.setText(R.string.hud_drag_hint);
        dragHint.setTextAppearance(activity, R.style.TextAppearance_Nightjar_Supporting);
        dragHint.setPadding(0, gap / 2, 0, gap);
        root.addView(dragHint);

        MaterialButton resetPosButton = new MaterialButton(activity, null, R.attr.nightjarButtonTonalStyle);
        resetPosButton.setText(R.string.hud_reset_position);
        resetPosButton.setMinHeight(touchMin);
        resetPosButton.setMinimumHeight(touchMin);
        resetPosButton.setEnabled(state[0].customPositionEnabled);
        resetPosButton.setOnClickListener(v -> {
            state[0] = state[0].withoutCustomPosition();
            resetPosButton.setEnabled(false);
            if (listener != null) listener.onConfigChanged(state[0]);
        });
        root.addView(resetPosButton);

        return new NavigationDialogBuilder(activity)
                .setTitle(R.string.hud_customize_title)
                .setView(scroll)
                .setPositiveButton(android.R.string.ok, null)
                .create();
    }
}
