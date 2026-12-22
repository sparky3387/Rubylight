/**
 * One module's page of the Control Center for {@link StreamMenu}: the cards nightjar-policy's {@code control_center::dock}
 * gives the module, a switch among its rows as one more card, the
 * bitrate as a wide card with its track inside, the rows that say something about the stream with their value, then the
 * rows that lead one level down. Quick starts with what the stream had to say when it started, Picture ends with the
 * video encoder's load while the PC reports it, and Clips with Instant Replay's state.
 */
package com.limelight.ui;

import android.app.Activity;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.TextView;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;
import com.limelight.binding.input.KeyboardShortcuts;
import com.limelight.ui.StreamMenu.Entry;
import com.limelight.ui.StreamMenu.Item;
import com.limelight.ui.StreamMenu.Options;
import com.limelight.ui.StreamMenu.Section;

import java.util.ArrayList;
import java.util.EnumMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;

final class StreamMenuModulePage {
    /** What a page needs of the menu it is part of. */
    interface Host {
        /** A card or row was chosen. */
        void choose(Entry entry);

        /** A card or row now stands for {@code entry}. */
        void put(Entry entry, MaterialButton view);

        /** A saved shortcut's card was chosen. */
        void send(KeyboardShortcuts.Shortcut shortcut);

        /** Add was chosen. */
        void addShortcut();
    }

    private final Activity activity;
    // The Control Center's own context, night whatever the app's theme is: its cards are made in it.
    private final android.content.Context context;
    private final ControlCenterPage view;
    private final Host host;
    private final Map<Item, CharSequence> names = new EnumMap<>(Item.class);
    private final Map<String, View> cellsById = new java.util.HashMap<>();
    private TileGrid grid;
    // What each of the model's cards became: a card or a status row. Hotkeys go by the model's order.
    private View[] cells = new View[0];
    private StepSlider bitrateSlider, volumeSlider;
    private TextView bitrateShown, volumeShown, audioNote, launchNotice, encoderLoad, dvrSaveNote, dvrRecordNote;
    private MaterialButton hostUpdateBanner;
    private String hostUpdateShown;
    private MenuRow bitrateRow, monitorSwitchRow;
    private TileGrid.Tile streamMuteCard, privacyCurtainCard;
    // What Quick shows of Instant Replay's state; null on another page.
    private String dvrShown;
    // Whether the Controls & PC tab rendered the quick touch-preset switcher row (#302).
    private boolean padPresetRowShown;
    private String padPresetNameShown;
    private boolean streamVolumeShown, streamMuteShown, privacyCurtainShown, monitorSwitchShown, screenshotShown;

    StreamMenuModulePage(Activity activity, android.content.Context context, ControlCenterPage view, Host host) {
        this.activity = activity;
        this.context = context;
        this.view = view;
        this.host = host;
    }

    void clear() {
        names.clear();
        cellsById.clear();
        grid = null;
        cells = new View[0];
        bitrateSlider = volumeSlider = null;
        bitrateShown = volumeShown = audioNote = launchNotice = encoderLoad = dvrSaveNote = dvrRecordNote = null;
        hostUpdateBanner = null;
        hostUpdateShown = null;
        bitrateRow = monitorSwitchRow = null;
        streamMuteCard = privacyCurtainCard = null;
        dvrShown = null;
        padPresetRowShown = false;
        padPresetNameShown = null;
        streamVolumeShown = streamMuteShown = privacyCurtainShown = monitorSwitchShown = screenshotShown = false;
    }

    TileGrid grid() {
        return grid;
    }

    /** The view of the model's card at this index on the page, or null for one this client has nothing for. */
    View cell(int index) {
        return index >= 0 && index < cells.length ? cells[index] : null;
    }

    /** The view of a card/row by model tile id on the rendered tab page, or null if absent. */
    View cellById(String id) {
        return cellsById.get(id);
    }

    StepSlider bitrateSlider() {
        return bitrateSlider;
    }

    StepSlider volumeSlider() {
        return volumeSlider;
    }

    TextView audioNote() {
        return audioNote;
    }

    /** The line with what the stream said when it started, on Quick; null without one. */
    TextView launchNotice() {
        return launchNotice;
    }

    /** The line with the video encoder's load, on Picture; null while the PC reports none. */
    TextView encoderLoad() {
        return encoderLoad;
    }

    /** Whether the page showing now has the lines this stream calls for: a refresh rebuilds it when it has not. */
    boolean notesMatch(String tab, Options o) {
        boolean quick = ControlCenterModel.QUICK.equals(tab);
        boolean audio = quick && o.role == com.limelight.nvstream.http.NvApp.Role.STREAM && o.hostAudioUnread;
        boolean notice = quick && o.launchNotice != null && !o.launchNotice.isEmpty();
        boolean encoder = ControlCenterModel.PICTURE.equals(tab) && o.encoderLoad != null;
        String dvr = quick && o.dvr != null ? o.dvr.structureKey() : null;
        String update = quick && o.hostUpdateVersion != null && !o.hostUpdateVersion.isEmpty() ? o.hostUpdateVersion : null;
        boolean padPreset = (ControlCenterModel.CONTROLS_PC.equals(tab) || ControlCenterModel.CONTROLLER.equals(tab))
                && o.padPresetSwitch != null;
        String padPresetName = padPreset ? o.activePadPresetName : null;
        boolean volume = ControlCenterModel.AUDIO.equals(tab) && o.streamVolumeChange != null;
        boolean mute = ControlCenterModel.AUDIO.equals(tab) && o.streamMuteAvailable;
        boolean curtain = ControlCenterModel.CONTROLS_PC.equals(tab) && o.privacyCurtainOffered;
        boolean monitorSwitch = ControlCenterModel.PICTURE.equals(tab)
                && o.monitorDisplays != null && o.monitorDisplays.canSwitch();
        boolean screenshot = quick && o.screenshotAvailable;
        return audio == (audioNote != null) && notice == (launchNotice != null) && encoder == (encoderLoad != null)
                && java.util.Objects.equals(dvr, dvrShown)
                && java.util.Objects.equals(update, hostUpdateShown)
                && padPreset == padPresetRowShown
                && java.util.Objects.equals(padPresetName, padPresetNameShown)
                && volume == streamVolumeShown
                && mute == streamMuteShown
                && curtain == privacyCurtainShown
                && monitorSwitch == monitorSwitchShown
                && screenshot == screenshotShown;
    }

    /**
     * Whether anything of {@code page} can be shown: a tab whose cards this client has nothing for stays off the bar,
     * Quick too unless the stream has something to say or live bitrate control there.
     */
    static boolean shows(ControlCenterModel.Page page, List<Entry> offered, Options o) {
        if (ControlCenterModel.QUICK.equals(page.module) && ((o.launchNotice != null && !o.launchNotice.isEmpty())
                || (o.hostUpdateVersion != null && !o.hostUpdateVersion.isEmpty())
                || (o.role == com.limelight.nvstream.http.NvApp.Role.STREAM && o.hostAudioUnread)
                || o.screenshotAvailable)) return true;
        if (ControlCenterModel.AUDIO.equals(page.module) && (o.streamVolumeChange != null || o.streamMuteAvailable)) {
            return true;
        }
        if (ControlCenterModel.PICTURE.equals(page.module)
                && o.monitorDisplays != null && o.monitorDisplays.canSwitch()) {
            return true;
        }
        if (ControlCenterModel.CONTROLS_PC.equals(page.module) && o.privacyCurtainOffered) {
            return true;
        }
        for (StreamMenuModel.Cell card : page.cards) {
            if (card.kind != StreamMenuModel.Cell.Kind.TILE || StreamMenuCatalog.find(offered, card.id) != null) return true;
        }
        for (String id : page.rows) if (StreamMenuCatalog.find(offered, id) != null) return true;
        return false;
    }

    private String name(Entry entry, Map<String, String> labels) {
        String id = StreamMenuCatalog.id(entry.item);
        // A card says it in the short words both apps share; an item the model names no tile for keeps this client's.
        return labels.containsKey(id) ? StreamMenuCatalog.label(activity, labels, id) : activity.getString(entry.label);
    }

    void render(ControlCenterModel.Page page, Options o, List<Entry> offered, Map<String, String> labels,
                List<KeyboardShortcuts.Shortcut> saved, boolean capsShown) {
        boolean quick = ControlCenterModel.QUICK.equals(page.module);
        if (quick && o.launchNotice != null && !o.launchNotice.isEmpty()) {
            launchNotice = view.addNotice(R.drawable.ic_info, o.launchNotice);
        }
        if (quick && o.role == com.limelight.nvstream.http.NvApp.Role.STREAM && o.hostAudioUnread) {
            audioNote = view.addNote(view.addGroup(), activity.getString(R.string.stream_audio_unread), false);
        }
        grid = view.addCardGrid();
        cells = new View[page.cards.size()];
        List<StreamMenuModel.Cell> status = new ArrayList<>();
        for (int at = 0; at < page.cards.size(); at++) {
            StreamMenuModel.Cell cell = page.cards.get(at);
            TileGrid.Tile card;
            if (cell.kind == StreamMenuModel.Cell.Kind.SHORTCUT) {
                if (saved == null || cell.shortcut >= saved.size()) continue;
                KeyboardShortcuts.Shortcut shortcut = saved.get(cell.shortcut);
                String hostPlatform = o.host != null ? o.host.hostPlatform : null;
                card = ControlCenterCards.card(context, R.drawable.ic_keyboard, shortcut.name,
                        StreamMenuShortcutsPage.keysUnder(shortcut, hostPlatform), null, null, capsShown, view.windowHeightDp());
                card.setOnClickListener(pressed -> host.send(shortcut));
            } else if (cell.kind == StreamMenuModel.Cell.Kind.ADD) {
                card = ControlCenterCards.card(context, R.drawable.ic_plus,
                        StreamMenuCatalog.label(activity, labels, StreamMenuModel.ADD), null, null, null, capsShown,
                        view.windowHeightDp());
                card.setOnClickListener(pressed -> host.addShortcut());
            } else {
                Entry entry = StreamMenuCatalog.find(offered, cell.id);
                // A card of a later feature this client has nothing behind yet.
                if (entry == null) continue;
                if (StreamMenuCatalog.isStatusRow(cell.id)) {
                    status.add(cell);
                    continue;
                }
                card = card(entry, name(entry, labels), cell.on, cell.hotkey, capsShown);
                cellsById.put(cell.id, card);
            }
            grid.addView(card);
            cells[at] = card;
            if (grid.getChildCount() == 1) view.setFirstAction(card);
        }
        // A switch among the rows is a card too: on and off read the same wherever the model put it.
        List<Entry> below = new ArrayList<>();
        for (String id : page.rows) {
            Entry entry = StreamMenuCatalog.find(offered, id);
            if (entry == null) continue;
            if (entry.section == Section.QUICK && entry.checked != null) {
                TileGrid.Tile card = card(entry, activity.getString(entry.label), entry.checked, null, capsShown);
                grid.addView(card);
                cellsById.put(id, card);
                if (grid.getChildCount() == 1) view.setFirstAction(card);
            } else {
                below.add(entry);
            }
        }
        // Pure video-surface Screenshot card on Quick (API 26+).
        if (quick && o.screenshotAvailable) {
            screenshotShown = true;
            Entry shotEntry = StreamMenuCatalog.action(Section.QUICK, Item.SCREENSHOT,
                    R.string.stream_screenshot, R.drawable.ic_camera);
            TileGrid.Tile shotCard = card(shotEntry, activity.getString(R.string.stream_screenshot),
                    null, null, capsShown);
            grid.addView(shotCard);
            cellsById.put(StreamMenuCatalog.id(Item.SCREENSHOT), shotCard);
            if (grid.getChildCount() == 1) view.setFirstAction(shotCard);
        }
        // Client-side local stream quick mute card on Audio (works on every host).
        if (ControlCenterModel.AUDIO.equals(page.module) && o.streamMuteAvailable) {
            streamMuteShown = true;
            Entry muteEntry = StreamMenuCatalog.entry(Section.QUICK, Item.STREAM_MUTE,
                    R.string.stream_audio_mute,
                    o.streamAudioMuted ? R.drawable.ic_volume_off : R.drawable.ic_speaker,
                    o.streamAudioMuted);
            streamMuteCard = card(muteEntry, activity.getString(R.string.stream_audio_mute),
                    o.streamAudioMuted, null, capsShown);
            grid.addView(streamMuteCard);
            cellsById.put(StreamMenuCatalog.id(Item.STREAM_MUTE), streamMuteCard);
            if (grid.getChildCount() == 1) view.setFirstAction(streamMuteCard);
        }
        // Live physical monitor privacy curtain cycle card on Controls & PC (Feature.PRIVACY_CURTAIN).
        if (ControlCenterModel.CONTROLS_PC.equals(page.module) && o.privacyCurtainOffered) {
            privacyCurtainShown = true;
            boolean curtainActive = privacyCurtainActive(o);
            Entry curtainEntry = StreamMenuCatalog.entry(Section.HOST, Item.PRIVACY_CURTAIN,
                    R.string.stream_privacy_curtain,
                    curtainActive ? R.drawable.ic_visibility_off : R.drawable.ic_visibility,
                    curtainActive);
            privacyCurtainCard = ControlCenterCards.card(context, curtainEntry.icon,
                    activity.getString(R.string.stream_privacy_curtain),
                    privacyCurtainStateText(o), curtainActive, null, capsShown, view.windowHeightDp());
            privacyCurtainCard.setEnabled(privacyCurtainEnabled(o));
            names.put(curtainEntry.item, activity.getString(R.string.stream_privacy_curtain));
            host.put(curtainEntry, privacyCurtainCard);
            privacyCurtainCard.setOnClickListener(pressed -> host.choose(curtainEntry));
            grid.addView(privacyCurtainCard);
            cellsById.put(StreamMenuCatalog.id(Item.PRIVACY_CURTAIN), privacyCurtainCard);
            if (grid.getChildCount() == 1) view.setFirstAction(privacyCurtainCard);
        }
        if (grid.getChildCount() == 0) grid.setVisibility(View.GONE);
        // Live Bitrate slider directly on Quick when the stream offers runtime bitrate control.
        if (quick && hasRuntimeBitrate(offered, o)) {
            addBitrateSlider(o);
        }
        // Client-side local stream volume slider directly on Audio (works on every host).
        if (ControlCenterModel.AUDIO.equals(page.module) && o.streamVolumeChange != null) {
            streamVolumeShown = true;
            addVolumeSlider(o);
        }
        // One-tap host update banner directly on Quick when the host advertises Feature.HOST_UPDATE and an available update.
        if (quick && o.hostUpdateVersion != null && !o.hostUpdateVersion.isEmpty()) {
            hostUpdateShown = o.hostUpdateVersion;
            Entry updateEntry = StreamMenuCatalog.action(Section.HOST, Item.UPDATE_HOST, R.string.host_menu_update, R.drawable.ic_download);
            hostUpdateBanner = view.addUpdateBanner(
                    activity.getString(R.string.host_update_stream_action, o.hostUpdateVersion),
                    activity.getString(R.string.host_update_stream_detail));
            host.put(updateEntry, hostUpdateBanner);
            cellsById.put(StreamMenuCatalog.id(Item.UPDATE_HOST), hostUpdateBanner);
            hostUpdateBanner.setOnClickListener(pressed -> host.choose(updateEntry));
        }
        addStatus(page, o, offered, status, labels);
        if (ControlCenterModel.PICTURE.equals(page.module) && o.encoderLoad != null) {
            encoderLoad = view.addNotice(R.drawable.ic_speed, activity.getString(R.string.hardware_gpu_encoder, o.encoderLoad));
        }
        // Instant Replay buffer/recording status folded into Quick when Stream DVR is active.
        if (quick && o.dvr != null) {
            dvrShown = o.dvr.structureKey();
            TextView[] dvrNotes = o.dvr.addNotes(view);
            dvrSaveNote = dvrNotes[0];
            dvrRecordNote = dvrNotes[1];
        }
        boolean showMonitorSwitch = ControlCenterModel.PICTURE.equals(page.module)
                && o.monitorDisplays != null && o.monitorDisplays.canSwitch();
        boolean showPadPresetRow = (ControlCenterModel.CONTROLS_PC.equals(page.module)
                || ControlCenterModel.CONTROLLER.equals(page.module)) && o.padPresetSwitch != null;
        if (!below.isEmpty() || showPadPresetRow || showMonitorSwitch) {
            LinearLayout group = view.addRowGroup();
            if (showMonitorSwitch) {
                monitorSwitchShown = true;
                Entry displayEntry = StreamMenuCatalog.action(Section.DISPLAY, Item.SWITCH_DISPLAY,
                        R.string.stream_switch_display, R.drawable.ic_monitor);
                com.limelight.nativeapi.NativeDisplays.DisplayInfo active = o.monitorDisplays.current();
                String value = active != null ? active.shortLabel(activity) : null;
                monitorSwitchRow = view.addStatusRow(group,
                        activity.getString(R.string.stream_switch_display), value, null);
                host.put(displayEntry, monitorSwitchRow);
                cellsById.put(StreamMenuCatalog.id(Item.SWITCH_DISPLAY), monitorSwitchRow);
                monitorSwitchRow.setOnClickListener(pressed -> host.choose(displayEntry));
            }
            for (Entry entry : below) {
                MaterialButton row = entry.opensPage() ? view.addPageAction(group, entry.icon, activity.getString(entry.label))
                        : view.addAction(group, entry.icon, activity.getString(entry.label));
                if (entry.checked != null) {
                    if (entry.icon == R.drawable.ic_check) StreamMenuCatalog.markChoice(row, entry.checked);
                    else StreamMenuCatalog.markToggleRow(row, entry.checked);
                }
                host.put(entry, row);
                cellsById.put(StreamMenuCatalog.id(entry.item), row);
                row.setOnClickListener(pressed -> host.choose(entry));
            }
            if (showPadPresetRow) {
                padPresetRowShown = true;
                padPresetNameShown = o.activePadPresetName;
                MenuRow presetRow = view.addStatusRow(group,
                        activity.getString(R.string.pad_preset_switch_title), o.activePadPresetName, null);
                presetRow.setOnClickListener(pressed -> o.padPresetSwitch.run());
            }
        }
    }

    private static boolean hasRuntimeBitrate(List<Entry> offered, Options o) {
        if (o.bitrateKbps <= 0 || o.bitrateChange == null) return false;
        return StreamMenuCatalog.find(offered, StreamMenuCatalog.id(Item.BITRATE)) != null
                || StreamMenuCatalog.find(offered, StreamMenuCatalog.id(Item.RATE_CHANGE)) != null;
    }

    private void addBitrateSlider(Options o) {
        if (bitrateSlider != null || o.bitrateKbps <= 0 || o.bitrateChange == null) return;
        TextView[] shown = new TextView[1];
        bitrateSlider = BitrateSlider.inline(context, o.bitrateKbps, o.bitratePyroWave, text -> {
            if (shown[0] != null) shown[0].setText(text);
            if (bitrateRow != null) bitrateRow.setValue(text);
        }, o.bitrateChange);
        shown[0] = view.addSliderCard(activity.getString(R.string.stream_bitrate), BitrateSlider.text(activity, o.bitrateKbps), bitrateSlider);
        bitrateShown = shown[0];
        bitrateSlider.setEnabled(!o.bitrateWaiting);
    }

    private void addVolumeSlider(Options o) {
        if (volumeSlider != null || o.streamVolumeChange == null) return;
        StepSlider slider = new StepSlider(context);
        slider.setMax(100);
        slider.setKeyStep(5);
        int pct = Math.max(0, Math.min(100, o.streamVolumePct));
        slider.setPosition(pct);
        slider.setEnabled(o.streamVolumeSupported);
        slider.showValueAboveOnly();
        slider.setPositionText(pos -> activity.getString(R.string.stream_audio_volume_percent, pos));
        slider.setContentDescription(activity.getString(R.string.stream_audio_volume));
        TextView shown = view.addSliderCard(activity.getString(R.string.stream_audio_volume),
                volumeText(pct, o.streamAudioMuted, o.streamVolumeSupported), slider);
        slider.setOnPositionChangeListener((bar, position) -> {
            if (!bar.isEnabled()) return;
            o.streamVolumeChange.accept(position);
            boolean liveMuted = streamMuteCard != null && streamMuteCard.isChecked();
            boolean mutedAfter = position == 0 && liveMuted;
            shown.setText(volumeText(position, mutedAfter, true));
            if (position > 0 && liveMuted) {
                streamMuteCard.setChecked(false);
                streamMuteCard.setIconResource(R.drawable.ic_speaker);
                ControlCenterCards.write(streamMuteCard,
                        activity.getString(R.string.stream_audio_mute),
                        ControlCenterCards.switchState(activity, false));
            }
        });
        volumeSlider = slider;
        volumeShown = shown;
    }

    private CharSequence volumeText(int pct, boolean muted, boolean gainSupported) {
        if (muted) {
            return activity.getString(R.string.stream_audio_muted);
        }
        if (!gainSupported) {
            return activity.getString(R.string.stream_audio_passthrough_volume);
        }
        return activity.getString(R.string.stream_audio_volume_percent, Math.max(0, Math.min(100, pct)));
    }

    private static boolean privacyCurtainActive(Options o) {
        return o.privacyCurtainStatus != null
                && o.privacyCurtainStatus.active
                && o.privacyCurtainStatus.monitorsCovered > 0
                && (o.privacyCurtainStatus.mode == com.limelight.nativeapi.NativePrivacyCurtain.Mode.BLANK
                    || o.privacyCurtainStatus.mode == com.limelight.nativeapi.NativePrivacyCurtain.Mode.POSTER);
    }

    private static boolean privacyCurtainEnabled(Options o) {
        return !o.privacyCurtainBusy && (o.privacyCurtainStatus != null || o.privacyCurtainUnread);
    }

    private CharSequence privacyCurtainStateText(Options o) {
        if (o.privacyCurtainStatus == null) {
            return activity.getString(o.privacyCurtainUnread
                    ? R.string.stream_privacy_curtain_unread
                    : R.string.stream_privacy_curtain_checking);
        }
        if (privacyCurtainActive(o)) {
            return privacyCurtainModeLabel(activity, o.privacyCurtainStatus.mode);
        }
        com.limelight.nativeapi.NativePrivacyCurtain.Mode mode = o.privacyCurtainStatus.mode;
        if (mode == com.limelight.nativeapi.NativePrivacyCurtain.Mode.OFF
                && !o.privacyCurtainStatus.active
                && o.privacyCurtainStatus.monitorsCovered == 0) {
            return activity.getString(R.string.stream_privacy_curtain_off);
        }
        String failed = activity.getString(R.string.ws_files_state_failed);
        if (mode == com.limelight.nativeapi.NativePrivacyCurtain.Mode.BLANK
                || mode == com.limelight.nativeapi.NativePrivacyCurtain.Mode.POSTER) {
            return privacyCurtainModeLabel(activity, mode) + " · " + failed;
        }
        return activity.getString(R.string.stream_privacy_curtain_off) + " · " + failed;
    }

    /** Localized label for a {@link com.limelight.nativeapi.NativePrivacyCurtain.Mode}. */
    static String privacyCurtainModeLabel(android.content.Context ctx,
                                          com.limelight.nativeapi.NativePrivacyCurtain.Mode mode) {
        if (mode == null) return ctx.getString(R.string.stream_privacy_curtain_off);
        switch (mode) {
            case BLANK: return ctx.getString(R.string.stream_privacy_curtain_blank);
            case POSTER: return ctx.getString(R.string.stream_privacy_curtain_poster);
            case OFF:
            default:
                return ctx.getString(R.string.stream_privacy_curtain_off);
        }
    }

    /** Refreshes the local stream mute card and volume slider in place without rebuilding the Audio page. */
    void showLocalAudio(Options o, boolean sliding) {
        if (streamMuteCard != null) {
            streamMuteCard.setChecked(o.streamAudioMuted);
            streamMuteCard.setIconResource(o.streamAudioMuted ? R.drawable.ic_volume_off : R.drawable.ic_speaker);
            ControlCenterCards.write(streamMuteCard,
                    activity.getString(R.string.stream_audio_mute),
                    ControlCenterCards.switchState(activity, o.streamAudioMuted));
        }
        int pct = Math.max(0, Math.min(100, o.streamVolumePct));
        if (volumeSlider != null) {
            volumeSlider.setEnabled(o.streamVolumeSupported);
            if (!sliding) {
                volumeSlider.setPosition(pct);
            }
        }
        if (volumeShown != null && !sliding) {
            volumeShown.setText(volumeText(pct, o.streamAudioMuted, o.streamVolumeSupported));
        }
    }

    /** Refreshes the Privacy curtain card in place when the host's async status arrives or cycles. */
    void showPrivacyCurtain(Options o) {
        if (privacyCurtainCard == null) return;
        boolean active = privacyCurtainActive(o);
        privacyCurtainCard.setChecked(active);
        privacyCurtainCard.setEnabled(privacyCurtainEnabled(o));
        privacyCurtainCard.setIconResource(active ? R.drawable.ic_visibility_off : R.drawable.ic_visibility);
        ControlCenterCards.write(privacyCurtainCard,
                activity.getString(R.string.stream_privacy_curtain),
                privacyCurtainStateText(o));
    }

    /** Refreshes the Switch display row value in place after a display switch completes. */
    void showMonitorSwitch(Options o) {
        if (monitorSwitchRow == null || o.monitorDisplays == null) return;
        com.limelight.nativeapi.NativeDisplays.DisplayInfo active = o.monitorDisplays.current();
        monitorSwitchRow.setValue(active != null ? active.shortLabel(activity) : null);
    }

    private TileGrid.Tile card(Entry entry, CharSequence name, Boolean on, String hotkey, boolean capsShown) {
        TileGrid.Tile card = ControlCenterCards.card(context, entry.icon, name,
                on == null ? null : ControlCenterCards.switchState(activity, on), on,
                hotkey == null ? null : hotkey.toUpperCase(Locale.ROOT), capsShown, view.windowHeightDp());
        names.put(entry.item, name);
        host.put(entry, card);
        card.setOnClickListener(pressed -> host.choose(entry));
        return card;
    }

    /** A switch's card shows its new state in place: amber and On, or plain and Off. */
    boolean refresh(Entry entry, MaterialButton button) {
        if (!(button instanceof TileGrid.Tile card) || !names.containsKey(entry.item) || entry.checked == null) return false;
        boolean on = Boolean.TRUE.equals(entry.checked);
        card.setChecked(on);
        card.setIconResource(entry.icon);
        ControlCenterCards.write(card, names.get(entry.item), ControlCenterCards.switchState(activity, on));
        return true;
    }

    // The bitrate's wide card and the rows with their values, under the cards: the same items, in the model's words.
    private void addStatus(ControlCenterModel.Page page, Options o, List<Entry> offered, List<StreamMenuModel.Cell> status,
                           Map<String, String> labels) {
        if (status.isEmpty()) return;
        boolean nativeOffered = StreamMenuCatalog.find(offered, StreamMenuCatalog.id(Item.NATIVE_PAGE)) != null;
        boolean quality = false;
        for (StreamMenuModel.Cell cell : status) {
            quality |= cell.id.equals(StreamMenuCatalog.id(Item.BITRATE)) || cell.id.equals(StreamMenuCatalog.id(Item.RATE_CHANGE));
        }
        if (quality && o.bitrateKbps > 0 && o.bitrateChange != null) {
            addBitrateSlider(o);
        }
        LinearLayout group = view.addRowGroup();
        String facts = o.connection == null ? null : o.connection.summary(activity);
        for (StreamMenuModel.Cell cell : status) {
            Entry entry = StreamMenuCatalog.find(offered, cell.id);
            String value = null;
            // The stream's facts stand on the PC's own row where there is one, else on the overlay's: once in the menu.
            if (entry.item == Item.NATIVE_PAGE || (entry.item == Item.OVERLAY_PAGE && !nativeOffered)) value = facts;
            // The rate-change row opens the frame-rate dialog; a host without it only has the bitrate row (nightjar #134).
            else if (entry.item == Item.RATE_CHANGE && o.streamFps > 0) value = o.streamFps + " FPS";
            else if (entry.item == Item.BITRATE && o.bitrateKbps > 0) value = BitrateSlider.text(activity, o.bitrateKbps);
            MenuRow row = view.addStatusRow(group, name(entry, labels), value,
                    cell.hotkey == null ? null : cell.hotkey.toUpperCase(Locale.ROOT));
            if (entry.item == Item.BITRATE) bitrateRow = row;
            host.put(entry, row);
            cellsById.put(cell.id, row);
            row.setOnClickListener(pressed -> host.choose(entry));
            cells[page.cards.indexOf(cell)] = row;
        }
    }

    /** The stream's bitrate while the page is open: the slider and the bitrate row show it, without sending anything. */
    void showBitrate(int kbps, boolean usable) {
        if (bitrateSlider == null || kbps <= 0) return;
        bitrateSlider.setEnabled(usable);
        BitrateSlider.moveTo(bitrateSlider, kbps);
        String text = BitrateSlider.text(activity, kbps);
        if (bitrateShown != null) bitrateShown.setText(text);
        if (bitrateRow != null) bitrateRow.setValue(text);
    }

    /** The encoder's load as the PC says it now. */
    void showEncoderLoad(String percent) {
        if (encoderLoad != null && percent != null) encoderLoad.setText(activity.getString(R.string.hardware_gpu_encoder, percent));
    }

    /** Whether the rendered Quick page already matches {@code dvr}'s structural layout. */
    boolean dvrStructureMatches(StreamMenuDvrSection dvr) {
        String wanted = dvr != null ? dvr.structureKey() : null;
        return java.util.Objects.equals(wanted, dvrShown);
    }

    /** Updates the retained Instant Replay note labels in place without rebuilding the page. */
    void showDvr(StreamMenuDvrSection dvr) {
        if (dvr == null || (dvrSaveNote == null && dvrRecordNote == null)) return;
        StreamMenuDvrSection.Row[] dvrRows = dvr.rows();
        setNoteTextIfChanged(dvrSaveNote, dvrRows[0].detail);
        setNoteTextIfChanged(dvrRecordNote, dvrRows[1].detail);
    }

    private static void setNoteTextIfChanged(TextView view, String text) {
        if (view != null && text != null && !android.text.TextUtils.equals(view.getText(), text)) {
            view.setText(text);
        }
    }
}
