/**
 * Settings activity for password-encrypted full-client backups, pre-apply restore diff previews,
 * and Storage Access Framework (SAF) cloud-folder sync.
 *
 * 2026-12-21: Added document and paired PC transfer of named touch presets for Nightjar.
 * Adapted in workflow from Moonlight V+ (https://github.com/qiin2333/moonlight-vplus,
 * BACKUP_AND_MIGRATION_EN.md, GPL-3.0).
 */
package com.limelight.backup;

import android.app.Activity;
import android.app.Dialog;
import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.text.InputType;
import android.text.format.DateFormat;
import android.view.ViewGroup;
import android.widget.CheckBox;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

import com.google.android.material.button.MaterialButton;
import com.google.android.material.materialswitch.MaterialSwitch;
import com.limelight.LimeLog;
import com.limelight.R;
import com.limelight.binding.input.pad.PadNamedPresets;
import com.limelight.files.FileTransferEngine;
import com.limelight.nativeapi.JniNativeApiTransport;
import com.limelight.ui.NavigationDialogBuilder;
import com.limelight.ui.NightjarActivity;
import com.limelight.ui.StageView;
import com.limelight.ui.TopAppBar;
import com.limelight.utils.UiHelper;

import java.util.Arrays;
import java.util.Date;
import java.util.List;
import java.util.concurrent.Callable;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.RejectedExecutionException;

/**
 * Provides encrypted backup export, password-protected restore with a pre-apply diff preview,
 * and optional SAF folder backup sync using Nightjar's Obsidian Ruby UI.
 */
public class BackupSyncActivity extends NightjarActivity {
    private static final int REQ_EXPORT_FILE = 101;
    private static final int REQ_RESTORE_FILE = 102;
    private static final int REQ_PICK_FOLDER = 103;
    private static final int REQ_EXPORT_PRESETS = 104;
    private static final int REQ_IMPORT_PRESETS = 105;
    private static final int MAX_PREVIEW_KEYS = 8;
    private static final String PENDING_PRESET = "preset_document";

    private final ExecutorService ioExecutor = Executors.newSingleThreadExecutor();
    private ClientBackupManager manager;
    private PresetDocument pendingPresetExport;
    private PresetPcTransfer transfer;
    private int presetGeneration;
    private Dialog presetDialog;
    private ClientBackupManager.PreparedRestore pendingRestore;
    private boolean applyingPendingRestore;
    private TextView folderStatusText;
    private MaterialSwitch autoSyncSwitch;
    private MaterialButton syncNowButton;
    private MaterialButton restoreFolderButton;
    private MaterialButton clearFolderButton;
    private boolean updatingFolderUi;

    public static void open(Activity from) {
        from.startActivity(new Intent(from, BackupSyncActivity.class));
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        UiHelper.setLocale(this);
        super.onCreate(savedInstanceState);
        manager = new ClientBackupManager(this);
        if (savedInstanceState != null) {
            pendingPresetExport = PresetDocument.restore(this, savedInstanceState.getString(PENDING_PRESET));
        }
        ioExecutor.execute(() -> PresetDocument.prune(this));

        FrameLayout content = TopAppBar.setUpPage(this, R.string.backup_sync_title, this::finish);
        StageView.behind(this);

        float d = getResources().getDisplayMetrics().density;
        int pad = Math.round(20 * d);
        int gap = Math.round(12 * d);

        ScrollView scroll = new ScrollView(this);
        LinearLayout column = new LinearLayout(this);
        column.setOrientation(LinearLayout.VERTICAL);
        column.setPadding(pad, pad, pad, pad);

        TextView intro = new TextView(this);
        intro.setText(R.string.backup_sync_intro);
        intro.setTextColor(getColor(R.color.on_surface_variant));
        intro.setPadding(0, 0, 0, gap);
        column.addView(intro);

        MaterialButton exportBtn = new MaterialButton(this);
        exportBtn.setText(R.string.backup_export_button);
        exportBtn.setOnClickListener(v -> launchExportPicker(REQ_EXPORT_FILE));
        column.addView(exportBtn, matchWrap(gap));

        MaterialButton restoreBtn = new MaterialButton(this, null, com.google.android.material.R.attr.materialButtonOutlinedStyle);
        restoreBtn.setText(R.string.backup_restore_button);
        restoreBtn.setOnClickListener(v -> launchRestorePicker(REQ_RESTORE_FILE));
        column.addView(restoreBtn, matchWrap(gap * 2));

        MaterialButton exportPresets = new MaterialButton(this, null,
                com.google.android.material.R.attr.materialButtonOutlinedStyle);
        exportPresets.setText(R.string.touch_presets_export);
        exportPresets.setOnClickListener(v -> promptPresetExport(exportPresets, false));
        column.addView(exportPresets, matchWrap(gap));

        MaterialButton importPresets = new MaterialButton(this, null,
                com.google.android.material.R.attr.materialButtonOutlinedStyle);
        importPresets.setText(R.string.touch_presets_import);
        importPresets.setOnClickListener(v -> launchRestorePicker(REQ_IMPORT_PRESETS));
        column.addView(importPresets, matchWrap(gap));

        MaterialButton send = new MaterialButton(this, null, com.google.android.material.R.attr.materialButtonOutlinedStyle);
        send.setText(R.string.touch_presets_send_pc);
        send.setOnClickListener(v -> promptPresetExport(send, true));
        column.addView(send, matchWrap(gap));

        MaterialButton receive = new MaterialButton(this, null, com.google.android.material.R.attr.materialButtonOutlinedStyle);
        receive.setText(R.string.touch_presets_from_pc);
        receive.setOnClickListener(v -> startTransfer(PresetDocument.create(this), 0));
        column.addView(receive, matchWrap(gap * 2));

        TextView folderHeader = new TextView(this);
        folderHeader.setText(R.string.backup_folder_section_title);
        folderHeader.setTextColor(getColor(R.color.on_surface));
        folderHeader.setTextSize(16f);
        column.addView(folderHeader);

        folderStatusText = new TextView(this);
        folderStatusText.setTextColor(getColor(R.color.on_surface_variant));
        folderStatusText.setPadding(0, Math.round(6 * d), 0, gap);
        column.addView(folderStatusText);

        MaterialButton pickFolderBtn = new MaterialButton(this, null, com.google.android.material.R.attr.materialButtonOutlinedStyle);
        pickFolderBtn.setText(R.string.backup_choose_folder_button);
        pickFolderBtn.setOnClickListener(v -> launchFolderPicker());
        column.addView(pickFolderBtn, matchWrap(gap));

        autoSyncSwitch = new MaterialSwitch(this);
        autoSyncSwitch.setText(R.string.backup_auto_sync_toggle);
        autoSyncSwitch.setTextColor(getColor(R.color.on_surface));
        autoSyncSwitch.setOnCheckedChangeListener((buttonView, isChecked) -> {
            if (updatingFolderUi) {
                return;
            }
            if (isChecked) {
                // Keep toggle OFF until the user confirms an encryption passphrase sealed in Keystore.
                updatingFolderUi = true;
                autoSyncSwitch.setChecked(false);
                updatingFolderUi = false;
                promptPasswordToEnableAutoSync();
            } else {
                manager.setAutoSyncEnabled(false);
                refreshFolderUi();
            }
        });
        column.addView(autoSyncSwitch, matchWrap(gap));

        syncNowButton = new MaterialButton(this);
        syncNowButton.setText(R.string.backup_sync_now_button);
        syncNowButton.setOnClickListener(v -> promptPasswordForFolderSync());
        column.addView(syncNowButton, matchWrap(gap));

        restoreFolderButton = new MaterialButton(this, null, com.google.android.material.R.attr.materialButtonOutlinedStyle);
        restoreFolderButton.setText(R.string.backup_restore_folder_button);
        restoreFolderButton.setOnClickListener(v -> promptPasswordForFolderRestore());
        column.addView(restoreFolderButton, matchWrap(gap));

        clearFolderButton = new MaterialButton(this, null, com.google.android.material.R.attr.materialButtonOutlinedStyle);
        clearFolderButton.setText(R.string.backup_clear_folder_button);
        clearFolderButton.setOnClickListener(v -> {
            manager.clearBackupFolder();
            refreshFolderUi();
        });
        column.addView(clearFolderButton, matchWrap(0));

        scroll.addView(column, new ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        content.addView(scroll, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        refreshFolderUi();
        UiHelper.notifyNewRootView(this);
    }

    @Override
    protected void onSaveInstanceState(Bundle state) {
        super.onSaveInstanceState(state);
        if (pendingPresetExport != null) state.putString(PENDING_PRESET, pendingPresetExport.token);
    }

    @Override
    protected void onStop() {
        presetGeneration++;
        if (presetDialog != null) presetDialog.dismiss();
        presetDialog = null;
        if (transfer != null) transfer.close();
        super.onStop();
    }

    @Override
    protected void onDestroy() {
        if (transfer != null) transfer.close();
        if (isFinishing()) discardPendingExport();
        super.onDestroy();
        if (pendingRestore != null && !applyingPendingRestore) {
            pendingRestore.clear();
            pendingRestore = null;
        }
        // Allow in-flight encrypted backup/restore writes to finish cleanly without mid-write truncation.
        ioExecutor.shutdown();
    }

    private void runIo(Runnable task, Runnable onRejected) {
        if (isFinishing() || isDestroyed() || ioExecutor.isShutdown()) {
            if (onRejected != null) onRejected.run();
            return;
        }
        try {
            ioExecutor.execute(task);
        } catch (RejectedExecutionException ignored) {
            if (onRejected != null) onRejected.run();
        }
    }

    private static LinearLayout.LayoutParams matchWrap(int bottomMargin) {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.bottomMargin = bottomMargin;
        return lp;
    }

    private void refreshFolderUi() {
        ClientBackupManager.FolderSyncState state = manager.getFolderSyncState();
        if (!state.isConfigured()) {
            folderStatusText.setText(R.string.backup_folder_not_set);
        } else if (state.isPermissionRevoked()) {
            folderStatusText.setText(R.string.backup_folder_revoked);
        } else if (state.lastSyncAtMs > 0L) {
            String time = DateFormat.getMediumDateFormat(this).format(new Date(state.lastSyncAtMs))
                    + " " + DateFormat.getTimeFormat(this).format(new Date(state.lastSyncAtMs));
            folderStatusText.setText(getString(R.string.backup_folder_last_synced, time));
        } else {
            folderStatusText.setText(R.string.backup_folder_ready);
        }

        boolean usable = state.isConfigured() && !state.isPermissionRevoked();
        updatingFolderUi = true;
        autoSyncSwitch.setEnabled(usable);
        if (autoSyncSwitch.isChecked() != state.autoSyncEnabled) {
            autoSyncSwitch.setChecked(state.autoSyncEnabled);
        }
        updatingFolderUi = false;
        syncNowButton.setEnabled(usable);
        restoreFolderButton.setEnabled(usable);
        clearFolderButton.setEnabled(state.isConfigured());
    }

    private void startSafPicker(Intent intent, int requestCode) {
        try {
            startActivityForResult(intent, requestCode);
        } catch (ActivityNotFoundException | SecurityException e) {
            if (requestCode == REQ_EXPORT_PRESETS) discardPendingExport();
            Toast.makeText(this, R.string.folders_no_picker, Toast.LENGTH_LONG).show();
        }
    }

    private void launchExportPicker(int request) {
        boolean presets = request == REQ_EXPORT_PRESETS;
        Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType(presets ? TouchPresetTransfer.MIME_TYPE : ClientBackupManager.BACKUP_MIME_TYPE);
        intent.putExtra(Intent.EXTRA_TITLE, presets ? TouchPresetTransfer.FILENAME : ClientBackupManager.BACKUP_FILENAME);
        startSafPicker(intent, request);
    }

    private void launchRestorePicker(int request) {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        startSafPicker(intent, request);
    }

    private void launchFolderPicker() {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                | Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
        startSafPicker(intent, REQ_PICK_FOLDER);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_EXPORT_PRESETS) {
            if (resultCode == RESULT_OK && data != null && data.getData() != null) {
                PresetDocument document = pendingPresetExport;
                pendingPresetExport = null;
                writePresets(data.getData(), document);
            } else {
                discardPendingExport();
            }
            return;
        }
        if (resultCode != RESULT_OK || data == null || data.getData() == null) {
            return;
        }
        Uri uri = data.getData();
        if (requestCode == REQ_EXPORT_FILE) {
            promptExportPassword(uri);
        } else if (requestCode == REQ_RESTORE_FILE) {
            promptRestorePasswordForFile(uri);
        } else if (requestCode == REQ_IMPORT_PRESETS) {
            promptPresetUnlock(() -> manager.readEncryptedFromUri(uri));
        } else if (requestCode == REQ_PICK_FOLDER) {
            manager.saveBackupFolder(uri);
            refreshFolderUi();
        }
    }

    // Encrypt first so cancellation or invalid presets never create an empty document.
    private void promptPresetExport(MaterialButton button, boolean toPc) {
        if (!PadNamedPresets.hasAny(this)) {
            showError(getString(R.string.pad_preset_empty));
            return;
        }
        int generation = ++presetGeneration;
        presetDialog = promptSavePasswordDialog(toPc ? R.string.touch_presets_send_pc : R.string.touch_presets_export,
                false, (password, ignored) -> {
            if (generation != presetGeneration) {
                Arrays.fill(password, '\0');
                return;
            }
            button.setEnabled(false);
            runIo(() -> {
                try {
                    String encrypted = TouchPresetTransfer.export(PadNamedPresets.store(this), password);
                    PresetDocument document = PresetDocument.create(this);
                    long bytes = document.write(encrypted);
                    runOnUiThread(() -> {
                        if (isFinishing() || isDestroyed() || generation != presetGeneration) {
                            document.discard();
                        } else if (toPc) {
                            startTransfer(document, bytes);
                        } else {
                            pendingPresetExport = document;
                            launchExportPicker(REQ_EXPORT_PRESETS);
                        }
                    });
                } catch (Exception e) {
                    presetError(generation, e);
                } finally {
                    Arrays.fill(password, '\0');
                    runOnUiThread(() -> button.setEnabled(true));
                }
            }, () -> Arrays.fill(password, '\0'));
        });
    }

    private void startTransfer(PresetDocument document, long uploadBytes) {
        presetGeneration++;
        if (transfer != null) transfer.close();
        transfer = new PresetPcTransfer(this, ioExecutor, FileTransferEngine.jni(),
                new JniNativeApiTransport(), document, uploadBytes);
        transfer.start();
    }

    void transferClosed(PresetPcTransfer attempt) {
        if (transfer == attempt) transfer = null;
    }

    private void discardPendingExport() {
        if (pendingPresetExport != null) ioExecutor.execute(pendingPresetExport::discard);
        pendingPresetExport = null;
    }

    private void writePresets(Uri uri, PresetDocument document) {
        if (document == null) {
            showError(getString(R.string.backup_export_failed_generic));
            return;
        }
        runIo(() -> {
            try {
                manager.writeUtf8ToUri(uri, document.consume(0));
                runOnUiThread(() -> Toast.makeText(this, R.string.backup_export_success, Toast.LENGTH_LONG).show());
            } catch (Exception e) {
                runOnUiThread(() -> showError(getString(R.string.backup_export_failed_generic)));
            }
        }, document::discard);
    }

    void unlockPresets(String encrypted) {
        promptPresetUnlock(() -> encrypted);
    }

    private void promptPresetUnlock(Callable<String> source) {
        int generation = ++presetGeneration;
        presetDialog = promptUnlockPasswordDialog(password -> importPresets(source, password, generation));
    }

    private void importPresets(Callable<String> source, char[] password, int generation) {
        if (generation != presetGeneration) {
            Arrays.fill(password, '\0');
            return;
        }
        runIo(() -> {
            try {
                TouchPresetTransfer.Preview preview = TouchPresetTransfer.prepare(
                        PadNamedPresets.store(this), source.call(), password);
                runOnUiThread(() -> {
                    if (generation == presetGeneration) showPresetPreview(preview);
                });
            } catch (BackupCrypto.BackupDecryptionException e) {
                runOnUiThread(() -> {
                    if (generation == presetGeneration) showError(getString(R.string.backup_wrong_password));
                });
            } catch (Exception e) {
                presetError(generation, e);
            } finally {
                Arrays.fill(password, '\0');
            }
        }, () -> Arrays.fill(password, '\0'));
    }

    private void presetError(int generation, Exception error) {
        int message = error instanceof TouchPresetTransfer.MissingTarget
                ? R.string.touch_presets_missing : R.string.touch_presets_invalid;
        runOnUiThread(() -> {
            if (generation == presetGeneration) showError(getString(message, error.getMessage()));
        });
    }

    void showPresetPreview(TouchPresetTransfer.Preview preview) {
        if (isFinishing() || isDestroyed()) return;
        int generation = ++presetGeneration;
        presetDialog = showBackupDialog(new NavigationDialogBuilder(this).startOnCancel()
                .setTitle(R.string.touch_presets_import)
                .setMessage(getString(R.string.touch_presets_preview, preview.count()) + "\n\n" + preview.summary())
                .setNegativeButton(android.R.string.cancel, null)
                .setPositiveButton(R.string.addpc_button, (dialog, which) -> {
                    if (generation != presetGeneration || dialog != presetDialog) return;
                    presetGeneration++;
                    runIo(() -> {
                        try {
                            preview.apply(PadNamedPresets.store(this));
                            runOnUiThread(() -> Toast.makeText(this, R.string.touch_presets_added, Toast.LENGTH_LONG).show());
                        } catch (Exception e) {
                            runOnUiThread(() -> showError(getString(R.string.touch_presets_failed)));
                        }
                    }, null);
                })
                .create());
    }

    private void promptExportPassword(Uri targetUri) {
        promptSavePasswordDialog(R.string.backup_export_dialog_title, true, (password, includeKeys) ->
                runIo(() -> {
                    try {
                        manager.writeEncryptedToUri(targetUri, password, includeKeys);
                        // No screen change follows an export: the folder status line says it wrote.
                        runOnUiThread(() -> folderStatusText.setText(R.string.backup_export_success));
                    } catch (Exception e) {
                        LimeLog.warning("Backup export failed: " + e);
                        runOnUiThread(() -> showError(getString(R.string.backup_export_failed_generic)));
                    } finally {
                        Arrays.fill(password, '\0');
                    }
                }, () -> Arrays.fill(password, '\0')));
    }

    private void promptPasswordToEnableAutoSync() {
        promptSavePasswordDialog(R.string.backup_auto_sync_toggle, false, (password, ignoredIncludeKeys) ->
                runIo(() -> {
                    try {
                        if (!BackupPasswordVault.storePassphrase(this, password)) {
                            LimeLog.warning("Backup auto-sync: Android Keystore unavailable");
                            runOnUiThread(() -> {
                                refreshFolderUi();
                                showError(getString(R.string.backup_keystore_unavailable));
                            });
                            return;
                        }
                        manager.setAutoSyncEnabled(true);
                        manager.syncBackupToConfiguredFolder(password, false);
                        runOnUiThread(() -> refreshFolderUi());
                    } catch (ClientBackupManager.FolderPermissionRevokedException e) {
                        manager.setAutoSyncEnabled(false);
                        runOnUiThread(() -> {
                            refreshFolderUi();
                            showError(getString(R.string.backup_folder_revoked));
                        });
                    } catch (Exception e) {
                        LimeLog.warning("Backup auto-sync enable failed: " + e);
                        manager.setAutoSyncEnabled(false);
                        runOnUiThread(() -> {
                            refreshFolderUi();
                            showError(getString(R.string.backup_sync_failed_generic));
                        });
                    } finally {
                        Arrays.fill(password, '\0');
                    }
                }, () -> Arrays.fill(password, '\0')));
    }

    private void promptPasswordForFolderSync() {
        promptSavePasswordDialog(R.string.backup_sync_now_button, true, (password, includeKeys) ->
                runIo(() -> {
                    try {
                        manager.syncBackupToConfiguredFolder(password, includeKeys);
                        runOnUiThread(() -> refreshFolderUi());
                    } catch (ClientBackupManager.FolderPermissionRevokedException e) {
                        runOnUiThread(() -> {
                            refreshFolderUi();
                            showError(getString(R.string.backup_folder_revoked));
                        });
                    } catch (Exception e) {
                        LimeLog.warning("Backup folder sync failed: " + e);
                        runOnUiThread(() -> {
                            refreshFolderUi();
                            showError(getString(R.string.backup_sync_failed_generic));
                        });
                    } finally {
                        Arrays.fill(password, '\0');
                    }
                }, () -> Arrays.fill(password, '\0')));
    }

    private void promptRestorePasswordForFile(Uri sourceUri) {
        promptUnlockPasswordDialog(password -> runIo(() -> {
            try {
                String envelope = manager.readEncryptedFromUri(sourceUri);
                ClientBackupManager.PreparedRestore prepared = manager.prepareRestore(envelope, password);
                runOnUiThread(() -> showPreApplyPreviewDialog(prepared));
            } catch (BackupCrypto.BackupDecryptionException e) {
                runOnUiThread(() -> showError(getString(R.string.backup_wrong_password)));
            } catch (Exception e) {
                LimeLog.warning("Backup restore (file) failed: " + e);
                runOnUiThread(() -> showError(getString(R.string.backup_restore_failed_generic)));
            } finally {
                Arrays.fill(password, '\0');
            }
        }, () -> Arrays.fill(password, '\0')));
    }

    private void promptPasswordForFolderRestore() {
        promptUnlockPasswordDialog(password -> runIo(() -> {
            try {
                String envelope = manager.readBackupFromConfiguredFolder();
                ClientBackupManager.PreparedRestore prepared = manager.prepareRestore(envelope, password);
                runOnUiThread(() -> showPreApplyPreviewDialog(prepared));
            } catch (ClientBackupManager.FolderPermissionRevokedException e) {
                runOnUiThread(() -> {
                    refreshFolderUi();
                    showError(getString(R.string.backup_folder_revoked));
                });
            } catch (BackupCrypto.BackupDecryptionException e) {
                runOnUiThread(() -> showError(getString(R.string.backup_wrong_password)));
            } catch (Exception e) {
                LimeLog.warning("Backup restore (folder) failed: " + e);
                runOnUiThread(() -> showError(getString(R.string.backup_restore_failed_generic)));
            } finally {
                Arrays.fill(password, '\0');
            }
        }, () -> Arrays.fill(password, '\0')));
    }

    private void showPreApplyPreviewDialog(ClientBackupManager.PreparedRestore prepared) {
        if (isFinishing() || isDestroyed()) {
            prepared.clear();
            return;
        }
        if (pendingRestore != null && pendingRestore != prepared) {
            pendingRestore.clear();
        }
        pendingRestore = prepared;
        applyingPendingRestore = false;
        ClientBackupManager.BackupPreview preview = prepared.preview;
        StringBuilder sb = new StringBuilder();
        sb.append(getString(R.string.backup_preview_section_line,
                getString(R.string.backup_section_preferences),
                preview.preferences.incomingCount, preview.preferences.added,
                preview.preferences.changed, preview.preferences.removed));
        sb.append('\n');
        sb.append(getString(R.string.backup_preview_section_line,
                getString(R.string.backup_section_profiles),
                preview.profiles.incomingCount, preview.profiles.added,
                preview.profiles.changed, preview.profiles.removed));
        sb.append('\n');
        sb.append(getString(R.string.backup_preview_section_line,
                getString(R.string.backup_section_touch_layouts),
                preview.touchLayouts.incomingCount, preview.touchLayouts.added,
                preview.touchLayouts.changed, preview.touchLayouts.removed));

        List<String> highlights = preview.preferences.changedKeys;
        if (!highlights.isEmpty()) {
            sb.append("\n\n");
            int count = Math.min(MAX_PREVIEW_KEYS, highlights.size());
            for (int i = 0; i < count; i++) {
                sb.append(highlights.get(i)).append('\n');
            }
        }
        if (preview.includesPairingIdentity) {
            sb.append('\n').append(getString(R.string.backup_preview_pairing_warning));
        }

        final CheckBox applyKeysCheckbox = preview.includesPairingIdentity ? new CheckBox(this) : null;
        LinearLayout container = new LinearLayout(this);
        container.setOrientation(LinearLayout.VERTICAL);
        int pad = Math.round(20 * getResources().getDisplayMetrics().density);
        container.setPadding(pad, pad / 2, pad, 0);
        TextView summary = new TextView(this);
        summary.setText(sb.toString().trim());
        summary.setTextColor(getColor(R.color.on_surface));
        container.addView(summary);
        if (applyKeysCheckbox != null) {
            applyKeysCheckbox.setText(R.string.backup_restore_include_keys_opt_in);
            applyKeysCheckbox.setChecked(false);
            container.addView(applyKeysCheckbox);
        }

        final boolean[] startedRestore = {false};
        androidx.appcompat.app.AlertDialog dialog = new NavigationDialogBuilder(this)
                .setTitle(R.string.backup_preview_title)
                .setView(container)
                .setNegativeButton(android.R.string.cancel, null)
                .setPositiveButton(R.string.backup_apply_restore_button, (d, w) -> {
                    startedRestore[0] = true;
                    applyingPendingRestore = true;
                    boolean applyKeys = applyKeysCheckbox != null && applyKeysCheckbox.isChecked();
                    runIo(() -> {
                        try {
                            ClientBackupManager.RestoreResult res =
                                    manager.applyPreparedRestore(prepared, applyKeys);
                            runOnUiThread(() -> Toast.makeText(this,
                                    getString(R.string.backup_restore_success, res.totalApplied()),
                                    Toast.LENGTH_LONG).show());
                        } catch (Exception e) {
                            LimeLog.warning("Backup restore apply failed: " + e);
                            runOnUiThread(() -> showError(getString(R.string.backup_restore_failed_generic)));
                        } finally {
                            prepared.clear();
                            runOnUiThread(() -> {
                                if (pendingRestore == prepared) {
                                    pendingRestore = null;
                                    applyingPendingRestore = false;
                                }
                            });
                        }
                    }, () -> {
                        prepared.clear();
                        if (pendingRestore == prepared) {
                            pendingRestore = null;
                            applyingPendingRestore = false;
                        }
                    });
                })
                .create();
        UiHelper.showDialog(this, dialog, d -> {
            if (!startedRestore[0]) {
                prepared.clear();
                if (pendingRestore == prepared) {
                    pendingRestore = null;
                }
            }
        });
    }

    private interface SavePasswordCallback {
        void onConfirmed(char[] password, boolean includePairingKeys);
    }

    private interface UnlockPasswordCallback {
        void onPassword(char[] password);
    }

    private Dialog showBackupDialog(Dialog dialog) {
        UiHelper.showDialog(this, dialog, dismissed -> {
            if (presetDialog == dismissed) presetDialog = null;
        });
        return dialog;
    }

    private Dialog promptSavePasswordDialog(int titleRes, boolean allowIncludeKeys, SavePasswordCallback callback) {
        int pad = Math.round(20 * getResources().getDisplayMetrics().density);
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(pad, pad / 2, pad, 0);

        EditText pass1 = new EditText(this);
        pass1.setHint(R.string.backup_password_hint);
        pass1.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        box.addView(pass1);

        EditText pass2 = new EditText(this);
        pass2.setHint(R.string.backup_password_confirm_hint);
        pass2.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        box.addView(pass2);

        final CheckBox includeKeys;
        if (allowIncludeKeys) {
            includeKeys = new CheckBox(this);
            includeKeys.setText(R.string.backup_include_keys_checkbox);
            includeKeys.setChecked(false);
            box.addView(includeKeys);

            TextView keyWarning = new TextView(this);
            keyWarning.setText(R.string.backup_include_keys_warning);
            keyWarning.setTextColor(getColor(R.color.on_surface_variant));
            keyWarning.setTextSize(12f);
            box.addView(keyWarning);
        } else {
            includeKeys = null;
        }

        return showBackupDialog(new NavigationDialogBuilder(this)
                .setTitle(titleRes)
                .setView(box)
                .setNegativeButton(android.R.string.cancel, null)
                .setPositiveButton(android.R.string.ok, (dialog, which) -> {
                    if (!((Dialog) dialog).isShowing()) return;
                    String p1 = pass1.getText().toString();
                    String p2 = pass2.getText().toString();
                    if (p1.isEmpty()) {
                        showError(getString(R.string.backup_password_empty));
                        return;
                    }
                    if (!p1.equals(p2)) {
                        showError(getString(R.string.backup_password_mismatch));
                        return;
                    }
                    callback.onConfirmed(p1.toCharArray(), includeKeys != null && includeKeys.isChecked());
                })
                .create());
    }

    private Dialog promptUnlockPasswordDialog(UnlockPasswordCallback callback) {
        int pad = Math.round(20 * getResources().getDisplayMetrics().density);
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(pad, pad / 2, pad, 0);

        EditText pass = new EditText(this);
        pass.setHint(R.string.backup_password_hint);
        pass.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        box.addView(pass);

        return showBackupDialog(new NavigationDialogBuilder(this)
                .setTitle(R.string.backup_unlock_title)
                .setView(box)
                .setNegativeButton(android.R.string.cancel, null)
                .setPositiveButton(android.R.string.ok, (dialog, which) -> {
                    if (!((Dialog) dialog).isShowing()) return;
                    String value = pass.getText().toString();
                    if (value.isEmpty()) {
                        showError(getString(R.string.backup_password_empty));
                        return;
                    }
                    callback.onPassword(value.toCharArray());
                })
                .create());
    }

    void showError(String message) {
        if (isFinishing() || isDestroyed()) {
            return;
        }
        UiHelper.showDialog(this, new NavigationDialogBuilder(this)
                .setTitle(R.string.backup_sync_title)
                .setMessage(message)
                .setPositiveButton(android.R.string.ok, null)
                .create());
    }
}
