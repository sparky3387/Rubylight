package com.limelight.ui;

import android.app.Activity;
import android.content.Context;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.TextView;

import com.google.android.material.button.MaterialButton;
import com.google.android.material.slider.Slider;
import com.limelight.LimeLog;
import com.limelight.R;
import com.limelight.nativeapi.KnownCapabilities;
import com.limelight.nativeapi.NativePartyAudio;
import com.limelight.nativeapi.NativePartyAudio.DuckingLevel;
import com.limelight.nativeapi.NativePartyAudio.HostOutputMode;
import com.limelight.nativeapi.NativePartyAudio.OwnMix;
import com.limelight.nativeapi.NativePartyAudio.SlotMix;
import com.limelight.nativeapi.NativePartyAudio.State;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;

import org.json.JSONException;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;

/**
 * Couch Party Audio sheet opened from the Control Center Audio module.
 *
 * <p>Uses a standard {@link ActionSheet} with zero backdrop blur so adjusting game/voice balance,
 * ducking, per-guest volume/pan, or owner PC speaker output adds no GPU composition cost during
 * active stream decode/present. All sliders step in 5% increments for D-pad and touch parity, and
 * incoming {@code 0x554C} StateSync updates patch existing views in place whenever the participant
 * slot list is unchanged so TV/gamepad focus never drops.
 */
public final class PartyAudioSheet {
    public static final int STEP_PCT = 5;

    static final String KEY_OWN_GAME_VOLUME = "own_game_volume";
    static final String KEY_OWN_VOICE_VOLUME = "own_voice_volume";
    static final String KEY_DUCK_OFF = "duck_off";
    static final String KEY_DUCK_SUBTLE = "duck_subtle";
    static final String KEY_DUCK_CLEAR = "duck_clear";
    static final String KEY_OWN_MUTE_VOICES = "own_mute_voices";
    static final String KEY_HOST_OUTPUT = "host_output_toggle";

    /** Callback sink wired to {@code 0x554C} control sends (20 Hz coalesced) or Native API fallback. */
    public interface Callbacks {
        void onOwnMixChanged(OwnMix mix, boolean continuous);
        void onSlotChanged(SlotMix slot, boolean continuous);
        void onHostOutputChanged(boolean couchMirror);
        void onClosed();
    }

    private static final class SliderBinding {
        final StepSlider slider;
        final TextView valueView;

        SliderBinding(StepSlider slider, TextView valueView) {
            this.slider = slider;
            this.valueView = valueView;
        }
    }

    private static final class SlotBinding {
        final int slotId;
        final boolean isSelf;
        final LinearLayout infoRow;
        final TextView nameView;
        final TextView statusView;
        final MaterialButton muteButton;
        final SliderBinding volume;
        final SliderBinding pan;

        SlotBinding(int slotId, boolean isSelf, LinearLayout infoRow, TextView nameView,
                    TextView statusView, MaterialButton muteButton,
                    SliderBinding volume, SliderBinding pan) {
            this.slotId = slotId;
            this.isSelf = isSelf;
            this.infoRow = infoRow;
            this.nameView = nameView;
            this.statusView = statusView;
            this.muteButton = muteButton;
            this.volume = volume;
            this.pan = pan;
        }
    }

    private static final class ViewBindings {
        TextView btA2dpNote;
        SliderBinding ownGameVolume;
        SliderBinding ownVoiceVolume;
        MaterialButton duckOff;
        MaterialButton duckSubtle;
        MaterialButton duckClear;
        MaterialButton muteVoices;
        final List<SlotBinding> slots = new ArrayList<>();
        MaterialButton hostOutputToggle;
        TextView hostEndpointNote;
        TextView hostMessageNote;
        TextView errorNote;
        final Map<String, View> focusables = new LinkedHashMap<>();

        boolean matchesSlots(List<SlotMix> nextSlots) {
            if (slots.size() != nextSlots.size()) return false;
            for (int i = 0; i < slots.size(); i++) {
                SlotBinding bound = slots.get(i);
                SlotMix next = nextSlots.get(i);
                if (bound.slotId != next.slotId || bound.isSelf != next.isSelf) {
                    return false;
                }
            }
            return true;
        }
    }

    private final Context context;
    private final ActionSheet sheet;
    private final LinearLayout root;
    private final Callbacks callbacks;
    private State state;
    private final boolean classicBtA2dpGuardActive;
    private String errorMessage;
    private boolean loading = true;
    private int activeDrags;
    private ViewBindings bindings;

    public PartyAudioSheet(Activity activity, Callbacks callbacks, boolean classicBtA2dpGuardActive) {
        this.context = activity;
        this.callbacks = callbacks;
        this.classicBtA2dpGuardActive = classicBtA2dpGuardActive;
        // Plain ActionSheet (panel = false): crisp tinted surface, zero live backdrop blur over stream.
        this.sheet = new ActionSheet(activity, activity.getString(R.string.party_audio_title));
        this.root = sheet.addGroup();
        this.sheet.setOnClosed(() -> {
            if (callbacks != null) callbacks.onClosed();
        });
        rebuild();
    }

    public ActionSheet dialog() {
        return sheet;
    }

    public State currentState() {
        return state;
    }

    public void showState(State nextState) {
        this.state = nextState;
        this.loading = false;
        this.errorMessage = null;
        if (activeDrags == 0) updateUi();
    }

    public void showError(String message) {
        this.loading = false;
        this.errorMessage = message;
        if (activeDrags == 0) updateUi();
    }

    /** Whether {@code host} offers Couch Party Audio via {@link HostCapabilities.Feature#PARTY_AUDIO}. */
    public static boolean hostOffers(ComputerDetails host) {
        if (host == null || host.caps == null) return false;
        if (host.caps.has(HostCapabilities.Feature.PARTY_AUDIO)) return true;
        String known = KnownCapabilities.of(host.uuid);
        if (known == null) return false;
        try {
            return host.caps.withNativeCapabilities(known).has(HostCapabilities.Feature.PARTY_AUDIO);
        } catch (JSONException e) {
            LimeLog.warning("Party Audio: unreadable native capabilities: " + e.getMessage());
            return false;
        }
    }

    /** Whether the caller can edit their own game/voice balance and per-guest mix controls. */
    public static boolean canEditOwnMix(State state) {
        return state != null && state.active;
    }

    /** Whether the PC speaker mirror toggle is interactive (owner + configurable + active session). */
    public static boolean canToggleHostOutput(State state) {
        return state != null && state.active && state.callerIsOwner
                && state.hostOutput != null && state.hostOutput.configurable;
    }

    /** Self slots never expose mute-for-me, voice gain, or stereo pan controls (anti-echo invariant). */
    public static boolean slotControlsVisible(SlotMix slot) {
        return slot != null && !slot.isSelf;
    }

    /** Compact directional pan badge matching desktop Nightjar ({@code L}, {@code C}, {@code R}). */
    public static String panLabel(int pan) {
        int clamped = Math.max(-100, Math.min(100, pan));
        if (clamped == 0) return "C";
        if (clamped < 0) return String.format(Locale.ROOT, "L %d%%", -clamped);
        return String.format(Locale.ROOT, "R %d%%", clamped);
    }

    /** Steps a percentage volume in 5% increments clamped to {@code [0, maxPct]}. */
    public static int stepPercent(int current, int deltaSteps, int maxPct) {
        return Math.max(0, Math.min(maxPct, current + deltaSteps * STEP_PCT));
    }

    /** Steps stereo pan in 5% increments clamped to {@code [-100, 100]}. */
    public static int stepPan(int current, int deltaSteps) {
        return Math.max(-100, Math.min(100, current + deltaSteps * STEP_PCT));
    }

    static String slotMuteKey(int slotId) { return "slot_mute_" + slotId; }
    static String slotVolumeKey(int slotId) { return "slot_vol_" + slotId; }
    static String slotPanKey(int slotId) { return "slot_pan_" + slotId; }

    /** Test hook: returns the focusable control view registered under {@code key}, or null. */
    View controlByKey(String key) {
        return bindings == null ? null : bindings.focusables.get(key);
    }

    /** Test hook: returns the status badge view for {@code slotId}, or null. */
    TextView slotStatusView(int slotId) {
        if (bindings == null) return null;
        for (SlotBinding sb : bindings.slots) {
            if (sb.slotId == slotId) return sb.statusView;
        }
        return null;
    }

    private void updateUi() {
        if (state != null && bindings != null && bindings.matchesSlots(state.slots)) {
            updateInPlace();
        } else {
            rebuild();
        }
    }

    private String findFocusedKey() {
        if (bindings == null) return null;
        View focused = root.findFocus();
        if (focused == null) focused = sheet.getCurrentFocus();
        if (focused == null) return null;
        for (Map.Entry<String, View> entry : bindings.focusables.entrySet()) {
            if (entry.getValue() == focused) return entry.getKey();
        }
        return null;
    }

    private void restoreFocus(String focusKey) {
        if (focusKey == null || bindings == null) return;
        View target = bindings.focusables.get(focusKey);
        if (target != null && target.isFocusable() && target.isEnabled()) {
            target.requestFocus();
            return;
        }
        for (View fallback : bindings.focusables.values()) {
            if (fallback.isFocusable() && fallback.isEnabled()) {
                fallback.requestFocus();
                return;
            }
        }
    }

    private void rebuild() {
        String focusedKey = findFocusedKey();
        boolean hadNoControls = bindings == null;
        root.removeAllViews();
        bindings = null;
        sheet.setFirstAction(null);

        if (state == null) {
            if (classicBtA2dpGuardActive) {
                sheet.addNote(root, context.getString(R.string.party_audio_bt_a2dp_notice), false);
            }
            if (errorMessage != null && !errorMessage.isEmpty()) {
                sheet.addNote(root, errorMessage, true);
            } else {
                sheet.addNote(root, context.getString(loading
                        ? R.string.party_audio_loading : R.string.party_audio_waiting), false);
            }
            return;
        }

        ViewBindings next = new ViewBindings();
        next.btA2dpNote = sheet.addNote(root, context.getString(R.string.party_audio_bt_a2dp_notice), false);
        next.btA2dpNote.setVisibility(classicBtA2dpGuardActive ? View.VISIBLE : View.GONE);

        boolean ownEditable = canEditOwnMix(state);
        buildOwnMixSection(next, ownEditable);
        if (!state.slots.isEmpty()) {
            buildParticipantsSection(next, ownEditable);
        }
        buildHostOutputSection(next);

        next.errorNote = sheet.addNote(root, "", true);
        bindings = next;
        updateInPlace();
        View firstControl = null;
        for (View candidate : next.focusables.values()) {
            if (candidate != null && candidate.isFocusable() && candidate.isEnabled()) {
                firstControl = candidate;
                break;
            }
        }
        sheet.setFirstAction(firstControl);
        if (focusedKey != null) {
            restoreFocus(focusedKey);
        } else if (hadNoControls && firstControl != null && sheet.isShowing() && !root.isInTouchMode()) {
            firstControl.requestFocus();
        }
    }

    private void updateInPlace() {
        if (state == null || bindings == null) return;
        bindings.btA2dpNote.setVisibility(classicBtA2dpGuardActive ? View.VISIBLE : View.GONE);

        boolean ownEditable = canEditOwnMix(state);
        OwnMix mix = state.ownMix;
        updatePercentSlider(bindings.ownGameVolume, mix.gameVolumePct, 100, ownEditable);
        updatePercentSlider(bindings.ownVoiceVolume, mix.voiceVolumePct, 200, ownEditable);
        bindings.duckOff.setChecked(mix.ducking == DuckingLevel.OFF);
        bindings.duckOff.setEnabled(ownEditable);
        bindings.duckSubtle.setChecked(mix.ducking == DuckingLevel.SUBTLE);
        bindings.duckSubtle.setEnabled(ownEditable);
        bindings.duckClear.setChecked(mix.ducking == DuckingLevel.CLEAR);
        bindings.duckClear.setEnabled(ownEditable);
        bindings.muteVoices.setIconResource(mix.muted ? R.drawable.ic_mic_off : R.drawable.ic_speaker);
        StreamMenuCatalog.markToggleRow(bindings.muteVoices, mix.muted);
        bindings.muteVoices.setEnabled(ownEditable);

        for (int i = 0; i < bindings.slots.size() && i < state.slots.size(); i++) {
            SlotBinding sb = bindings.slots.get(i);
            SlotMix slot = state.slots.get(i);
            String title = formatSlotTitle(slot);
            String status = formatSlotStatus(slot);
            sb.nameView.setText(title);
            sb.statusView.setText(status);
            sb.infoRow.setContentDescription(title + ": " + status);
            if (!sb.isSelf) {
                sb.muteButton.setIconResource(slot.mutedForMe ? R.drawable.ic_mic_off : R.drawable.ic_mic);
                StreamMenuCatalog.markToggleRow(sb.muteButton, slot.mutedForMe);
                sb.muteButton.setEnabled(ownEditable);
                boolean sliderEnabled = ownEditable && !slot.mutedForMe;
                updatePercentSlider(sb.volume, slot.volumePct, 200, sliderEnabled);
                updatePanSlider(sb.pan, slot.pan, sliderEnabled);
            }
        }

        boolean mirror = state.hostOutput != null && state.hostOutput.mode == HostOutputMode.COUCH_MIRROR;
        boolean hostEditable = canToggleHostOutput(state);
        StreamMenuCatalog.markToggleRow(bindings.hostOutputToggle, mirror);
        bindings.hostOutputToggle.setEnabled(hostEditable);
        if (state.hostOutput != null && state.hostOutput.endpointName != null && hostEditable) {
            bindings.hostEndpointNote.setText(state.hostOutput.endpointName);
            bindings.hostEndpointNote.setVisibility(View.VISIBLE);
        } else {
            bindings.hostEndpointNote.setVisibility(View.GONE);
        }
        String hostNote = formatHostOutputNote(hostEditable);
        if (hostNote != null && !hostNote.isEmpty()) {
            bindings.hostMessageNote.setText(hostNote);
            bindings.hostMessageNote.setVisibility(View.VISIBLE);
        } else {
            bindings.hostMessageNote.setVisibility(View.GONE);
        }

        if (errorMessage != null && !errorMessage.isEmpty()) {
            bindings.errorNote.setText(errorMessage);
            bindings.errorNote.setVisibility(View.VISIBLE);
        } else {
            bindings.errorNote.setVisibility(View.GONE);
        }
    }

    private String formatSlotTitle(SlotMix slot) {
        StringBuilder title = new StringBuilder(slot.deviceName);
        if (slot.isOwner) title.append(" · ").append(context.getString(R.string.party_audio_badge_host));
        if (slot.isSelf) title.append(" · ").append(context.getString(R.string.party_audio_badge_you));
        return title.toString();
    }

    private String formatSlotStatus(SlotMix slot) {
        return slot.speaking
                ? context.getString(R.string.party_audio_speaking)
                : !slot.micActive ? context.getString(R.string.party_audio_no_mic) : "";
    }

    private String formatHostOutputNote(boolean editable) {
        if (state.hostOutput != null && state.hostOutput.message != null && !state.hostOutput.message.isEmpty()) {
            return state.hostOutput.message;
        }
        if (!state.callerIsOwner) {
            return context.getString(R.string.party_audio_owner_only_note);
        }
        if (!editable) {
            return context.getString(R.string.party_audio_pc_speakers_unavailable);
        }
        return null;
    }

    private LinearLayout addRowGroupInRoot() {
        LinearLayout group = new LinearLayout(sheet.getContext());
        group.setOrientation(LinearLayout.VERTICAL);
        ActionSheet.styleRowGroup(group);
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        int sp = sheet.spacing();
        params.setMargins(sp, sp / 2, sp, sp / 2);
        root.addView(group, params);
        return group;
    }

    private void buildOwnMixSection(ViewBindings target, boolean editable) {
        OwnMix mix = state.ownMix;
        LinearLayout group = addRowGroupInRoot();
        target.ownGameVolume = addPercentSlider(group, context.getString(R.string.party_audio_game_volume),
                mix.gameVolumePct, 100, editable, (pct, continuous) -> {
                    OwnMix next = new OwnMix(pct, state.ownMix.voiceVolumePct, state.ownMix.ducking, state.ownMix.muted);
                    state = state.withOwnMix(next);
                    if (callbacks != null) callbacks.onOwnMixChanged(next, continuous);
                });
        target.focusables.put(KEY_OWN_GAME_VOLUME, target.ownGameVolume.slider);

        target.ownVoiceVolume = addPercentSlider(group, context.getString(R.string.party_audio_voice_volume),
                mix.voiceVolumePct, 200, editable, (pct, continuous) -> {
                    OwnMix next = new OwnMix(state.ownMix.gameVolumePct, pct, state.ownMix.ducking, state.ownMix.muted);
                    state = state.withOwnMix(next);
                    if (callbacks != null) callbacks.onOwnMixChanged(next, continuous);
                });
        target.focusables.put(KEY_OWN_VOICE_VOLUME, target.ownVoiceVolume.slider);

        sheet.addSection(root, R.string.party_audio_ducking);
        LinearLayout duckRow = sheet.addToggleRow(root);
        target.duckOff = addDuckingChoice(duckRow, R.string.party_audio_ducking_off, DuckingLevel.OFF, mix.ducking, editable);
        target.duckSubtle = addDuckingChoice(duckRow, R.string.party_audio_ducking_subtle, DuckingLevel.SUBTLE, mix.ducking, editable);
        target.duckClear = addDuckingChoice(duckRow, R.string.party_audio_ducking_clear, DuckingLevel.CLEAR, mix.ducking, editable);
        target.focusables.put(KEY_DUCK_OFF, target.duckOff);
        target.focusables.put(KEY_DUCK_SUBTLE, target.duckSubtle);
        target.focusables.put(KEY_DUCK_CLEAR, target.duckClear);

        MaterialButton muteVoices = sheet.addAction(root,
                mix.muted ? R.drawable.ic_mic_off : R.drawable.ic_speaker,
                context.getString(R.string.party_audio_mute_voices));
        StreamMenuCatalog.markToggleRow(muteVoices, mix.muted);
        muteVoices.setEnabled(editable);
        muteVoices.setOnClickListener(v -> {
            OwnMix next = new OwnMix(state.ownMix.gameVolumePct, state.ownMix.voiceVolumePct,
                    state.ownMix.ducking, !state.ownMix.muted);
            state = state.withOwnMix(next);
            if (callbacks != null) callbacks.onOwnMixChanged(next, false);
            updateUi();
        });
        target.muteVoices = muteVoices;
        target.focusables.put(KEY_OWN_MUTE_VOICES, muteVoices);
    }

    private MaterialButton addDuckingChoice(LinearLayout row, int labelRes, DuckingLevel level,
                                            DuckingLevel current, boolean editable) {
        MaterialButton btn = sheet.addToggle(row, R.drawable.ic_tune, context.getString(labelRes), current == level);
        btn.setEnabled(editable);
        btn.setOnClickListener(v -> {
            if (state.ownMix.ducking == level) {
                btn.setChecked(true);
                return;
            }
            OwnMix next = new OwnMix(state.ownMix.gameVolumePct, state.ownMix.voiceVolumePct,
                    level, state.ownMix.muted);
            state = state.withOwnMix(next);
            if (callbacks != null) callbacks.onOwnMixChanged(next, false);
            updateUi();
        });
        return btn;
    }

    private void buildParticipantsSection(ViewBindings target, boolean editable) {
        sheet.addSection(root, R.string.party_audio_participants);
        for (SlotMix slot : state.slots) {
            final int slotId = slot.slotId;
            LinearLayout infoRow = sheet.addInfoRow(root, formatSlotTitle(slot), formatSlotStatus(slot));
            TextView nameView = (TextView) infoRow.getChildAt(0);
            TextView statusView = (TextView) infoRow.getChildAt(1);
            if (!slotControlsVisible(slot)) {
                target.slots.add(new SlotBinding(slotId, true, infoRow, nameView, statusView, null, null, null));
                continue;
            }

            MaterialButton muteSlot = sheet.addAction(root,
                    slot.mutedForMe ? R.drawable.ic_mic_off : R.drawable.ic_mic,
                    context.getString(R.string.party_audio_mute_for_me));
            StreamMenuCatalog.markToggleRow(muteSlot, slot.mutedForMe);
            muteSlot.setEnabled(editable);
            muteSlot.setOnClickListener(v -> {
                SlotMix current = findSlot(slotId, null);
                if (current == null) return;
                SlotMix next = current.withOverrides(!current.mutedForMe, current.volumePct, current.pan);
                state = state.withSlot(next);
                if (callbacks != null) callbacks.onSlotChanged(next, false);
                updateUi();
            });
            target.focusables.put(slotMuteKey(slotId), muteSlot);

            LinearLayout slotGroup = addRowGroupInRoot();
            boolean sliderEnabled = editable && !slot.mutedForMe;
            SliderBinding volBinding = addPercentSlider(slotGroup, context.getString(R.string.party_audio_voice_volume),
                    slot.volumePct, 200, sliderEnabled, (pct, continuous) -> {
                        SlotMix current = findSlot(slotId, null);
                        if (current == null) return;
                        SlotMix next = current.withOverrides(current.mutedForMe, pct, current.pan);
                        state = state.withSlot(next);
                        if (callbacks != null) callbacks.onSlotChanged(next, continuous);
                    });
            target.focusables.put(slotVolumeKey(slotId), volBinding.slider);

            SliderBinding panBinding = addPanSlider(slotGroup, context.getString(R.string.party_audio_stereo_pan),
                    slot.pan, sliderEnabled, (pan, continuous) -> {
                        SlotMix current = findSlot(slotId, null);
                        if (current == null) return;
                        SlotMix next = current.withOverrides(current.mutedForMe, current.volumePct, pan);
                        state = state.withSlot(next);
                        if (callbacks != null) callbacks.onSlotChanged(next, continuous);
                    });
            target.focusables.put(slotPanKey(slotId), panBinding.slider);

            target.slots.add(new SlotBinding(slotId, false, infoRow, nameView, statusView,
                    muteSlot, volBinding, panBinding));
        }
    }

    private void buildHostOutputSection(ViewBindings target) {
        sheet.addSection(root, R.string.party_audio_pc_speakers);
        boolean mirror = state.hostOutput != null && state.hostOutput.mode == HostOutputMode.COUCH_MIRROR;
        boolean editable = canToggleHostOutput(state);
        MaterialButton toggle = sheet.addAction(root, R.drawable.ic_speaker,
                context.getString(R.string.party_audio_play_pc_speakers));
        StreamMenuCatalog.markToggleRow(toggle, mirror);
        toggle.setEnabled(editable);
        toggle.setOnClickListener(v -> {
            if (state == null || state.hostOutput == null) return;
            boolean nextMirror = state.hostOutput.mode != HostOutputMode.COUCH_MIRROR;
            state = state.withHostOutputMode(nextMirror ? HostOutputMode.COUCH_MIRROR : HostOutputMode.REMOTE_ONLY);
            if (callbacks != null) callbacks.onHostOutputChanged(nextMirror);
            updateUi();
        });
        target.hostOutputToggle = toggle;
        target.focusables.put(KEY_HOST_OUTPUT, toggle);
        target.hostEndpointNote = sheet.addNote(root, "", false);
        target.hostMessageNote = sheet.addNote(root, "", false);
    }

    private SlotMix findSlot(int slotId, SlotMix fallback) {
        if (state != null) {
            for (SlotMix s : state.slots) {
                if (s.slotId == slotId) return s;
            }
        }
        return fallback;
    }

    private interface ValueSink {
        void accept(int value, boolean continuous);
    }

    private SliderBinding addPercentSlider(LinearLayout group, String label, int initialPct, int maxPct,
                                           boolean enabled, ValueSink sink) {
        StepSlider slider = new StepSlider(sheet.getContext());
        int steps = maxPct / STEP_PCT;
        slider.setMax(steps);
        slider.setKeyStep(1);
        slider.setPosition(Math.max(0, Math.min(steps, Math.round(initialPct / (float) STEP_PCT))));
        slider.showValueAboveOnly();
        slider.setEnabled(enabled);
        slider.setPositionText(pos -> (pos * STEP_PCT) + "%");
        TextView valueView = sheet.addSliderRow(group, label, initialPct + "%", slider);
        slider.setOnPositionChangeListener((s, pos) -> {
            int pct = pos * STEP_PCT;
            valueView.setText(pct + "%");
            sink.accept(pct, s.isTouching());
        });
        slider.addOnSliderTouchListener(new Slider.OnSliderTouchListener() {
            @Override public void onStartTrackingTouch(Slider s) { activeDrags++; }
            @Override public void onStopTrackingTouch(Slider s) {
                activeDrags = Math.max(0, activeDrags - 1);
                sink.accept(slider.getPosition() * STEP_PCT, false);
                if (activeDrags == 0) updateUi();
            }
        });
        return new SliderBinding(slider, valueView);
    }

    private SliderBinding addPanSlider(LinearLayout group, String label, int initialPan, boolean enabled,
                                       ValueSink sink) {
        StepSlider slider = new StepSlider(sheet.getContext());
        int steps = 200 / STEP_PCT; // 40 steps: 0 -> -100%, 20 -> 0% (C), 40 -> +100%
        slider.setMax(steps);
        slider.setKeyStep(1);
        slider.setPosition(Math.max(0, Math.min(steps, Math.round((initialPan + 100) / (float) STEP_PCT))));
        slider.showValueAboveOnly();
        slider.setEnabled(enabled);
        slider.setPositionText(pos -> panLabel(pos * STEP_PCT - 100));
        TextView valueView = sheet.addSliderRow(group, label, panLabel(initialPan), slider);
        slider.setOnPositionChangeListener((s, pos) -> {
            int pan = pos * STEP_PCT - 100;
            valueView.setText(panLabel(pan));
            sink.accept(pan, s.isTouching());
        });
        slider.addOnSliderTouchListener(new Slider.OnSliderTouchListener() {
            @Override public void onStartTrackingTouch(Slider s) { activeDrags++; }
            @Override public void onStopTrackingTouch(Slider s) {
                activeDrags = Math.max(0, activeDrags - 1);
                sink.accept(slider.getPosition() * STEP_PCT - 100, false);
                if (activeDrags == 0) updateUi();
            }
        });
        return new SliderBinding(slider, valueView);
    }

    private static void updatePercentSlider(SliderBinding binding, int pct, int maxPct, boolean enabled) {
        binding.slider.setEnabled(enabled);
        if (binding.slider.isTouching()) return;
        int steps = maxPct / STEP_PCT;
        int pos = Math.max(0, Math.min(steps, Math.round(pct / (float) STEP_PCT)));
        if (binding.slider.getPosition() != pos) {
            binding.slider.setPosition(pos);
        }
        binding.valueView.setText(pct + "%");
    }

    private static void updatePanSlider(SliderBinding binding, int pan, boolean enabled) {
        binding.slider.setEnabled(enabled);
        if (binding.slider.isTouching()) return;
        int steps = 200 / STEP_PCT;
        int pos = Math.max(0, Math.min(steps, Math.round((pan + 100) / (float) STEP_PCT)));
        if (binding.slider.getPosition() != pos) {
            binding.slider.setPosition(pos);
        }
        binding.valueView.setText(panLabel(pan));
    }
}
