package com.limelight.ui;

import android.app.Activity;
import android.content.Context;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.TextView;

import com.google.android.material.button.MaterialButton;
import com.google.android.material.slider.Slider;
import com.limelight.R;
import com.limelight.binding.audio.AudioHapticsEngine;

/**
 * In-stream Control Center sheet for live Client-Side Audio-to-Haptics controls.
 *
 * <p>Uses a zero-blur {@link ActionSheet} with live on/off toggle, Scene mode selector
 * (Auto-detect / Game / Music), Output target selector (Device motor / Controller / Both),
 * and 5%-stepped Intensity and Noise Gate {@link StepSlider}s for touch and D-pad parity.
 */
public final class AudioHapticsSheet {
    private static final int STEP_PCT = 5;

    /** Callback sink for live Audio-to-Haptics edits. */
    public interface Callbacks {
        void onConfigChanged(AudioHapticsEngine.Config nextConfig);
        void onClosed();
    }

    private final Context context;
    private final ActionSheet sheet;
    private final LinearLayout root;
    private final Callbacks callbacks;

    private AudioHapticsEngine.Config config;
    private String detectedScene;
    private final boolean hasController;

    private MaterialButton enabledToggle;
    private MaterialButton sceneAuto, sceneGame, sceneMusic;
    private TextView detectedNote;
    private MaterialButton targetDevice, targetController, targetBoth;
    private StepSlider intensitySlider;
    private TextView intensityValue;
    private StepSlider noiseGateSlider;
    private TextView noiseGateValue;

    public AudioHapticsSheet(
            Activity activity,
            AudioHapticsEngine.Config initialConfig,
            String detectedScene,
            boolean hasController,
            Callbacks callbacks) {
        this.context = activity;
        this.config = initialConfig != null ? initialConfig : AudioHapticsEngine.Config.disabled();
        this.detectedScene = detectedScene;
        this.hasController = hasController;
        this.callbacks = callbacks;

        // Zero-blur ActionSheet (panel = false) so tuning haptics adds zero GPU cost over the stream.
        this.sheet = new ActionSheet(activity, activity.getString(R.string.stream_audio_haptics_menu));
        this.root = sheet.addGroup();
        this.sheet.setOnClosed(() -> {
            if (callbacks != null) callbacks.onClosed();
        });
        build();
        syncUi();
    }

    public ActionSheet dialog() {
        return sheet;
    }

    public AudioHapticsEngine.Config currentConfig() {
        return config;
    }

    public void updateDetectedScene(String scene) {
        this.detectedScene = scene;
        syncDetectedNote();
    }

    private void build() {
        enabledToggle = sheet.addAction(root, R.drawable.ic_pulse,
                context.getString(R.string.audio_haptics_sheet_toggle));
        sheet.setFirstAction(enabledToggle);
        enabledToggle.setOnClickListener(v -> apply(new AudioHapticsEngine.Config(
                !config.enabled, config.scene, config.target, config.intensityPct, config.noiseGatePct)));

        sheet.addSection(root, R.string.audio_haptics_sheet_scene);
        LinearLayout sceneRow = sheet.addToggleRow(root);
        sceneAuto = addSceneButton(sceneRow, R.string.audio_haptics_scene_auto, AudioHapticsEngine.SCENE_AUTO);
        sceneGame = addSceneButton(sceneRow, R.string.audio_haptics_scene_game, AudioHapticsEngine.SCENE_GAME);
        sceneMusic = addSceneButton(sceneRow, R.string.audio_haptics_scene_music, AudioHapticsEngine.SCENE_MUSIC);
        detectedNote = sheet.addNote(root, "", false);

        sheet.addSection(root, R.string.audio_haptics_sheet_target);
        LinearLayout targetRow = sheet.addToggleRow(root);
        targetDevice = addTargetButton(targetRow, R.string.audio_haptics_target_device, AudioHapticsEngine.TARGET_DEVICE);
        targetController = addTargetButton(targetRow, R.string.audio_haptics_target_controller, AudioHapticsEngine.TARGET_CONTROLLER);
        targetBoth = addTargetButton(targetRow, R.string.audio_haptics_target_both, AudioHapticsEngine.TARGET_BOTH);

        sheet.addSection(root, R.string.audio_haptics_sheet_tuning);
        LinearLayout sliderGroup = new LinearLayout(sheet.getContext());
        sliderGroup.setOrientation(LinearLayout.VERTICAL);
        ActionSheet.styleRowGroup(sliderGroup);
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        int sp = sheet.spacing();
        params.setMargins(sp, sp / 2, sp, sp / 2);
        root.addView(sliderGroup, params);

        // Intensity: 10% .. 200% in 5% steps (38 steps: pos 0 -> 10%, pos 38 -> 200%)
        intensitySlider = new StepSlider(sheet.getContext());
        int intensityMaxPos = (AudioHapticsEngine.MAX_INTENSITY_PCT - AudioHapticsEngine.MIN_INTENSITY_PCT) / STEP_PCT;
        intensitySlider.setMax(intensityMaxPos);
        intensitySlider.setKeyStep(1);
        intensitySlider.showValueAboveOnly();
        intensitySlider.setPositionText(pos -> (AudioHapticsEngine.MIN_INTENSITY_PCT + pos * STEP_PCT) + "%");
        intensityValue = sheet.addSliderRow(sliderGroup,
                context.getString(R.string.audio_haptics_sheet_intensity),
                config.intensityPct + "%", intensitySlider);
        intensitySlider.setOnPositionChangeListener((s, pos) -> {
            int pct = AudioHapticsEngine.MIN_INTENSITY_PCT + pos * STEP_PCT;
            intensityValue.setText(pct + "%");
            apply(new AudioHapticsEngine.Config(
                    config.enabled, config.scene, config.target, pct, config.noiseGatePct));
        });
        intensitySlider.addOnSliderTouchListener(new Slider.OnSliderTouchListener() {
            @Override public void onStartTrackingTouch(Slider s) { }
            @Override public void onStopTrackingTouch(Slider s) {
                int pct = AudioHapticsEngine.MIN_INTENSITY_PCT + intensitySlider.getPosition() * STEP_PCT;
                apply(new AudioHapticsEngine.Config(
                        config.enabled, config.scene, config.target, pct, config.noiseGatePct));
            }
        });

        // Noise gate: 0% .. 100% in 5% steps (20 steps)
        noiseGateSlider = new StepSlider(sheet.getContext());
        int gateMaxPos = AudioHapticsEngine.MAX_NOISE_GATE_PCT / STEP_PCT;
        noiseGateSlider.setMax(gateMaxPos);
        noiseGateSlider.setKeyStep(1);
        noiseGateSlider.showValueAboveOnly();
        noiseGateSlider.setPositionText(pos -> (pos * STEP_PCT) + "%");
        noiseGateValue = sheet.addSliderRow(sliderGroup,
                context.getString(R.string.audio_haptics_sheet_noise_gate),
                config.noiseGatePct + "%", noiseGateSlider);
        noiseGateSlider.setOnPositionChangeListener((s, pos) -> {
            int pct = pos * STEP_PCT;
            noiseGateValue.setText(pct + "%");
            apply(new AudioHapticsEngine.Config(
                    config.enabled, config.scene, config.target, config.intensityPct, pct));
        });
        noiseGateSlider.addOnSliderTouchListener(new Slider.OnSliderTouchListener() {
            @Override public void onStartTrackingTouch(Slider s) { }
            @Override public void onStopTrackingTouch(Slider s) {
                int pct = noiseGateSlider.getPosition() * STEP_PCT;
                apply(new AudioHapticsEngine.Config(
                        config.enabled, config.scene, config.target, config.intensityPct, pct));
            }
        });

        sheet.addNote(root, context.getString(R.string.audio_haptics_sheet_priority_note), false);
    }

    private MaterialButton addSceneButton(LinearLayout row, int labelRes, String sceneValue) {
        MaterialButton btn = sheet.addToggle(row, R.drawable.ic_tune, context.getString(labelRes),
                sceneValue.equals(config.scene));
        btn.setOnClickListener(v -> apply(new AudioHapticsEngine.Config(
                config.enabled, sceneValue, config.target, config.intensityPct, config.noiseGatePct)));
        return btn;
    }

    private MaterialButton addTargetButton(LinearLayout row, int labelRes, String targetValue) {
        int icon = AudioHapticsEngine.TARGET_CONTROLLER.equals(targetValue)
                ? R.drawable.ic_gamepad
                : AudioHapticsEngine.TARGET_BOTH.equals(targetValue)
                        ? R.drawable.ic_pulse
                        : R.drawable.ic_speaker;
        MaterialButton btn = sheet.addToggle(row, icon, context.getString(labelRes),
                targetValue.equals(config.target));
        btn.setOnClickListener(v -> apply(new AudioHapticsEngine.Config(
                config.enabled, config.scene, targetValue, config.intensityPct, config.noiseGatePct)));
        return btn;
    }

    private void apply(AudioHapticsEngine.Config next) {
        if (next.equals(config)) {
            return;
        }
        config = next;
        syncUi();
        if (callbacks != null) {
            callbacks.onConfigChanged(next);
        }
    }

    private void syncUi() {
        StreamMenuCatalog.markToggleRow(enabledToggle, config.enabled);
        boolean active = config.enabled;

        sceneAuto.setChecked(AudioHapticsEngine.SCENE_AUTO.equals(config.scene));
        sceneGame.setChecked(AudioHapticsEngine.SCENE_GAME.equals(config.scene));
        sceneMusic.setChecked(AudioHapticsEngine.SCENE_MUSIC.equals(config.scene));
        sceneAuto.setEnabled(active);
        sceneGame.setEnabled(active);
        sceneMusic.setEnabled(active);

        targetDevice.setChecked(AudioHapticsEngine.TARGET_DEVICE.equals(config.target));
        targetController.setChecked(AudioHapticsEngine.TARGET_CONTROLLER.equals(config.target));
        targetBoth.setChecked(AudioHapticsEngine.TARGET_BOTH.equals(config.target));
        targetDevice.setEnabled(active);
        targetController.setEnabled(active && (hasController || AudioHapticsEngine.TARGET_CONTROLLER.equals(config.target)));
        targetBoth.setEnabled(active);

        int intensityPos = Math.round((config.intensityPct - AudioHapticsEngine.MIN_INTENSITY_PCT) / (float) STEP_PCT);
        if (intensitySlider.getPosition() != intensityPos) {
            intensitySlider.setPosition(intensityPos);
        }
        intensitySlider.setEnabled(active);
        intensityValue.setText(config.intensityPct + "%");

        int gatePos = Math.round(config.noiseGatePct / (float) STEP_PCT);
        if (noiseGateSlider.getPosition() != gatePos) {
            noiseGateSlider.setPosition(gatePos);
        }
        noiseGateSlider.setEnabled(active);
        noiseGateValue.setText(config.noiseGatePct + "%");

        syncDetectedNote();
    }

    private void syncDetectedNote() {
        if (config.enabled && AudioHapticsEngine.SCENE_AUTO.equals(config.scene)) {
            int labelRes = AudioHapticsEngine.SCENE_MUSIC.equals(detectedScene)
                    ? R.string.audio_haptics_scene_music
                    : R.string.audio_haptics_scene_game;
            detectedNote.setText(context.getString(R.string.audio_haptics_sheet_detected, context.getString(labelRes)));
            detectedNote.setVisibility(View.VISIBLE);
        } else {
            detectedNote.setVisibility(View.GONE);
        }
    }
}
