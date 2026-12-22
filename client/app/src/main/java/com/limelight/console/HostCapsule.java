package com.limelight.console;

import android.content.Intent;
import android.view.View;
import android.view.ViewGroup;

import androidx.activity.ComponentActivity;

import com.limelight.AppView;
import com.limelight.DvrClipsActivity;
import com.limelight.FolderBrowserActivity;
import com.limelight.R;
import com.limelight.computers.ComputerManagerService;
import com.limelight.computers.GameAction;
import com.limelight.computers.HostActions;
import com.limelight.computers.HostMenu;
import com.limelight.files.FileTransferActivity;
import com.limelight.grid.PcGridAdapter;
import com.limelight.nativeapi.NativePcPower;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.nvstream.http.PairingManager;
import com.limelight.preferences.HostStreamSettings;
import com.limelight.ui.ActionSheet;
import com.limelight.utils.LaunchSource;

import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * The PC selector on Home and All games names a responding PC when possible.
 * One PC opens the shared actions menu. Several open the PC switcher.
 */
final class HostCapsule {
    /** What the capsule reads from its screen. */
    interface Screen {
        /** The PCs and games the screen shows now. */
        HomeModel model();

        ComputerDetails host(String uuid);

        /** The computer manager, or null while it is not bound. */
        ComputerManagerService.ComputerManagerBinder binder();

        HostActions actions();

        /** Shows only this PC's games on the screen ({@code uuid}), or every PC's (null), and saves the choice. */
        void setHostFilter(String uuid);

        /** All paired PCs currently known to the screen, even when a host filter is active. */
        default List<ComputerDetails> allHosts() { return Collections.emptyList(); }
    }

    private final ComponentActivity activity;
    private final ViewGroup sheetHost;
    private final View capsule;
    private final Screen screen;
    private HostSheet sheet;
    private ActionSheet menu;

    /**
     * @param sheetHost the screen's root, which the sheet of PCs is laid over
     * @param capsule the capsule, with its name ({@code home_pc_name}) and dot ({@code home_pc_dot}) inside
     */
    HostCapsule(ComponentActivity activity, ViewGroup sheetHost, View capsule, Screen screen) {
        this.activity = activity;
        this.sheetHost = sheetHost;
        this.capsule = capsule;
        this.screen = screen;
    }

    /** The PC the capsule names: the first that answers, else the first. */
    static HomeModel.HostCard shownHost(HomeModel model) {
        HomeModel.HostCard shown = null;
        for (HomeModel.HostCard card : model.hosts) {
            if (shown == null || (card.online && !shown.online)) shown = card;
        }
        return shown;
    }

    /** Names the PC of {@code model}; hidden while there is none. */
    void show(HomeModel model) {
        HomeModel.HostCard shown = shownHost(model);
        final HomeModel.HostCard only = model.hosts.size() == 1 ? shown : null;
        HomeChrome.showHost(capsule, shown, v -> {
            if (only != null) showOptions(only);
            else showSheet();
        });
    }

    /** Show each PC's status and return focus to the selector on Back. */
    void showSheet() {
        if (menu != null) return;
        if (sheet == null) sheet = HostSheet.attach(activity, sheetHost, capsule);
        if (sheet.isOpen()) return;
        HomeModel model = screen.model();
        List<HostSheet.Row> rows = new ArrayList<>();
        HomeModel.HostCard current = shownHost(model);
        for (HomeModel.HostCard card : model.hosts) {
            rows.add(HostSheet.rowOf(activity, card, screen.host(card.uuid), runningGameOf(model, card.uuid), card == current));
        }
        sheet.show(rows, this::showOptions);
    }

    /** Opens the existing options sheet for {@code uuid} without starting or resuming any game. */
    void showOptionsFor(String uuid) {
        if (uuid == null || uuid.isEmpty()) return;
        for (HomeModel.HostCard card : screen.model().hosts) {
            if (uuid.equals(card.uuid)) {
                showOptions(card);
                return;
            }
        }
        ComputerDetails details = screen.host(uuid);
        if (details != null) {
            boolean online = details.state == ComputerDetails.State.ONLINE;
            showOptions(new HomeModel.HostCard(details.uuid, details.displayName(),
                    online ? HomeModel.HostLine.GAMES : HomeModel.HostLine.OFFLINE, 0, online));
        }
    }

    /**
     * PC switcher opened from Work: lists all known paired PCs and opens another online PC's
     * destination remembering its own Games/Work choice, never auto-resuming a running game.
     */
    void showWorkSwitcher(String activeUuid) {
        if (menu != null) return;
        if (sheet == null) sheet = HostSheet.attach(activity, sheetHost, capsule);
        if (sheet.isOpen()) return;
        HomeModel model = screen.model();
        Map<String, HomeModel.HostCard> byUuid = new LinkedHashMap<>();
        for (HomeModel.HostCard card : model.hosts) {
            byUuid.put(card.uuid, card);
        }
        for (ComputerDetails details : screen.allHosts()) {
            if (details == null || details.uuid == null || byUuid.containsKey(details.uuid)) continue;
            boolean online = details.state == ComputerDetails.State.ONLINE;
            byUuid.put(details.uuid, new HomeModel.HostCard(details.uuid, details.displayName(),
                    online ? HomeModel.HostLine.GAMES : HomeModel.HostLine.OFFLINE, 0, online));
        }
        if (byUuid.isEmpty()) return;
        HomeModel.HostCard fallbackCurrent = shownHost(model);
        List<HostSheet.Row> rows = new ArrayList<>(byUuid.size());
        for (HomeModel.HostCard card : byUuid.values()) {
            boolean current = activeUuid != null ? activeUuid.equals(card.uuid)
                    : (fallbackCurrent != null && fallbackCurrent.uuid.equals(card.uuid));
            rows.add(HostSheet.rowOf(activity, card, screen.host(card.uuid),
                    runningGameOf(model, card.uuid), current));
        }
        sheet.show(rows, picked -> onWorkSwitchPicked(picked, activeUuid));
    }

    private void onWorkSwitchPicked(HomeModel.HostCard picked, String activeUuid) {
        if (picked == null) return;
        ComputerDetails details = screen.host(picked.uuid);
        boolean onlinePaired = details != null
                ? details.state == ComputerDetails.State.ONLINE && details.pairState == PairingManager.PairState.PAIRED
                : picked.online;
        if (!picked.uuid.equals(activeUuid) && onlinePaired) {
            openLibrary(activity, picked.uuid, details != null ? details.displayName() : picked.name);
            return;
        }
        showOptions(picked);
    }

    /** The PC's options, the same list as on the PCs page (only for PCs this device is paired with). */
    void showOptions(HomeModel.HostCard card) {
        ComputerDetails details = screen.host(card.uuid);
        if (menu != null || details == null) return;
        ActionSheet options = HostMenu.build(activity, details, PcGridAdapter.rowState(details, false),
                runningGameOf(screen.model(), card.uuid), GameAction.pcOptions(activity, () -> screen.host(card.uuid),
                        () -> runningApp(screen.model(), card.uuid), screen::binder, LaunchSource.CONSOLE_RESUME,
                        action -> onAction(details, action)), sheet -> addHostFilter(sheet, card.uuid));
        menu = options;
        options.setOnDismissListener(dialog -> {
            if (menu == options) menu = null;
        });
        options.show();
    }

    /** Dismisses any open host sheet or options menu when the owning activity is torn down. */
    void dismiss() {
        if (menu != null) {
            if (menu.isShowing()) menu.dismiss();
            menu = null;
        }
        if (sheet != null) {
            sheet.close();
        }
    }

    /** A filter only changes Home when there are multiple PCs. Always keep an active filter reversible. */
    private void addHostFilter(ActionSheet sheet, String uuid) {
        HomeModel model = screen.model();
        boolean onlyThis = uuid.equals(model.hostFilter);
        if (!onlyThis && model.hosts.size() < 2 && screen.allHosts().size() < 2) return;
        com.google.android.material.button.MaterialButton action = sheet.addAction(R.drawable.ic_glass_pcs,
                activity.getString(onlyThis ? R.string.console_filter_all_pcs : R.string.console_filter_only_pc));
        action.setOnClickListener(v -> {
            sheet.dismiss();
            screen.setHostFilter(onlyThis ? null : uuid);
        });
    }

    /** The title of the game running on the PC, from what the screen shows; null when it does not say. */
    static String runningGameOf(HomeModel model, String hostUuid) {
        NvApp game = runningApp(model, hostUuid);
        return game == null ? null : game.getAppName();
    }

    private static NvApp runningApp(HomeModel model, String hostUuid) {
        for (HomeModel.GameCard card : model.continuePlaying) {
            if (card.hostUuid.equals(hostUuid) && card.badge == HomeModel.Badge.RUNNING) {
                return CoverLoaders.appOf(card.title, card.appId, card.source);
            }
        }
        return null;
    }

    static void openLibrary(android.app.Activity activity, String uuid, String name) {
        activity.startActivity(new Intent(activity, AppView.class)
                .putExtra(AppView.NAME_EXTRA, name)
                .putExtra(AppView.UUID_EXTRA, uuid));
    }

    private void onAction(ComputerDetails details, int action) {
        HostActions actions = screen.actions();
        switch (action) {
            case HostMenu.LIBRARY:
                openLibrary(activity, details.uuid, details.displayName());
                break;
            case HostMenu.WAKE:
                actions.wake(details);
                break;
            case HostMenu.SLEEP:
                actions.sleep(details);
                break;
            case HostMenu.HIBERNATE:
                actions.pcPower(details, NativePcPower.Action.HIBERNATE);
                break;
            case HostMenu.RESTART:
                actions.pcPower(details, NativePcPower.Action.RESTART);
                break;
            case HostMenu.SHUT_DOWN:
                actions.pcPower(details, NativePcPower.Action.SHUT_DOWN);
                break;
            case HostMenu.UPDATE_HOST:
                actions.updateHost(details);
                break;
            case HostMenu.PAIR_ANOTHER:
                actions.pairAnother(details);
                break;
            case HostMenu.COOP:
                actions.joinCoop(details);
                break;
            case HostMenu.MIC_ONLY:
                actions.micOnly(details);
                break;
            case HostMenu.FILES:
                activity.startActivity(FileTransferActivity.forPc(activity, details.uuid));
                break;
            case HostMenu.WEB_UI:
                com.limelight.HostWebUiActivity.openForComputer(activity, details);
                break;
            case HostMenu.PC_SETTINGS:
                HostStreamSettings.show(activity, details.uuid, details.displayName());
                break;
            case HostMenu.CONNECTION_ADDRESS:
                actions.chooseAddress(details);
                break;
            case HostMenu.SHARED_FOLDERS:
                FolderBrowserActivity.open(activity, details);
                break;
            case HostMenu.DVR_CLIPS:
                DvrClipsActivity.open(activity, details);
                break;
            case HostMenu.RENAME:
                actions.rename(details);
                break;
            case HostMenu.UNPAIR:
                actions.confirmUnpair(details);
                break;
            case HostMenu.REMOVE:
                actions.confirmRemove(details);
                break;
            default:
                break;
        }
    }
}
