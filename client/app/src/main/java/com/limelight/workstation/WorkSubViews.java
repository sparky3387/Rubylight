/** Sub-navigation and detail tabs for Nightjar's 8.0 Work destination. */
package com.limelight.workstation;

import android.Manifest;
import android.app.Activity;
import android.app.Presentation;
import android.content.Context;
import android.content.ContextWrapper;
import android.content.pm.PackageManager;
import android.hardware.display.DisplayManager;
import android.net.Uri;
import android.os.Looper;
import android.text.Editable;
import android.text.InputType;
import android.text.TextWatcher;
import android.util.DisplayMetrics;
import android.view.Display;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.EditText;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.SeekBar;
import android.widget.TextView;
import android.widget.Toast;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;
import androidx.appcompat.widget.AppCompatEditText;
import androidx.core.app.ActivityCompat;
import androidx.core.content.ContextCompat;

import com.google.android.material.button.MaterialButton;
import com.google.android.material.materialswitch.MaterialSwitch;
import com.limelight.R;
import com.limelight.nativeapi.NativeApiException;
import com.limelight.nativeapi.NativeWorkstation;
import com.limelight.ui.WrapRow;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;

/**
 * Hosts the Overview, Applications, Displays, Devices, Files and Performance tabs over one
 * {@link WorkHostState}. Selecting a tab or rendering never starts a stream; only explicit
 * controls invoke the host routes or confirmation dialogs.
 */
public final class WorkSubViews extends LinearLayout {
    public static final String TAB_OVERVIEW = "Overview";
    public static final String TAB_APPLICATIONS = "Applications";
    public static final String TAB_DISPLAYS = "Displays";
    public static final String TAB_DEVICES = "Devices";
    public static final String TAB_FILES = "Files";
    public static final String TAB_PERFORMANCE = "Performance";
    public static final int REQUEST_MICROPHONE_PERMISSION = 73;

    private static final String[] TABS = {
            TAB_OVERVIEW, TAB_APPLICATIONS, TAB_DISPLAYS,
            TAB_DEVICES, TAB_FILES, TAB_PERFORMANCE
    };
    private static final String[] PERIPHERAL_CLASSES = {
            "playback", "microphone", "webcam", "printer", "usb", "tablet", "security_key"
    };

    private final WorkHostState state;
    private final Map<String, MaterialButton> tabButtons = new LinkedHashMap<>();
    private final LinearLayout webAuthnBanner;
    private final TextView webAuthnMessage;
    private final TextView webAuthnDetail;
    private final MaterialButton webAuthnApproveButton;
    private final MaterialButton webAuthnCancelButton;
    private final LinearLayout tabRow;
    private final LinearLayout content;
    private final WorkOverviewView overviewView;
    private final LinearLayout appsPage = new LinearLayout(getContext());
    private final LinearLayout displaysPage = new LinearLayout(getContext());
    private final LinearLayout devicesPage = new LinearLayout(getContext());
    private final LinearLayout filesPage = new LinearLayout(getContext());
    private final LinearLayout performancePage = new LinearLayout(getContext());
    @Nullable private WorkFilePickerFragment filePicker;
    @Nullable private NativeWorkstation.FileEntrySummary pendingDownloadEntry;
    private long pendingDownloadShare;
    @Nullable private WorkHostState.AttachmentIdentity pendingDownloadIdentity;
    @Nullable private String uploadStatus;
    @Nullable private WorkHostState.AttachmentIdentity filePageOwner;
    private final MaterialButton fullDesktopButton;
    private final MaterialButton appsPresentationButton;
    private final TextView presentationHint;
    private final TextView microphoneHint;
    private boolean microphonePermissionDenied;

    private final EditText appSearch;
    private final LinearLayout appsList;
    private final TextView appsSummary;
    private final LinearLayout taskManagerList;
    private final LinearLayout terminalSection;

    private final LinearLayout displaysList;
    private final TextView externalDisplayView;
    private final MaterialButton externalDisplayButton;
    @Nullable private Presentation externalPresentation;

    private final Map<String, MaterialSwitch> peripheralSwitches = new LinkedHashMap<>();
    private final MaterialSwitch clipboardReadSwitch;
    private final MaterialSwitch clipboardWriteSwitch;
    private final MaterialSwitch notificationsSwitch;

    private final WorkHostState.Listener stateListener = new WorkHostState.Listener() {
        @Override public void onWorkStateChanged(@NonNull WorkHostState ignored) {
            retireStaleDownloadSelection();
            render();
        }

        @Override public void onWorkError(@NonNull String action, @NonNull NativeApiException error) {
            if (("clipboard upload".equals(action) || "file offer".equals(action)
                    || "upload".equals(action) || "download".equals(action)
                    || "files".equals(action) || "file transfer".equals(action))
                    && error.getMessage() != null) {
                uploadStatus = error.getMessage();
                runOnUi(WorkSubViews.this::render);
            }
        }
    };

    private void retireStaleDownloadSelection() {
        if (pendingDownloadIdentity != null
                && (!state.matchesAttachment(pendingDownloadIdentity) || !state.canReadFiles())) {
            pendingDownloadEntry = null;
            pendingDownloadShare = 0;
            pendingDownloadIdentity = null;
        }
    }

    private void clearPendingDownloadSelection() {
        pendingDownloadEntry = null;
        pendingDownloadShare = 0;
        pendingDownloadIdentity = null;
    }

    private String controlUnavailableMessage() {
        return getContext().getString(R.string.ws_err_control_unavailable);
    }

    private String clipboardUploadDeniedMessage() {
        if (!state.hasLiveControlAttachment()) return controlUnavailableMessage();
        return getContext().getString(!state.grants().canClipboardWrite()
                ? R.string.ws_err_clipboard_write_denied
                : R.string.ws_err_files_write_denied);
    }

    private String clipboardDownloadDeniedMessage() {
        if (!state.hasLiveControlAttachment()) return controlUnavailableMessage();
        return getContext().getString(!state.grants().canClipboardRead()
                ? R.string.ws_err_clipboard_read_denied
                : R.string.ws_err_files_read_denied);
    }

    private String filesReadDeniedMessage() {
        if (!state.hasLiveControlAttachment()) return controlUnavailableMessage();
        return getContext().getString(R.string.ws_files_read_denied);
    }

    private String filesWriteDeniedMessage() {
        if (!state.hasLiveControlAttachment()) return controlUnavailableMessage();
        return getContext().getString(R.string.ws_files_write_denied);
    }

    private String filesBrowseDeniedMessage() {
        if (!state.hasLiveControlAttachment()) return controlUnavailableMessage();
        return getContext().getString(R.string.ws_files_no_grant);
    }

    private String transferDeniedMessage(@NonNull WorkHostState.FileTransfer transfer) {
        boolean upload = WorkHostState.isUploadDirection(transfer.direction);
        if (!state.hasLiveControlAttachment()) return controlUnavailableMessage();
        if (transfer.clipboard) {
            if (upload) {
                return getContext().getString(!state.grants().canClipboardWrite()
                        ? R.string.ws_err_clipboard_write_denied
                        : R.string.ws_err_files_write_denied);
            }
            return getContext().getString(!state.grants().canClipboardRead()
                    ? R.string.ws_err_clipboard_read_denied
                    : R.string.ws_err_files_read_denied);
        }
        return getContext().getString(upload
                ? R.string.ws_files_write_denied : R.string.ws_files_read_denied);
    }

    private boolean canAcceptOffer(@NonNull WorkHostState.FileOffer offer) {
        if (offer.isWireBacked()) return state.canAcceptClipboardFiles();
        return WorkHostState.isUploadDirection(offer.direction)
                ? state.canWriteFiles() : state.canReadFiles();
    }

    private String offerDeniedMessage(@NonNull WorkHostState.FileOffer offer) {
        if (offer.isWireBacked()) return clipboardDownloadDeniedMessage();
        return WorkHostState.isUploadDirection(offer.direction)
                ? filesWriteDeniedMessage() : filesReadDeniedMessage();
    }

    private final WorkWebAuthnBridge.Listener webAuthnListener = ignored -> runOnUi(this::renderWebAuthnBanner);
    @Nullable private WorkWebAuthnBridge boundWebAuthnBridge;

    private static void runOnUi(Runnable work) {
        if (Looper.myLooper() == Looper.getMainLooper()) work.run();
        else new android.os.Handler(Looper.getMainLooper()).post(work);
    }

    private String selectedTab = TAB_OVERVIEW;
    private List<WorkHostState.Display> displayDraft = new ArrayList<>();
    private List<WorkHostState.Display> displaySource = new ArrayList<>();
    private long displayDraftRevision = -1;
    private int customCpu;
    private int customBandwidth;
    private int customFrameRate;
    private int customGpu;
    private boolean customInitialized;
    private boolean renderingDevices;
    private boolean listening;
    private boolean disposed;

    public WorkSubViews(@NonNull Context context, @NonNull WorkHostState state) {
        this(context, state, null);
    }

    public WorkSubViews(@NonNull Context context, @NonNull WorkHostState state,
                        @Nullable WorkWebAuthnBridge webAuthnBridge) {
        super(context);
        this.state = state;
        setOrientation(VERTICAL);
        setClipChildren(false);
        setClipToPadding(false);
        setSaveEnabled(false);
        setSaveFromParentEnabled(false);

        webAuthnBanner = WorkStyle.card(context);
        webAuthnBanner.setVisibility(GONE);
        webAuthnMessage = WorkStyle.text(context, "");
        webAuthnMessage.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_ASSERTIVE);
        webAuthnBanner.addView(webAuthnMessage);
        webAuthnDetail = WorkStyle.supporting(context, "");
        WorkStyle.addWithTopMargin(webAuthnBanner, webAuthnDetail, 4);
        LinearLayout webAuthnActions = WorkStyle.row(context);
        webAuthnApproveButton = WorkStyle.smallButton(context,
                context.getString(R.string.ws_webauthn_use_key), true);
        webAuthnApproveButton.setOnClickListener(v -> {
            WorkWebAuthnBridge bridge = boundWebAuthnBridge;
            if (bridge != null) bridge.approve();
        });
        webAuthnActions.addView(webAuthnApproveButton);
        webAuthnCancelButton = WorkStyle.smallButton(context,
                context.getString(R.string.ws_dialog_cancel), false);
        webAuthnCancelButton.setOnClickListener(v -> {
            WorkWebAuthnBridge bridge = boundWebAuthnBridge;
            if (bridge != null) bridge.cancel();
        });
        LinearLayout.LayoutParams cancelParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        cancelParams.setMarginStart(WorkStyle.dp(context, 6));
        webAuthnActions.addView(webAuthnCancelButton, cancelParams);
        WorkStyle.addWithTopMargin(webAuthnBanner, webAuthnActions, 8);
        addView(webAuthnBanner, new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        HorizontalScrollView tabScroll = new HorizontalScrollView(context);
        tabScroll.setHorizontalScrollBarEnabled(false);
        tabScroll.setFocusable(false);
        tabScroll.setSaveEnabled(false);
        tabRow = new LinearLayout(context);
        tabRow.setOrientation(HORIZONTAL);
        tabRow.setPadding(0, WorkStyle.dp(context, 4), 0, WorkStyle.dp(context, 4));
        tabRow.setSaveEnabled(false);
        tabRow.setSaveFromParentEnabled(false);
        for (String tab : TABS) {
            MaterialButton button = WorkStyle.smallButton(context, tabLabel(context, tab), false);
            button.setId(View.generateViewId());
            button.setOnClickListener(v -> selectTab(tab));
            LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            params.setMarginEnd(WorkStyle.dp(context, 6));
            tabRow.addView(button, params);
            tabButtons.put(tab, button);
        }
        tabScroll.addView(tabRow, new HorizontalScrollView.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        addView(tabScroll, new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        content = new LinearLayout(context);
        content.setOrientation(VERTICAL);
        content.setSaveEnabled(false);
        content.setSaveFromParentEnabled(false);
        addView(content, new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        overviewView = new WorkOverviewView(context, state);
        content.addView(overviewView, new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        for (LinearLayout page : new LinearLayout[]{
                appsPage, displaysPage, devicesPage, filesPage, performancePage}) {
            page.setOrientation(VERTICAL);
            page.setClipChildren(false);
            page.setClipToPadding(false);
            page.setSaveEnabled(false);
            page.setSaveFromParentEnabled(false);
            content.addView(page, new LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        }

        // Applications page structure with a stable search field and lists.
        appsSummary = WorkStyle.sectionTitle(context,
                context.getString(R.string.ws_tab_applications));
        appsPage.addView(appsSummary);
        LinearLayout appControls = WorkStyle.row(context);
        appSearch = new AppCompatEditText(context);
        appSearch.setHint(context.getString(R.string.ws_apps_search_hint));
        appSearch.setInputType(InputType.TYPE_CLASS_TEXT);
        appSearch.setSingleLine(true);
        appSearch.setSaveEnabled(false);
        appSearch.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence s, int start, int count, int after) { }
            @Override public void onTextChanged(CharSequence s, int start, int before, int count) { }
            @Override public void afterTextChanged(Editable s) { renderAppsList(); }
        });
        appControls.addView(appSearch, new LinearLayout.LayoutParams(
                0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        MaterialButton refreshApps = WorkStyle.smallButton(context,
                context.getString(R.string.ws_apps_refresh), false);
        refreshApps.setOnClickListener(v -> state.refreshApps());
        LinearLayout.LayoutParams refreshParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        refreshParams.setMarginStart(WorkStyle.dp(context, 6));
        appControls.addView(refreshApps, refreshParams);
        WorkStyle.addWithTopMargin(appsPage, appControls, 6);

        appsList = new LinearLayout(context);
        appsList.setOrientation(VERTICAL);
        appsList.setSaveEnabled(false);
        WorkStyle.addWithTopMargin(appsPage, appsList, 6);

        WorkStyle.addWithTopMargin(appsPage,
                WorkStyle.sectionTitle(context,
                        context.getString(R.string.ws_task_manager_title)), 14);
        MaterialButton refreshManage = WorkStyle.smallButton(context,
                context.getString(R.string.ws_task_manager_refresh), false);
        refreshManage.setOnClickListener(v -> state.refreshManage());
        appsPage.addView(refreshManage);
        taskManagerList = new LinearLayout(context);
        taskManagerList.setOrientation(VERTICAL);
        taskManagerList.setSaveEnabled(false);
        WorkStyle.addWithTopMargin(appsPage, taskManagerList, 6);

        WorkStyle.addWithTopMargin(appsPage,
                WorkStyle.sectionTitle(context,
                        context.getString(R.string.ws_terminal_title)), 14);
        terminalSection = new LinearLayout(context);
        terminalSection.setOrientation(VERTICAL);
        terminalSection.setSaveEnabled(false);
        appsPage.addView(terminalSection);

        // Displays page structure with a draft layout that only applies on request.
        displaysPage.addView(WorkStyle.sectionTitle(context,
                context.getString(R.string.ws_tab_displays)));
        LinearLayout displayControls = WorkStyle.row(context);
        MaterialButton refreshDisplays = WorkStyle.smallButton(context,
                context.getString(R.string.ws_displays_refresh), false);
        refreshDisplays.setOnClickListener(v -> state.refreshDisplays());
        displayControls.addView(refreshDisplays);
        MaterialButton matchClient = WorkStyle.smallButton(context,
                context.getString(R.string.ws_displays_match_client), false);
        matchClient.setOnClickListener(v -> matchClientDisplay());
        LinearLayout.LayoutParams matchParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        matchParams.setMarginStart(WorkStyle.dp(context, 6));
        displayControls.addView(matchClient, matchParams);
        WorkStyle.addWithTopMargin(displaysPage, displayControls, 6);
        displaysList = new LinearLayout(context);
        displaysList.setOrientation(VERTICAL);
        displaysList.setSaveEnabled(false);
        WorkStyle.addWithTopMargin(displaysPage, displaysList, 6);
        externalDisplayView = WorkStyle.supporting(context, "");
        WorkStyle.addWithTopMargin(displaysPage, externalDisplayView, 8);
        externalDisplayButton = WorkStyle.smallButton(context,
                context.getString(R.string.ws_displays_map_external), false);
        externalDisplayButton.setOnClickListener(v -> mapToExternalDisplay());
        WorkStyle.addWithTopMargin(displaysPage, externalDisplayButton, 4);

        // Devices page structure with live grant gating.
        devicesPage.addView(WorkStyle.sectionTitle(context,
                context.getString(R.string.ws_tab_devices)));
        WorkStyle.addWithTopMargin(devicesPage,
                WorkStyle.supporting(context, context.getString(R.string.ws_devices_hint)), 2);
        MaterialButton refreshDevices = WorkStyle.smallButton(context,
                context.getString(R.string.ws_devices_refresh), false);
        refreshDevices.setOnClickListener(v -> state.refreshPeripherals());
        WorkStyle.addWithTopMargin(devicesPage, refreshDevices, 4);
        for (String cls : PERIPHERAL_CLASSES) {
            LinearLayout row = WorkStyle.row(context);
            String labelText = peripheralLabel(context, cls);
            TextView label = WorkStyle.text(context, labelText);
            row.addView(label, new LinearLayout.LayoutParams(
                    0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
            MaterialSwitch toggle = new MaterialSwitch(context);
            toggle.setContentDescription(labelText);
            toggle.setSaveEnabled(false);
            row.addView(toggle);
            WorkStyle.addWithTopMargin(devicesPage, row, 6);
            peripheralSwitches.put(cls, toggle);
        }
        WorkStyle.addWithTopMargin(devicesPage,
                WorkStyle.sectionTitle(context,
                        context.getString(R.string.ws_devices_clipboard_notifications)), 12);
        clipboardReadSwitch = addSwitchRow(devicesPage,
                context.getString(R.string.ws_devices_clipboard_read));
        clipboardWriteSwitch = addSwitchRow(devicesPage,
                context.getString(R.string.ws_devices_clipboard_write));
        notificationsSwitch = addSwitchRow(devicesPage,
                context.getString(R.string.ws_devices_notifications));

        // Files page is rebuilt on each render; Performance too.
        performancePage.setPadding(0, 0, 0, 0);

        // Presentation mode selector and compact capability hints are created once and updated on render.
        LinearLayout presentationRow = WorkStyle.row(context);
        appsPresentationButton = WorkStyle.smallButton(context,
                context.getString(R.string.ws_presentation_apps), true);
        appsPresentationButton.setOnClickListener(v -> state.setPresentationKind(
                WorkHostState.PresentationKind.APPS));
        presentationRow.addView(appsPresentationButton);
        fullDesktopButton = WorkStyle.smallButton(context,
                context.getString(R.string.ws_presentation_full_desktop), false);
        fullDesktopButton.setOnClickListener(v -> switchToFullDesktop());
        LinearLayout.LayoutParams desktopParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        desktopParams.setMarginStart(WorkStyle.dp(context, 6));
        presentationRow.addView(fullDesktopButton, desktopParams);
        presentationHint = WorkStyle.supporting(context, "");
        microphoneHint = WorkStyle.supporting(context, "");
        LinearLayout.LayoutParams presRowParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        appsPage.addView(presentationRow, 0, presRowParams);
        LinearLayout.LayoutParams presHintParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        presHintParams.topMargin = WorkStyle.dp(context, 4);
        appsPage.addView(presentationHint, 1, presHintParams);
        LinearLayout.LayoutParams micHintParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        micHintParams.topMargin = WorkStyle.dp(context, 2);
        devicesPage.addView(microphoneHint, 2, micHintParams);

        bindWebAuthnBridge(webAuthnBridge != null ? webAuthnBridge : state.webAuthnBridge());
        reattachExistingPicker();
        listen();
        render();
    }

    private final WorkFilePickerFragment.Listener pickerListener =
            new WorkFilePickerFragment.Listener() {
                @Override public long accessRevision(@NonNull WorkFilePickerFragment.PendingOperation.Kind kind) {
                    switch (kind) {
                        case UPLOAD: return state.fileAccessRevision(true, false);
                        case DOWNLOAD: return state.fileAccessRevision(false, false);
                        case CLIPBOARD_UPLOAD: return state.fileAccessRevision(true, true);
                        case CLIPBOARD_DOWNLOAD: return state.fileAccessRevision(false, true);
                        default: throw new IllegalArgumentException("Unknown file selection");
                    }
                }

                @Override
                public void onUploadPicked(@Nullable Uri uri) {
                    WorkSubViews.this.onUploadPicked(uri);
                }

                @Override
                public void onDownloadCreated(@Nullable Uri uri) {
                    WorkSubViews.this.onDownloadCreated(uri);
                }

                @Override
                public void onOperationResult(
                        @NonNull WorkFilePickerFragment.PendingOperation operation,
                        @Nullable Uri uri) {
                    WorkSubViews.this.onPickerOperationResult(operation, uri);
                }
            };

    private void reattachExistingPicker() {
        Context context = getContext();
        if (!(context instanceof Activity)) return;
        WorkFilePickerFragment existing = WorkFilePickerFragment.find((Activity) context);
        if (existing != null) {
            filePicker = existing;
            existing.setListener(pickerListener);
        }
    }

    @Nullable
    private WorkFilePickerFragment pickerFragment() {
        Context context = getContext();
        if (!(context instanceof Activity)) return null;
        WorkFilePickerFragment fragment = WorkFilePickerFragment.ensure((Activity) context);
        if (fragment == null) return null;
        filePicker = fragment;
        fragment.setListener(pickerListener);
        return fragment;
    }

    private void switchToFullDesktop() {
        if (!state.hasAttachment() || !state.supportsDesktopPresentation()
                || !state.grants().control) {
            return;
        }
        WorkHostState.AttachmentIdentity dialogIdentity = state.currentAttachmentIdentity();
        if (dialogIdentity == null) return;
        if (state.isSharing() && state.audienceCount() > 0) {
            Set<String> audienceSnapshot = state.captureViewerAudienceSnapshot();
            WorkLifecycleDialogs.confirmViewerSharing(getContext(), audienceSnapshot.size(),
                    () -> state.switchToFullDesktopDisconnectingViewers(
                            audienceSnapshot, dialogIdentity));
            return;
        }
        state.setPresentationKind(WorkHostState.PresentationKind.FULL_DESKTOP);
    }

    private void onPickerOperationResult(@NonNull WorkFilePickerFragment.PendingOperation op,
                                         @Nullable Uri uri) {
        if (disposed) return;
        if (uri == null) {
            if (op.kind == WorkFilePickerFragment.PendingOperation.Kind.DOWNLOAD) {
                clearPendingDownloadSelection();
            }
            return;
        }
        if (!WorkFileStore.isAuthorizedSafUri(uri)) {
            clearPendingDownloadSelection();
            uploadStatus = getContext().getString(R.string.ws_err_file_uri_not_allowed);
            renderFilesPage();
            return;
        }
        if (!state.matchesAttachment(op.attachmentIdentity)) {
            clearPendingDownloadSelection();
            // Attachment ended or changed while the external picker was open: drop stale result.
            return;
        }
        if (op.accessRevision != pickerListener.accessRevision(op.kind)) {
            clearPendingDownloadSelection();
            if (!state.hasLiveControlAttachment()) {
                uploadStatus = getContext().getString(R.string.ws_err_control_unavailable);
            } else {
                uploadStatus = getContext().getString(R.string.ws_files_state_cancelled);
            }
            renderFilesPage();
            return;
        }
        switch (op.kind) {
            case UPLOAD:
                if (!state.canWriteFiles() || !writableShare(op.shareId)) {
                    uploadStatus = filesWriteDeniedMessage();
                    renderFilesPage();
                    return;
                }
                stageAndPrepareUpload(op.attachmentIdentity, op.shareId, op.parentEntryId, uri);
                break;
            case DOWNLOAD:
                completeSafDownload(op.attachmentIdentity, op.shareId, op.downloadEntry, uri);
                break;
            case CLIPBOARD_UPLOAD:
                if (!state.canSendClipboardFiles()) {
                    uploadStatus = clipboardUploadDeniedMessage();
                    renderFilesPage();
                    return;
                }
                stageAndSendClipboardUpload(op.attachmentIdentity, uri);
                break;
            case CLIPBOARD_DOWNLOAD:
                if (!state.canAcceptClipboardFiles()) {
                    uploadStatus = clipboardDownloadDeniedMessage();
                    renderFilesPage();
                    return;
                }
                if (op.clipboardOfferId != null) {
                    boolean accepted = state.acceptFileOffer(op.clipboardOfferId, true, uri);
                    if (!accepted && !disposed) {
                        String error = state.lastError();
                        uploadStatus = error == null || error.isEmpty()
                                ? clipboardDownloadDeniedMessage() : error;
                        renderFilesPage();
                    }
                }
                break;
        }
    }

    private void stageAndPrepareUpload(@NonNull WorkHostState.AttachmentIdentity identity,
                                       long shareId, @Nullable Long parentDirId,
                                       @NonNull Uri uri) {
        Context context = getContext();
        long selected = state.fileAccessRevision(true, false);
        WorkFileStore.stageUpload(context, uri, WorkFileStore.ioExecutor(),
                WorkSubViews::runOnUi, new WorkFileStore.UploadCallback() {
                    @Override public void onStaged(@NonNull WorkFileStore.StagedUpload upload) {
                        if (disposed || !state.matchesAttachment(identity)) {
                            WorkFileStore.deleteQuietly(new java.io.File(upload.path));
                            return;
                        }
                        if (!state.canWriteFiles() || !writableShare(shareId)
                                || selected != state.fileAccessRevision(true, false)) {
                            WorkFileStore.deleteQuietly(new java.io.File(upload.path));
                            if (!disposed) {
                                uploadStatus = state.canWriteFiles()
                                        ? context.getString(R.string.ws_files_state_cancelled)
                                        : filesWriteDeniedMessage();
                                renderFilesPage();
                            }
                            return;
                        }
                        uploadStatus = getContext().getString(R.string.ws_files_preparing,
                                upload.name);
                        renderFilesPage();
                        state.prepareUpload(shareId, parentDirId, upload.name, upload.size,
                                upload.sha256, upload.path, identity);
                    }

                    @Override public void onFailed(@NonNull String message) {
                        if (disposed || !state.matchesAttachment(identity)) return;
                        uploadStatus = state.canWriteFiles() ? message
                                : filesWriteDeniedMessage();
                        renderFilesPage();
                    }
                });
    }

    private void stageAndSendClipboardUpload(@NonNull WorkHostState.AttachmentIdentity identity,
                                             @NonNull Uri uri) {
        Context context = getContext();
        long selected = state.fileAccessRevision(true, true);
        WorkFileStore.stageUpload(context, uri, WorkFileStore.ioExecutor(),
                WorkSubViews::runOnUi, new WorkFileStore.UploadCallback() {
                    @Override public void onStaged(@NonNull WorkFileStore.StagedUpload upload) {
                        if (disposed || !state.matchesAttachment(identity)) {
                            WorkFileStore.deleteQuietly(new java.io.File(upload.path));
                            return;
                        }
                        if (!state.canSendClipboardFiles()
                                || selected != state.fileAccessRevision(true, true)) {
                            WorkFileStore.deleteQuietly(new java.io.File(upload.path));
                            if (!disposed) {
                                uploadStatus = state.canSendClipboardFiles()
                                        ? context.getString(R.string.ws_files_state_cancelled)
                                        : clipboardUploadDeniedMessage();
                                renderFilesPage();
                            }
                            return;
                        }
                        uploadStatus = getContext().getString(R.string.ws_files_preparing,
                                upload.name);
                        renderFilesPage();
                        boolean started = state.sendClipboardFile(upload.name, upload.size,
                                upload.sha256, upload.path, identity);
                        if (!started && !disposed) {
                            String error = state.lastError();
                            uploadStatus = error == null || error.isEmpty()
                                    ? getContext().getString(
                                            R.string.ws_err_clipboard_file_failed)
                                    : error;
                            renderFilesPage();
                        }
                    }

                    @Override public void onFailed(@NonNull String message) {
                        if (disposed || !state.matchesAttachment(identity)) return;
                        uploadStatus = state.canSendClipboardFiles() ? message
                                : clipboardUploadDeniedMessage();
                        renderFilesPage();
                    }
                });
    }

    private void completeSafDownload(@NonNull WorkHostState.AttachmentIdentity identity,
                                     long shareId,
                                     @Nullable NativeWorkstation.FileEntrySummary carriedEntry,
                                     @NonNull Uri uri) {
        NativeWorkstation.FileEntrySummary entry = carriedEntry;
        if (entry == null && pendingDownloadEntry != null && pendingDownloadShare == shareId) {
            entry = pendingDownloadEntry;
        }
        clearPendingDownloadSelection();
        if (entry == null || !state.matchesAttachment(identity)) return;
        if (!state.canReadFiles()) {
            uploadStatus = filesReadDeniedMessage();
            renderFilesPage();
            return;
        }
        state.downloadEntry(shareId, entry, uri, identity);
    }

    private void onUploadPicked(@Nullable Uri uri) {
        if (uri == null) return;
        WorkHostState.AttachmentIdentity identity = state.currentAttachmentIdentity();
        Long share = state.currentShareId();
        if (identity == null || share == null) return;
        if (!state.canWriteFiles() || !writableShare(share)) {
            uploadStatus = filesWriteDeniedMessage();
            renderFilesPage();
            return;
        }
        Long parent = state.browseTrail().isEmpty() ? null
                : state.browseTrail().get(state.browseTrail().size() - 1).directoryEntryId;
        stageAndPrepareUpload(identity, share, parent, uri);
    }

    private void onDownloadCreated(@Nullable Uri uri) {
        NativeWorkstation.FileEntrySummary entry = pendingDownloadEntry;
        long share = pendingDownloadShare;
        WorkHostState.AttachmentIdentity identity = pendingDownloadIdentity;
        clearPendingDownloadSelection();
        if (uri == null || entry == null) return;
        if (identity != null && !state.matchesAttachment(identity)) return;
        if (!state.canReadFiles()) {
            uploadStatus = filesReadDeniedMessage();
            renderFilesPage();
            return;
        }
        state.downloadEntry(share, entry, uri, identity);
    }

    /** Test/preview entry point mirroring the SAF download destination callback. */
    void completeDownloadPicker(@Nullable Uri uri) {
        onDownloadCreated(uri);
    }

    /** Test/preview entry point mirroring the SAF upload picker callback. */
    void pickUpload(@Nullable Uri uri) {
        onUploadPicked(uri);
    }

    /** Selects the security-key bridge whose RP ID confirmation banner this view shows. */
    public void setWebAuthnBridge(@Nullable WorkWebAuthnBridge bridge) {
        bindWebAuthnBridge(bridge);
        renderWebAuthnBanner();
    }

    private void bindWebAuthnBridge(@Nullable WorkWebAuthnBridge bridge) {
        if (boundWebAuthnBridge == bridge) return;
        if (boundWebAuthnBridge != null) {
            boundWebAuthnBridge.removeListener(webAuthnListener);
        }
        boundWebAuthnBridge = bridge;
        if (boundWebAuthnBridge != null && listening) {
            boundWebAuthnBridge.addListener(webAuthnListener);
        }
    }

    private void renderWebAuthnBanner() {
        Context context = getContext();
        WorkWebAuthnBridge bridge = boundWebAuthnBridge;
        WorkWebAuthnBridge.Prompt prompt = bridge == null ? null : bridge.prompt();
        if (prompt == null) {
            webAuthnBanner.setVisibility(GONE);
            return;
        }
        String pcLabel = WorkWebAuthnBridge.DEFAULT_PC_NAME.equals(prompt.pcName)
                ? context.getString(R.string.ws_webauthn_default_pc_name)
                : prompt.pcName;
        webAuthnMessage.setText(context.getString(
                R.string.ws_webauthn_prompt_message, pcLabel, prompt.rpId));
        webAuthnDetail.setText(context.getString(prompt.awaitingApproval
                ? R.string.ws_webauthn_detail_confirm
                : R.string.ws_webauthn_detail_in_flight));
        webAuthnApproveButton.setVisibility(prompt.awaitingApproval ? VISIBLE : GONE);
        webAuthnCancelButton.setVisibility(VISIBLE);
        webAuthnBanner.setVisibility(VISIBLE);
    }

    private void listen() {
        if (listening || disposed) return;
        state.addListener(stateListener);
        bindWebAuthnBridge(boundWebAuthnBridge != null
                ? boundWebAuthnBridge : state.webAuthnBridge());
        if (boundWebAuthnBridge != null) {
            boundWebAuthnBridge.addListener(webAuthnListener);
        }
        listening = true;
    }

    private void unlisten() {
        if (!listening) return;
        state.removeListener(stateListener);
        if (boundWebAuthnBridge != null) {
            boundWebAuthnBridge.removeListener(webAuthnListener);
        }
        listening = false;
    }

    @Override
    protected void onAttachedToWindow() {
        super.onAttachedToWindow();
        reattachExistingPicker();
        listen();
        if (!disposed) render();
    }

    @Override
    protected void onDetachedFromWindow() {
        unlisten();
        super.onDetachedFromWindow();
    }

    @Override
    public void onWindowFocusChanged(boolean hasWindowFocus) {
        super.onWindowFocusChanged(hasWindowFocus);
        if (hasWindowFocus && !disposed) {
            renderDevicesPage();
        }
    }

    private MaterialSwitch addSwitchRow(LinearLayout parent, String labelText) {
        LinearLayout row = WorkStyle.row(getContext());
        TextView label = WorkStyle.text(getContext(), labelText);
        row.addView(label, new LinearLayout.LayoutParams(
                0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        MaterialSwitch toggle = new MaterialSwitch(getContext());
        toggle.setContentDescription(labelText);
        toggle.setSaveEnabled(false);
        row.addView(toggle);
        WorkStyle.addWithTopMargin(parent, row, 6);
        return toggle;
    }

    private static String tabLabel(@NonNull Context context, @NonNull String tab) {
        switch (tab) {
            case TAB_OVERVIEW: return context.getString(R.string.ws_tab_overview);
            case TAB_APPLICATIONS: return context.getString(R.string.ws_tab_applications);
            case TAB_DISPLAYS: return context.getString(R.string.ws_tab_displays);
            case TAB_DEVICES: return context.getString(R.string.ws_tab_devices);
            case TAB_FILES: return context.getString(R.string.ws_tab_files);
            case TAB_PERFORMANCE: return context.getString(R.string.ws_tab_performance);
            default: return tab;
        }
    }

    private static String qualityModeLabel(@NonNull Context context,
                                           @NonNull WorkHostState.QualityMode mode) {
        switch (mode) {
            case TEXT_FULL_CHROMA: return context.getString(R.string.ws_quality_text_full_chroma);
            case DRAWING_3D: return context.getString(R.string.ws_quality_drawing_3d);
            case VIDEO: return context.getString(R.string.ws_quality_video);
            case CREATIVE_COLOR: return context.getString(R.string.ws_quality_creative_color);
            case LOSSLESS_DESKTOP: return context.getString(R.string.ws_quality_lossless_desktop);
            default: return mode.label;
        }
    }

    private static String resourceProfileLabel(@NonNull Context context,
                                               @NonNull WorkHostState.ResourceProfile profile) {
        switch (profile) {
            case BALANCED: return context.getString(R.string.ws_profile_balanced);
            case PROTECT_LOCAL_GAMING:
                return context.getString(R.string.ws_profile_protect_local_gaming);
            case WORKSTATION_PRIORITY:
                return context.getString(R.string.ws_profile_workstation_priority);
            case CUSTOM: return context.getString(R.string.ws_profile_custom);
            default: return profile.label;
        }
    }

    private static String peripheralLabel(@NonNull Context context, String cls) {
        switch (cls) {
            case "playback": return context.getString(R.string.ws_peripheral_playback);
            case "microphone": return context.getString(R.string.ws_peripheral_microphone);
            case "webcam": return context.getString(R.string.ws_peripheral_webcam);
            case "printer": return context.getString(R.string.ws_peripheral_printer);
            case "usb": return context.getString(R.string.ws_peripheral_usb);
            case "tablet": return context.getString(R.string.ws_peripheral_tablet);
            case "security_key": return context.getString(R.string.ws_peripheral_security_key);
            default: return cls;
        }
    }

    private static String localizedDirection(@NonNull Context context, @Nullable String direction) {
        if (direction == null) return context.getString(R.string.ws_files_direction_incoming);
        switch (direction.toLowerCase(Locale.ROOT)) {
            case "download": return context.getString(R.string.ws_files_direction_download);
            case "upload": return context.getString(R.string.ws_files_direction_upload);
            case "incoming": return context.getString(R.string.ws_files_direction_incoming);
            case "outgoing": return context.getString(R.string.ws_files_direction_outgoing);
            default: return direction;
        }
    }

    private static String localizedTransferState(@NonNull Context context, @Nullable String state) {
        if (state == null) return context.getString(R.string.ws_files_state_active);
        switch (state.toLowerCase(Locale.ROOT)) {
            case "negotiating": return context.getString(R.string.ws_files_state_negotiating);
            case "active": return context.getString(R.string.ws_files_state_active);
            case "uploading": return context.getString(R.string.ws_files_state_uploading);
            case "downloading": return context.getString(R.string.ws_files_state_downloading);
            case "finishing": return context.getString(R.string.ws_files_state_finishing);
            case "resumable": return context.getString(R.string.ws_files_state_resumable);
            case "done":
            case "completed": return context.getString(R.string.ws_files_state_done);
            case "failed": return context.getString(R.string.ws_files_state_failed);
            case "cancelled":
            case "canceled": return context.getString(R.string.ws_files_state_cancelled);
            default: return state;
        }
    }

    private static String localizedMountAccess(@NonNull Context context, @Nullable String access) {
        if (access == null) return context.getString(R.string.ws_files_read_only);
        switch (access.toLowerCase(Locale.ROOT)) {
            case "read":
            case "read_only":
            case "read-only":
                return context.getString(R.string.ws_files_read_only);
            case "write":
            case "read_write":
            case "read/write":
                return context.getString(R.string.ws_files_read_write);
            default:
                return access;
        }
    }

    /** Removes the state listener; call before discarding this view. */
    public void dispose() {
        disposed = true;
        unlisten();
        if (filePicker != null) {
            try {
                filePicker.setListener(null);
            } catch (RuntimeException ignored) {
            }
            filePicker = null;
        }
        if (boundWebAuthnBridge != null) {
            boundWebAuthnBridge.removeListener(webAuthnListener);
        }
        dismissExternalPresentation();
    }

    /** Selects one of the six Work tabs by its visible label. */
    public void selectTab(String label) {
        if (label == null || !tabButtons.containsKey(label)) return;
        selectedTab = label;
        render();
    }

    public String selectedTab() {
        return selectedTab;
    }

    @Nullable
    public MaterialButton tabButton(String label) {
        return tabButtons.get(label);
    }

    /** Re-renders every tab from the current WorkHostState without contacting the host. */
    public void render() {
        Context context = getContext();
        for (Map.Entry<String, MaterialButton> entry : tabButtons.entrySet()) {
            entry.getValue().setSelected(entry.getKey().equals(selectedTab));
        }
        boolean overview = TAB_OVERVIEW.equals(selectedTab);
        overviewView.setVisibility(overview ? View.VISIBLE : View.GONE);
        appsPage.setVisibility(TAB_APPLICATIONS.equals(selectedTab) ? View.VISIBLE : View.GONE);
        displaysPage.setVisibility(TAB_DISPLAYS.equals(selectedTab) ? View.VISIBLE : View.GONE);
        devicesPage.setVisibility(TAB_DEVICES.equals(selectedTab) ? View.VISIBLE : View.GONE);
        filesPage.setVisibility(TAB_FILES.equals(selectedTab) ? View.VISIBLE : View.GONE);
        performancePage.setVisibility(TAB_PERFORMANCE.equals(selectedTab) ? View.VISIBLE : View.GONE);

        overviewView.render();
        renderAppsPage();
        renderDisplaysPage();
        renderDevicesPage();
        renderWebAuthnBanner();
        renderFilesPage();
        renderPerformancePage();
        requestLayout();
    }

    // ------------------------------------------------------------------
    // Applications
    // ------------------------------------------------------------------

    private void renderAppsPage() {
        Context context = getContext();
        boolean desktop = state.presentationKind() == WorkHostState.PresentationKind.FULL_DESKTOP;
        boolean canDesktop = state.supportsDesktopPresentation()
                && state.grants().control && state.hasAttachment();
        appsPresentationButton.setSelected(!desktop);
        fullDesktopButton.setSelected(desktop);
        fullDesktopButton.setEnabled(canDesktop);
        fullDesktopButton.setAlpha(canDesktop ? 1f : 0.5f);
        if (!state.supportsDesktopPresentation()) {
            presentationHint.setText(context.getString(R.string.ws_presentation_unavailable));
        } else if (!state.grants().control) {
            presentationHint.setText(context.getString(R.string.ws_presentation_controller_only));
        } else if (state.isSharing() && state.audienceCount() > 0) {
            int audience = state.audienceCount();
            presentationHint.setText(context.getResources().getQuantityString(
                    R.plurals.ws_presentation_viewers_hint, audience, audience));
        } else {
            presentationHint.setText(context.getString(R.string.ws_presentation_hint));
        }
        appsSummary.setText(context.getString(R.string.ws_apps_summary_count, state.appCount())
                + (state.supportsMultiApp()
                        ? " " + context.getString(R.string.ws_apps_multi_app_suffix).trim() : ""));
        renderAppsList();
        renderTaskManager();
        renderTerminal();
    }

    private void renderAppsList() {
        Context context = getContext();
        appsList.removeAllViews();
        String query = appSearch.getText() == null ? "" : appSearch.getText().toString().trim().toLowerCase(Locale.ROOT);
        List<WorkHostState.App> ordered = new ArrayList<>();
        for (WorkHostState.App app : state.apps()) {
            if (state.isPinned(app.appId)) ordered.add(0, app);
            else ordered.add(app);
        }
        int shown = 0;
        for (WorkHostState.App app : ordered) {
            String appLabel = context.getString(R.string.ws_apps_item_id, app.appId);
            String stateLabel = localizedAppState(context, app.state);
            String presLabel = app.presentation == null ? ""
                    : context.getString(R.string.ws_apps_item_presentation, app.presentation);
            String haystack = (appLabel + " app " + app.appId + " " + app.state + " " + stateLabel
                    + (app.presentation == null ? ""
                            : " " + presLabel + " presentation " + app.presentation))
                    .toLowerCase(Locale.ROOT);
            if (!query.isEmpty() && !haystack.contains(query)) continue;
            shown++;
            LinearLayout card = WorkStyle.card(context);
            String title = appLabel + " · " + stateLabel
                    + (app.presentation == null ? "" : " · " + presLabel)
                    + (state.isPinned(app.appId)
                            ? " · " + context.getString(R.string.ws_apps_pinned) : "");
            card.addView(WorkStyle.text(context, title));
            LinearLayout actions = WorkStyle.row(context);
            MaterialButton pin = WorkStyle.smallButton(context,
                    context.getString(state.isPinned(app.appId)
                            ? R.string.ws_apps_unpin : R.string.ws_apps_pin), false);
            pin.setOnClickListener(v -> {
                state.togglePinned(app.appId);
                renderAppsList();
            });
            actions.addView(pin);
            MaterialButton launch = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_apps_launch), true);
            launch.setOnClickListener(v -> state.launchApp(app.appId));
            addAction(actions, launch);
            if (WorkFreeformLauncher.isSupported(context)) {
                MaterialButton window = WorkStyle.smallButton(context,
                        context.getString(R.string.ws_apps_open_in_window), false);
                window.setOnClickListener(v -> {
                    if (!WorkFreeformLauncher.launch(context, app.appId, null)) {
                        state.launchApp(app.appId);
                    }
                });
                addAction(actions, window);
            }
            MaterialButton close = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_apps_close_window), false);
            close.setOnClickListener(v -> state.closeAppWindow(app.appId));
            addAction(actions, close);
            final long targetPresentation = app.presentation != null && app.presentation == 1L ? 2L : 1L;
            MaterialButton transfer = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_apps_transfer), false);
            transfer.setOnClickListener(v -> WorkLifecycleDialogs.confirmTransfer(context, app.appId,
                    targetPresentation, () -> state.transferApp(app.appId, targetPresentation)));
            addAction(actions, transfer);
            WorkStyle.addWithTopMargin(card, actions, 6);
            WorkStyle.addWithTopMargin(appsList, card, 6);
        }
        if (state.apps().isEmpty()) {
            appsList.addView(WorkStyle.supporting(context,
                    context.getString(R.string.ws_apps_none_loaded)));
        } else if (shown == 0) {
            appsList.addView(WorkStyle.supporting(context,
                    context.getString(R.string.ws_apps_no_match)));
        }
    }

    private static void addAction(ViewGroup row, View action) {
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        params.setMarginStart(WorkStyle.dp(row.getContext(), 6));
        row.addView(action, params);
    }

    private void renderTaskManager() {
        Context context = getContext();
        taskManagerList.removeAllViews();
        if (state.processes().isEmpty()) {
            taskManagerList.addView(WorkStyle.supporting(context,
                    context.getString(R.string.ws_task_manager_empty)));
            return;
        }
        for (WorkHostState.Process process : state.processes()) {
            LinearLayout row = WorkStyle.card(context);
            row.addView(WorkStyle.text(context, context.getString(
                    R.string.ws_task_manager_process_row,
                    process.pid, process.createdUnixMs, process.kind)));
            MaterialButton terminate = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_task_manager_end_process), false);
            terminate.setOnClickListener(v ->
                    state.terminateProcess(process.pid, process.createdUnixMs));
            WorkStyle.addWithTopMargin(row, terminate, 6);
            WorkStyle.addWithTopMargin(taskManagerList, row, 6);
        }
    }

    private void renderTerminal() {
        Context context = getContext();
        terminalSection.removeAllViews();
        if (!state.grants().terminal) {
            terminalSection.addView(WorkStyle.supporting(context,
                    context.getString(R.string.ws_terminal_grant_required)));
            return;
        }
        MaterialButton open = WorkStyle.smallButton(context,
                context.getString(R.string.ws_terminal_open), true);
        open.setOnClickListener(v -> state.openTerminal());
        terminalSection.addView(open);
        if (state.terminal() != null) {
            terminalSection.addView(WorkStyle.supporting(context, context.getString(
                    R.string.ws_terminal_running,
                    state.terminal().appId, state.terminal().sinceUnixMs)));
        }
    }

    // ------------------------------------------------------------------
    // Displays
    // ------------------------------------------------------------------

    private void renderDisplaysPage() {
        if (displayDraftRevision != state.displaysRevision()
                || !sameDisplays(displaySource, state.displays())) {
            displaySource = new ArrayList<>(state.displays());
            displayDraft = new ArrayList<>(state.displays());
            displayDraftRevision = state.displaysRevision();
        }
        renderDisplaysList();
        renderExternalDisplay();
    }

    private static boolean sameDisplays(List<WorkHostState.Display> a,
                                        List<WorkHostState.Display> b) {
        if (a.size() != b.size()) return false;
        for (int i = 0; i < a.size(); i++) {
            WorkHostState.Display x = a.get(i);
            WorkHostState.Display y = b.get(i);
            if (x.id != y.id || x.x != y.x || x.y != y.y || x.width != y.width
                    || x.height != y.height || x.scalePct != y.scalePct
                    || !x.orientation.equals(y.orientation) || x.primary != y.primary) return false;
        }
        return true;
    }

    private void renderDisplaysList() {
        Context context = getContext();
        displaysList.removeAllViews();
        if (displayDraft.isEmpty()) {
            displaysList.addView(WorkStyle.supporting(context,
                    context.getString(R.string.ws_displays_none_loaded)));
            return;
        }
        for (int i = 0; i < displayDraft.size(); i++) {
            final int index = i;
            WorkHostState.Display display = displayDraft.get(i);
            LinearLayout card = WorkStyle.card(context);
            card.addView(WorkStyle.text(context, context.getString(
                    display.primary ? R.string.ws_displays_item_primary : R.string.ws_displays_item_title,
                    display.id)));
            card.addView(WorkStyle.supporting(context, context.getString(
                    R.string.ws_displays_item_details,
                    display.width, display.height, display.x, display.y,
                    display.scalePct, localizedOrientation(context, display.orientation))));
            LinearLayout actions = WorkStyle.row(context);
            MaterialButton down = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_displays_scale_down), false);
            down.setOnClickListener(v -> {
                WorkHostState.Display current = displayDraft.get(index);
                displayDraft.set(index, current.withScale(current.scalePct - 25));
                renderDisplaysList();
            });
            actions.addView(down);
            MaterialButton up = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_displays_scale_up), false);
            up.setOnClickListener(v -> {
                WorkHostState.Display current = displayDraft.get(index);
                displayDraft.set(index, current.withScale(current.scalePct + 25));
                renderDisplaysList();
            });
            addAction(actions, up);
            MaterialButton rotate = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_displays_rotate), false);
            rotate.setOnClickListener(v -> {
                displayDraft.set(index, displayDraft.get(index).rotated());
                renderDisplaysList();
            });
            addAction(actions, rotate);
            WorkStyle.addWithTopMargin(card, actions, 6);
            WorkStyle.addWithTopMargin(displaysList, card, 6);
        }
        MaterialButton apply = WorkStyle.button(context,
                context.getString(R.string.ws_displays_apply), true);
        apply.setOnClickListener(v -> state.applyDisplays(new ArrayList<>(displayDraft)));
        WorkStyle.addWithTopMargin(displaysList, apply, 8);
    }

    private void matchClientDisplay() {
        DisplayMetrics metrics = getContext().getResources().getDisplayMetrics();
        int width = Math.max(1, metrics.widthPixels);
        int height = Math.max(1, metrics.heightPixels);
        int refreshMillihz = 60000;
        DisplayManager manager = (DisplayManager) getContext().getSystemService(Context.DISPLAY_SERVICE);
        if (manager != null) {
            Display display = manager.getDisplay(Display.DEFAULT_DISPLAY);
            if (display != null) {
                float refresh = display.getRefreshRate();
                if (refresh > 0.5f && refresh < 1000f) refreshMillihz = Math.round(refresh * 1000f);
            }
        }
        state.matchClientDisplay(width, height, refreshMillihz, false);
    }

    private void renderExternalDisplay() {
        List<Display> externals = externalDisplays();
        Context context = getContext();
        if (externals.isEmpty()) {
            externalDisplayView.setText(context.getString(R.string.ws_displays_no_external));
            externalDisplayButton.setEnabled(false);
        } else {
            Display display = externals.get(0);
            DisplayMetrics metrics = new DisplayMetrics();
            display.getMetrics(metrics);
            externalDisplayView.setText(context.getString(R.string.ws_displays_external_format,
                    display.getName(), metrics.widthPixels, metrics.heightPixels));
            externalDisplayButton.setEnabled(true);
        }
    }

    private List<Display> externalDisplays() {
        List<Display> result = new ArrayList<>();
        DisplayManager manager = (DisplayManager) getContext().getSystemService(Context.DISPLAY_SERVICE);
        if (manager == null) return result;
        Display[] displays = manager.getDisplays(DisplayManager.DISPLAY_CATEGORY_PRESENTATION);
        for (Display display : displays) {
            if (display != null && display.getDisplayId() != Display.DEFAULT_DISPLAY) result.add(display);
        }
        return result;
    }

    public int externalDisplayCount() {
        return externalDisplays().size();
    }

    private void mapToExternalDisplay() {
        List<Display> externals = externalDisplays();
        if (externals.isEmpty()) return;
        dismissExternalPresentation();
        try {
            Presentation presentation = new Presentation(getContext(), externals.get(0));
            TextView text = new TextView(presentation.getContext());
            text.setText(getContext().getString(R.string.ws_displays_external_mapped));
            text.setGravity(Gravity.CENTER);
            presentation.setContentView(text);
            presentation.show();
            externalPresentation = presentation;
        } catch (RuntimeException ignored) {
            // Some contexts cannot host a Presentation (for example a non-visual wrapper).
        }
    }

    private void dismissExternalPresentation() {
        if (externalPresentation != null) {
            try {
                externalPresentation.dismiss();
            } catch (RuntimeException ignored) {
            }
            externalPresentation = null;
        }
    }

    // ------------------------------------------------------------------
    // Devices
    // ------------------------------------------------------------------

    private void renderDevicesPage() {
        Context context = getContext();
        renderingDevices = true;
        try {
            for (String cls : PERIPHERAL_CLASSES) {
                MaterialSwitch toggle = peripheralSwitches.get(cls);
                if (toggle == null) continue;
                boolean granted = state.grants().hasPeripheral(cls);
                if ("security_key".equals(cls)) granted = granted && state.supportsSecurityKeys();
                if ("microphone".equals(cls)) granted = granted && state.supportsMicrophone();
                if ("tablet".equals(cls)) granted = granted && state.supportsPenInput();
                toggle.setOnCheckedChangeListener(null);
                toggle.setEnabled(granted);
                boolean checkedState = granted && state.isPeripheralClassEnabled(cls);
                if ("microphone".equals(cls) && !WorkMicrophoneCapture.hasPermission(getContext())) {
                    checkedState = false;
                }
                toggle.setChecked(checkedState);
                toggle.setAlpha(granted ? 1f : 0.5f);
                toggle.setOnCheckedChangeListener((button, checked) -> {
                    if (renderingDevices) return;
                    if ("microphone".equals(cls) && checked
                            && !WorkMicrophoneCapture.hasPermission(getContext())) {
                        microphonePermissionDenied = false;
                        renderingDevices = true;
                        try {
                            button.setChecked(false);
                        } finally {
                            renderingDevices = false;
                        }
                        Activity activity = findActivity(getContext());
                        if (activity != null) {
                            ActivityCompat.requestPermissions(activity,
                                    new String[]{Manifest.permission.RECORD_AUDIO},
                                    REQUEST_MICROPHONE_PERMISSION);
                        } else {
                            microphonePermissionDenied = true;
                            microphoneHint.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
                            Toast.makeText(getContext(),
                                    getContext().getString(R.string.ws_microphone_permission),
                                    Toast.LENGTH_SHORT).show();
                        }
                        renderDevicesPage();
                        return;
                    }
                    if ("microphone".equals(cls)) {
                        microphonePermissionDenied = false;
                    }
                    state.setPeripheralClassEnabled(cls, checked);
                });
            }
            if (!state.supportsMicrophone()) {
                microphonePermissionDenied = false;
                microphoneHint.setText(context.getString(R.string.ws_microphone_unavailable));
            } else if (state.grants().hasPeripheral("microphone")) {
                if (WorkMicrophoneCapture.hasPermission(getContext())) {
                    microphonePermissionDenied = false;
                    microphoneHint.setText(context.getString(R.string.ws_microphone_ready));
                } else {
                    microphoneHint.setText(context.getString(microphonePermissionDenied
                            ? R.string.mic_permission_denied
                            : R.string.ws_microphone_permission));
                }
            } else {
                microphonePermissionDenied = false;
                microphoneHint.setText(context.getString(R.string.ws_microphone_not_granted));
            }
            microphoneHint.setVisibility(View.VISIBLE);

            configureGrantSwitch(clipboardReadSwitch, state.grants().clipboardRead,
                    state.clipboardReadEnabled(), state::setClipboardReadEnabled);
            configureGrantSwitch(clipboardWriteSwitch, state.grants().clipboardWrite,
                    state.clipboardWriteEnabled(), state::setClipboardWriteEnabled);
            configureGrantSwitch(notificationsSwitch, state.grants().notifications,
                    state.notificationsEnabled(), state::setNotificationsEnabled);
        } finally {
            renderingDevices = false;
        }
    }

    /** Handles runtime permission results for Work controls (microphone capture). */
    public boolean onRequestPermissionsResult(int requestCode, @Nullable String[] permissions,
                                              @Nullable int[] grantResults) {
        if (requestCode != REQUEST_MICROPHONE_PERMISSION || disposed) return false;
        boolean granted = false;
        if (permissions != null && grantResults != null) {
            for (int i = 0; i < permissions.length && i < grantResults.length; i++) {
                if (Manifest.permission.RECORD_AUDIO.equals(permissions[i])) {
                    granted = grantResults[i] == PackageManager.PERMISSION_GRANTED;
                    break;
                }
            }
        }
        if (granted) {
            microphonePermissionDenied = false;
            if (state.supportsMicrophone() && state.grants().hasPeripheral("microphone")) {
                state.setPeripheralClassEnabled("microphone", true);
            }
        } else {
            microphonePermissionDenied = true;
            if (state.grants().hasPeripheral("microphone")
                    && state.isPeripheralClassEnabled("microphone")) {
                state.setPeripheralClassEnabled("microphone", false);
            }
            Activity activity = findActivity(getContext());
            boolean permanentlyDenied = activity != null
                    && !ActivityCompat.shouldShowRequestPermissionRationale(
                            activity, Manifest.permission.RECORD_AUDIO);
            microphoneHint.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
            Toast.makeText(getContext(),
                    getContext().getString(permanentlyDenied
                            ? R.string.mic_permission_denied
                            : R.string.ws_microphone_permission),
                    Toast.LENGTH_SHORT).show();
        }
        renderDevicesPage();
        return true;
    }

    @Nullable
    private static Activity findActivity(@Nullable Context context) {
        Context current = context;
        while (current instanceof ContextWrapper) {
            if (current instanceof Activity) return (Activity) current;
            Context base = ((ContextWrapper) current).getBaseContext();
            if (base == current) break;
            current = base;
        }
        return null;
    }

    private void configureGrantSwitch(MaterialSwitch toggle, boolean granted, boolean checked,
                                      java.util.function.Consumer<Boolean> setter) {
        toggle.setOnCheckedChangeListener(null);
        toggle.setEnabled(granted);
        toggle.setChecked(granted && checked);
        toggle.setAlpha(granted ? 1f : 0.5f);
        toggle.setOnCheckedChangeListener((button, isChecked) -> {
            if (!renderingDevices) setter.accept(isChecked);
        });
    }

    public MaterialSwitch peripheralSwitch(String cls) {
        return peripheralSwitches.get(cls);
    }

    public LinearLayout webAuthnBanner() { return webAuthnBanner; }
    public TextView webAuthnMessage() { return webAuthnMessage; }
    public TextView webAuthnDetail() { return webAuthnDetail; }
    public MaterialButton webAuthnApproveButton() { return webAuthnApproveButton; }
    public MaterialButton webAuthnCancelButton() { return webAuthnCancelButton; }
    public MaterialSwitch clipboardReadSwitch() { return clipboardReadSwitch; }
    public MaterialSwitch clipboardWriteSwitch() { return clipboardWriteSwitch; }
    public MaterialSwitch notificationsSwitch() { return notificationsSwitch; }

    // ------------------------------------------------------------------
    // Files
    // ------------------------------------------------------------------

    private MaterialButton uploadButton(long shareId, @Nullable Long parent) {
        Context context = getContext();
        WorkHostState.AttachmentIdentity owner = state.currentAttachmentIdentity();
        MaterialButton upload = WorkStyle.smallButton(context,
                context.getString(R.string.ws_files_upload), true);
        upload.setOnClickListener(v -> {
            if (owner == null || !state.matchesAttachment(owner)) return;
            if (!state.canWriteFiles() || !writableShare(shareId)) {
                uploadStatus = filesWriteDeniedMessage();
            } else {
                WorkFilePickerFragment picker = pickerFragment();
                if (picker != null) {
                    uploadStatus = null;
                    picker.pickUpload(owner, shareId, parent);
                    return;
                }
                uploadStatus = context.getString(R.string.ws_files_picker_unavailable);
            }
            renderFilesPage();
        });
        return upload;
    }

    private boolean writableShare(long shareId) {
        for (NativeWorkstation.ShareSummary share : state.shares()) {
            if (share.shareId == shareId) return !share.readOnly;
        }
        return false;
    }

    private void renderFilesPage() {
        Context context = getContext();
        WorkHostState.AttachmentIdentity owner = state.currentAttachmentIdentity();
        if (!java.util.Objects.equals(owner, filePageOwner)) {
            uploadStatus = null;
            filePageOwner = owner;
        }
        boolean liveControl = state.hasLiveControlAttachment();
        boolean canBrowse = state.canBrowseFiles();
        boolean canReadFiles = state.canReadFiles();
        boolean canWriteFiles = state.canWriteFiles();
        filesPage.removeAllViews();
        filesPage.addView(WorkStyle.sectionTitle(context,
                context.getString(R.string.ws_tab_files)));

        // Shared-folder browser (POST /workstation/files + RWBN kind 11 / kind 8).
        filesPage.addView(WorkStyle.sectionTitle(context,
                context.getString(R.string.ws_files_shared_folders)));
        WrapRow shareActions = new WrapRow(context);
        MaterialButton refreshShares = WorkStyle.smallButton(context,
                context.getString(R.string.ws_files_refresh_shares), false);
        refreshShares.setEnabled(canBrowse);
        refreshShares.setOnClickListener(v -> state.refreshShares());
        shareActions.addView(refreshShares);
        if (canReadFiles && state.currentShareId() != null) {
            MaterialButton up = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_files_up), false);
            up.setEnabled(canReadFiles && state.browseTrail().size() > 1);
            up.setOnClickListener(v -> state.navigateUp());
            addAction(shareActions, up);
            MaterialButton refreshFolder = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_files_refresh_folder), false);
            refreshFolder.setOnClickListener(v -> state.refreshDirectory());
            addAction(shareActions, refreshFolder);
        }
        WorkStyle.addWithTopMargin(filesPage, shareActions, 6);

        if (!canBrowse) {
            filesPage.addView(WorkStyle.supporting(context, filesBrowseDeniedMessage()));
        } else if (state.shares().isEmpty()) {
            filesPage.addView(WorkStyle.supporting(context,
                    context.getString(R.string.ws_files_no_shares)));
        } else {
            for (NativeWorkstation.ShareSummary share : state.shares()) {
                LinearLayout card = WorkStyle.card(context);
                boolean uploadOnly = !canReadFiles && canWriteFiles && !share.readOnly;
                int access = uploadOnly ? R.string.ws_files_direction_upload
                        : share.readOnly || !canWriteFiles
                        ? R.string.ws_files_read_only : R.string.ws_files_read_write;
                card.addView(WorkStyle.text(context, share.name + " · " + context.getString(access)));
                if (uploadOnly) {
                    // A write-only grant permits an explicit root upload without a listing.
                    WorkStyle.addWithTopMargin(card, uploadButton(share.shareId, null), 6);
                } else {
                    MaterialButton open = WorkStyle.smallButton(context,
                            context.getString(R.string.ws_files_open),
                            state.currentShareId() != null && state.currentShareId() == share.shareId);
                    open.setEnabled(liveControl && canReadFiles);
                    open.setAlpha(liveControl && canReadFiles ? 1f : 0.5f);
                    open.setOnClickListener(v -> state.openShare(share));
                    WorkStyle.addWithTopMargin(card, open, 6);
                }
                WorkStyle.addWithTopMargin(filesPage, card, 6);
            }
        }

        if (canReadFiles && state.currentShareId() != null) {
            StringBuilder trail = new StringBuilder();
            List<WorkHostState.BrowseCrumb> crumbs = state.browseTrail();
            for (int i = 0; i < crumbs.size(); i++) {
                if (i > 0) trail.append(" / ");
                trail.append(crumbs.get(i).name);
            }
            TextView path = WorkStyle.text(context, trail.toString());
            WorkStyle.addWithTopMargin(filesPage, path, 8);
            if (state.directoryEntries().isEmpty()) {
                filesPage.addView(WorkStyle.supporting(context,
                        context.getString(R.string.ws_files_empty)));
            } else {
                for (NativeWorkstation.FileEntrySummary entry : state.directoryEntries()) {
                    LinearLayout card = WorkStyle.card(context);
                    String label = entry.isDir
                            ? context.getString(R.string.ws_files_entry_folder, entry.name)
                            : context.getString(R.string.ws_files_entry_bytes, entry.name,
                                    entry.size);
                    card.addView(WorkStyle.text(context, label));
                    if (entry.isDir) {
                        MaterialButton open = WorkStyle.smallButton(context,
                                context.getString(R.string.ws_files_open), false);
                        open.setEnabled(liveControl && canReadFiles);
                        open.setAlpha(liveControl && canReadFiles ? 1f : 0.5f);
                        open.setOnClickListener(v -> state.openDirectory(entry));
                        WorkStyle.addWithTopMargin(card, open, 6);
                    } else {
                        boolean canDownload = state.supportsFilesDownload()
                                && canReadFiles;
                        MaterialButton download = WorkStyle.smallButton(context,
                                context.getString(R.string.ws_files_download), canDownload);
                        download.setEnabled(canDownload);
                        download.setAlpha(canDownload ? 1f : 0.5f);
                        download.setOnClickListener(v -> {
                            if (!state.canReadFiles()) {
                                uploadStatus = filesReadDeniedMessage();
                                renderFilesPage();
                                return;
                            }
                            WorkHostState.AttachmentIdentity identity =
                                    state.currentAttachmentIdentity();
                            long shareId = state.currentShareId() == null
                                    ? 0 : state.currentShareId();
                            if (identity == null || shareId == 0) return;
                            pendingDownloadEntry = entry;
                            pendingDownloadShare = shareId;
                            pendingDownloadIdentity = identity;
                            WorkFilePickerFragment picker = pickerFragment();
                            if (picker != null) {
                                picker.pickDownload(identity, shareId, entry, entry.name);
                            } else {
                                uploadStatus = context.getString(
                                        R.string.ws_files_picker_unavailable);
                                renderFilesPage();
                            }
                        });
                        WorkStyle.addWithTopMargin(card, download, 6);
                        if (!state.supportsFilesDownload()) {
                            card.addView(WorkStyle.supporting(context,
                                    context.getString(R.string.ws_files_no_downloads)));
                        }
                    }
                    WorkStyle.addWithTopMargin(filesPage, card, 6);
                }
            }
            if (state.nextDirectoryCursor() != null) {
                MaterialButton more = WorkStyle.smallButton(context,
                        context.getString(R.string.ws_files_load_more), false);
                more.setOnClickListener(v -> state.loadMoreDirectoryEntries());
                WorkStyle.addWithTopMargin(filesPage, more, 6);
            }
            if (!state.currentShareReadOnly() && canWriteFiles) {
                Long parent = crumbs.isEmpty() ? null : crumbs.get(crumbs.size() - 1).directoryEntryId;
                WorkStyle.addWithTopMargin(filesPage, uploadButton(state.currentShareId(), parent), 8);
            } else if (!state.currentShareReadOnly()) {
                filesPage.addView(WorkStyle.supporting(context, filesWriteDeniedMessage()));
            } else {
                filesPage.addView(WorkStyle.supporting(context,
                        context.getString(R.string.ws_files_read_only_hint)));
            }
        }
        if (uploadStatus != null && !uploadStatus.isEmpty()) {
            TextView notice = WorkStyle.supporting(context, uploadStatus);
            notice.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
            WorkStyle.addWithTopMargin(filesPage, notice, 6);
        }

        WorkStyle.addWithTopMargin(filesPage, WorkStyle.sectionTitle(context,
                context.getString(R.string.ws_files_offers_title)), 14);
        if (state.hasAttachment()) {
            boolean canClipUpload = state.canSendClipboardFiles();
            MaterialButton clipUpload = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_files_clipboard_upload), false);
            clipUpload.setEnabled(canClipUpload);
            clipUpload.setAlpha(canClipUpload ? 1f : 0.5f);
            clipUpload.setOnClickListener(v -> {
                if (!state.canSendClipboardFiles()) {
                    uploadStatus = clipboardUploadDeniedMessage();
                    renderFilesPage();
                    return;
                }
                WorkHostState.AttachmentIdentity identity = state.currentAttachmentIdentity();
                if (identity == null) return;
                WorkFilePickerFragment picker = pickerFragment();
                if (picker != null) {
                    picker.pickClipboardUpload(identity);
                } else {
                    uploadStatus = context.getString(R.string.ws_files_picker_unavailable);
                    renderFilesPage();
                }
            });
            WorkStyle.addWithTopMargin(filesPage, clipUpload, 6);
            if (!canClipUpload) {
                filesPage.addView(WorkStyle.supporting(context, clipboardUploadDeniedMessage()));
            }
        }
        if (state.fileOffers().isEmpty()) {
            filesPage.addView(WorkStyle.supporting(context,
                    context.getString(R.string.ws_files_no_offers)));
        } else {
            for (WorkHostState.FileOffer offer : state.fileOffers()) {
                LinearLayout card = WorkStyle.card(context);
                card.addView(WorkStyle.text(context, offer.name
                        + " · " + localizedDirection(context, offer.direction)
                        + " · " + context.getString(R.string.ws_files_size_bytes,
                                offer.sizeBytes)));
                if (offer.requiresConsent) {
                    card.addView(WorkStyle.supporting(context,
                            context.getString(R.string.ws_files_consent_entry_only)));
                }
                boolean canAcceptOffer = canAcceptOffer(offer);
                MaterialButton accept = WorkStyle.smallButton(context,
                        context.getString(R.string.ws_files_accept), true);
                accept.setEnabled(canAcceptOffer);
                accept.setAlpha(canAcceptOffer ? 1f : 0.5f);
                accept.setOnClickListener(v -> {
                    if (!canAcceptOffer(offer)) {
                        uploadStatus = offerDeniedMessage(offer);
                        renderFilesPage();
                        return;
                    }
                    WorkLifecycleDialogs.confirmFileTransfer(context,
                            offer.name, false, () -> {
                                if (!canAcceptOffer(offer)) {
                                    uploadStatus = offerDeniedMessage(offer);
                                    renderFilesPage();
                                    return;
                                }
                                if (offer.isWireBacked()) {
                                    WorkHostState.AttachmentIdentity identity =
                                            state.currentAttachmentIdentity();
                                    if (identity == null || !canAcceptOffer(offer)) {
                                        uploadStatus = offerDeniedMessage(offer);
                                        renderFilesPage();
                                        return;
                                    }
                                    WorkFilePickerFragment picker = pickerFragment();
                                    if (picker != null) {
                                        picker.pickClipboardDownload(identity, offer.id,
                                                offer.name);
                                    } else {
                                        uploadStatus = context.getString(
                                                R.string.ws_files_picker_unavailable);
                                        renderFilesPage();
                                    }
                                } else {
                                    boolean accepted = state.acceptFileOffer(offer.id, true);
                                    if (!accepted && !disposed) {
                                        String error = state.lastError();
                                        uploadStatus = error == null || error.isEmpty()
                                                ? offerDeniedMessage(offer) : error;
                                        renderFilesPage();
                                    }
                                }
                            });
                });
                MaterialButton decline = WorkStyle.smallButton(context,
                        context.getString(R.string.ws_files_decline), false);
                decline.setOnClickListener(v -> state.declineFileOffer(offer));
                WrapRow actions = new WrapRow(context);
                actions.addView(accept);
                addAction(actions, decline);
                WorkStyle.addWithTopMargin(card, actions, 6);
                if (!canAcceptOffer) {
                    card.addView(WorkStyle.supporting(context, offerDeniedMessage(offer)));
                }
                WorkStyle.addWithTopMargin(filesPage, card, 6);
            }
        }

        WorkStyle.addWithTopMargin(filesPage, WorkStyle.sectionTitle(context,
                context.getString(R.string.ws_files_mounts_title)), 12);
        if (state.mounts().isEmpty()) {
            filesPage.addView(WorkStyle.supporting(context, context.getString(
                    state.shares().isEmpty()
                            ? R.string.ws_files_no_mounts
                            : R.string.ws_files_no_extra_mounts)));
        } else {
            for (WorkHostState.MountSummary mount : state.mounts()) {
                LinearLayout card = WorkStyle.card(context);
                card.addView(WorkStyle.text(context, mount.name
                        + " · " + localizedMountAccess(context, mount.access)));
                card.addView(WorkStyle.supporting(context, mount.path));
                WorkStyle.addWithTopMargin(filesPage, card, 6);
            }
        }

        WorkStyle.addWithTopMargin(filesPage, WorkStyle.sectionTitle(context,
                context.getString(R.string.ws_files_transfers_title)), 12);
        if (state.transfers().isEmpty()) {
            filesPage.addView(WorkStyle.supporting(context,
                    context.getString(R.string.ws_files_no_transfers)));
        } else {
            for (WorkHostState.FileTransfer transfer : state.transfers()) {
                LinearLayout card = WorkStyle.card(context);
                card.addView(WorkStyle.text(context, transfer.name
                        + " · " + localizedTransferState(context, transfer.state)));
                card.addView(WorkStyle.supporting(context, context.getString(
                        R.string.ws_files_transfer_progress,
                        transfer.bytesDone, transfer.totalBytes)));
                WrapRow actions = new WrapRow(context);
                if (transfer.isResumable() && !transfer.isCancelled()) {
                    boolean canResume = state.canResumeTransfer(transfer);
                    MaterialButton resume = WorkStyle.smallButton(context,
                            context.getString(R.string.ws_files_resume), canResume);
                    resume.setEnabled(canResume);
                    resume.setAlpha(canResume ? 1f : 0.5f);
                    resume.setOnClickListener(v -> {
                        if (!state.canResumeTransfer(transfer)) {
                            uploadStatus = transferDeniedMessage(transfer);
                            renderFilesPage();
                            return;
                        }
                        WorkLifecycleDialogs.confirmFileTransfer(context,
                                transfer.name, true, () -> {
                                    if (!state.canResumeTransfer(transfer)) {
                                        uploadStatus = transferDeniedMessage(transfer);
                                        renderFilesPage();
                                        return;
                                    }
                                    boolean resumed = state.resumeTransfer(transfer.id, true);
                                    if (!resumed && !disposed) {
                                        String error = state.lastError();
                                        uploadStatus = error == null || error.isEmpty()
                                                ? transferDeniedMessage(transfer) : error;
                                        renderFilesPage();
                                    }
                                });
                    });
                    actions.addView(resume);
                    if (!canResume) {
                        card.addView(WorkStyle.supporting(context,
                                transferDeniedMessage(transfer)));
                    }
                }
                if (transfer.canCancel()) {
                    MaterialButton cancel = WorkStyle.smallButton(context,
                            context.getString(R.string.ws_dialog_cancel), false);
                    cancel.setOnClickListener(v -> {
                        if (state.transfers().contains(transfer)) state.cancelTransfer(transfer.id);
                    });
                    if (actions.getChildCount() > 0) addAction(actions, cancel);
                    else actions.addView(cancel);
                }
                if (actions.getChildCount() > 0) WorkStyle.addWithTopMargin(card, actions, 6);
                WorkStyle.addWithTopMargin(filesPage, card, 6);
            }
        }
    }

    // ------------------------------------------------------------------
    // Performance
    // ------------------------------------------------------------------

    private void renderPerformancePage() {
        Context context = getContext();
        performancePage.removeAllViews();
        performancePage.addView(WorkStyle.sectionTitle(context,
                context.getString(R.string.ws_tab_performance)));

        performancePage.addView(WorkStyle.sectionTitle(context,
                context.getString(R.string.ws_perf_image_quality)));
        LinearLayout qualityRow = WorkStyle.row(context);
        for (WorkHostState.QualityMode mode : WorkHostState.QualityMode.values()) {
            MaterialButton button = WorkStyle.smallButton(context,
                    qualityModeLabel(context, mode), false);
            button.setSelected(mode == state.qualityMode());
            button.setOnClickListener(v -> state.setQualityMode(mode));
            LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            params.setMarginEnd(WorkStyle.dp(context, 6));
            qualityRow.addView(button, params);
        }
        HorizontalScrollView qualityScroll = new HorizontalScrollView(context);
        qualityScroll.setHorizontalScrollBarEnabled(false);
        qualityScroll.setFocusable(false);
        qualityScroll.addView(qualityRow, new HorizontalScrollView.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        WorkStyle.addWithTopMargin(performancePage, qualityScroll, 4);
        TextView badge = WorkStyle.supporting(context,
                context.getString(R.string.ws_perf_lossless_badge));
        badge.setPadding(WorkStyle.dp(context, 10), WorkStyle.dp(context, 6),
                WorkStyle.dp(context, 10), WorkStyle.dp(context, 6));
        badge.setBackground(WorkStyle.rounded(context, WorkStyle.surfaceVariant(context),
                state.qualityMode() == WorkHostState.QualityMode.LOSSLESS_DESKTOP
                        ? WorkStyle.accent(context) : WorkStyle.separator(context), 8, 1));
        WorkStyle.addWithTopMargin(performancePage, badge, 6);

        WorkStyle.addWithTopMargin(performancePage,
                WorkStyle.sectionTitle(context,
                        context.getString(R.string.ws_perf_resource_profile)), 12);
        LinearLayout profileRow = WorkStyle.row(context);
        for (WorkHostState.ResourceProfile profile : WorkHostState.ResourceProfile.values()) {
            MaterialButton button = WorkStyle.smallButton(context,
                    resourceProfileLabel(context, profile), false);
            button.setSelected(profile == state.resourceProfile());
            button.setOnClickListener(v -> state.setResourceProfile(profile));
            LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            params.setMarginEnd(WorkStyle.dp(context, 6));
            profileRow.addView(button, params);
        }
        HorizontalScrollView profileScroll = new HorizontalScrollView(context);
        profileScroll.setHorizontalScrollBarEnabled(false);
        profileScroll.setFocusable(false);
        profileScroll.addView(profileRow, new HorizontalScrollView.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        WorkStyle.addWithTopMargin(performancePage, profileScroll, 4);

        if (state.resourceProfile() == WorkHostState.ResourceProfile.CUSTOM) {
            if (!customInitialized) {
                customCpu = state.customCpuLimitPercent();
                customBandwidth = state.customBandwidthLimitKbps();
                customFrameRate = state.customFrameRateLimitHz();
                customGpu = state.customGpuLimitPercent();
                customInitialized = true;
            }
            performancePage.addView(WorkStyle.supporting(context,
                    context.getString(R.string.ws_perf_custom_hint)));
            addCustomSlider(context, context.getString(R.string.ws_perf_cpu_limit),
                    5, 100, customCpu, "%", value -> customCpu = value);
            addCustomSlider(context, context.getString(R.string.ws_perf_bandwidth_limit),
                    1000, 100000, customBandwidth, " kbps", value -> customBandwidth = value);
            addCustomSlider(context, context.getString(R.string.ws_perf_framerate_limit),
                    15, 240, customFrameRate, " Hz", value -> customFrameRate = value);
            addCustomSlider(context, context.getString(R.string.ws_perf_gpu_limit),
                    5, 100, customGpu, "%", value -> customGpu = value);
            MaterialButton apply = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_perf_apply_custom), true);
            apply.setOnClickListener(v -> state.setCustomLimits(customCpu, customBandwidth,
                    customFrameRate, customGpu));
            WorkStyle.addWithTopMargin(performancePage, apply, 6);
        }

        WorkStyle.addWithTopMargin(performancePage,
                WorkStyle.sectionTitle(context,
                        context.getString(R.string.ws_perf_telemetry_title)), 12);
        WorkHostState.Telemetry telemetry = state.telemetry();
        if (telemetry == null) {
            performancePage.addView(WorkStyle.supporting(context,
                    context.getString(R.string.ws_perf_telemetry_empty)));
        } else {
            String hz = String.format(Locale.ROOT, "%.3f Hz", telemetry.videoRateMillihz / 1000.0);
            performancePage.addView(WorkStyle.text(context, context.getString(
                    R.string.ws_perf_telemetry_row,
                    hz, telemetry.bitrateKbps, telemetry.sampleAgeMs)));
        }
    }

    private interface IntSetter {
        void set(int value);
    }

    private void addCustomSlider(Context context, String label, int min, int max, int value,
                                 String unit, IntSetter setter) {
        LinearLayout card = WorkStyle.card(context);
        TextView labelView = WorkStyle.text(context, label + ": " + value + unit);
        card.addView(labelView);
        SeekBar seek = new SeekBar(context);
        seek.setMax(max - min);
        seek.setProgress(Math.max(0, Math.min(max - min, value - min)));
        seek.setContentDescription(label);
        seek.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override public void onProgressChanged(SeekBar bar, int progress, boolean fromUser) {
                int actual = min + progress;
                setter.set(actual);
                labelView.setText(label + ": " + actual + unit);
            }
            @Override public void onStartTrackingTouch(SeekBar bar) { }
            @Override public void onStopTrackingTouch(SeekBar bar) { }
        });
        WorkStyle.addWithTopMargin(card, seek, 4);
        WorkStyle.addWithTopMargin(performancePage, card, 6);
    }

    static String localizedAppState(@NonNull Context context, @Nullable String state) {
        if (state == null) return context.getString(R.string.ws_app_state_unknown);
        switch (state.toLowerCase(Locale.ROOT)) {
            case "running": return context.getString(R.string.ws_app_state_running);
            case "starting": return context.getString(R.string.ws_app_state_starting);
            case "preparing": return context.getString(R.string.ws_app_state_preparing);
            case "closed": return context.getString(R.string.ws_app_state_closed);
            case "stopped": return context.getString(R.string.ws_app_state_stopped);
            case "available": return context.getString(R.string.ws_app_state_available);
            case "ready": return context.getString(R.string.ws_app_state_ready);
            case "suspended": return context.getString(R.string.ws_app_state_suspended);
            case "uncertain": return context.getString(R.string.ws_app_state_uncertain);
            default: return context.getString(R.string.ws_app_state_unknown);
        }
    }

    static String localizedOrientation(@NonNull Context context, @Nullable String orientation) {
        if (orientation == null) return context.getString(R.string.ws_orientation_unknown);
        switch (orientation.toLowerCase(Locale.ROOT)) {
            case "landscape": return context.getString(R.string.ws_orientation_landscape);
            case "portrait": return context.getString(R.string.ws_orientation_portrait);
            case "landscape_flipped": return context.getString(R.string.ws_orientation_landscape_flipped);
            case "portrait_flipped": return context.getString(R.string.ws_orientation_portrait_flipped);
            default: return context.getString(R.string.ws_orientation_unknown);
        }
    }

    // ------------------------------------------------------------------
    // Accessors for tests and parent wiring
    // ------------------------------------------------------------------

    public WorkOverviewView overviewView() { return overviewView; }
    public LinearLayout appsPage() { return appsPage; }
    public LinearLayout displaysPage() { return displaysPage; }
    public LinearLayout devicesPage() { return devicesPage; }
    public LinearLayout filesPage() { return filesPage; }
    public LinearLayout performancePage() { return performancePage; }
    public EditText appSearch() { return appSearch; }
    public LinearLayout appsList() { return appsList; }
    public LinearLayout taskManagerList() { return taskManagerList; }
    public LinearLayout terminalSection() { return terminalSection; }
    public LinearLayout displaysList() { return displaysList; }
    public TextView externalDisplayView() { return externalDisplayView; }
    public MaterialButton externalDisplayButton() { return externalDisplayButton; }
    public List<WorkHostState.Display> displayDraft() { return displayDraft; }
    public LinearLayout tabRow() { return tabRow; }
}
