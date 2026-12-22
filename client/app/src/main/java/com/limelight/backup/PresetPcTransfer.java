/** One foreground transfer of a saved touch preset document, owned by Backup and sync. */
package com.limelight.backup;

import android.os.Handler;
import android.os.Looper;
import android.text.format.Formatter;
import android.widget.Toast;

import androidx.appcompat.app.AlertDialog;

import com.limelight.R;
import com.limelight.files.FilePcPicker;
import com.limelight.files.FileProblems;
import com.limelight.files.FileRow;
import com.limelight.files.FileTransferController;
import com.limelight.files.FileTransferEngine;
import com.limelight.files.RemoteFiles;
import com.limelight.files.RunningTransfers;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeApiException;
import com.limelight.nativeapi.NativeApiTransport;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.jni.Json;
import com.limelight.ui.NavigationDialogBuilder;
import com.limelight.utils.UiHelper;

import org.json.JSONException;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.Executor;
import java.util.function.Supplier;

final class PresetPcTransfer implements FileTransferController.Ui {
    private final BackupSyncActivity activity;
    private final Executor worker;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final FileTransferEngine engine;
    private final NativeApiTransport transport;
    private final PresetDocument document;
    private final boolean upload;
    private final FilePcPicker picker;
    private AlertDialog dialog;
    private FileTransferController controller;
    private Supplier<HostEndpoint> current;
    private HostEndpoint host;
    private long size;
    private String name = TouchPresetTransfer.FILENAME;
    private long id = -1;
    private volatile boolean closed;

    PresetPcTransfer(BackupSyncActivity activity, Executor worker, FileTransferEngine engine,
                     NativeApiTransport transport, PresetDocument document, long uploadBytes) {
        this.activity = activity;
        this.worker = worker;
        this.engine = engine;
        this.transport = transport;
        this.document = document;
        size = uploadBytes;
        upload = uploadBytes > 0;
        picker = new FilePcPicker(activity, worker, this::close);
    }

    void start() {
        if (engine == null) {
            fail(R.string.files_no_library);
        } else if (RunningTransfers.busy()) {
            fail(R.string.files_problem_busy);
        } else {
            picker.show(upload ? R.string.touch_presets_send_pc : R.string.touch_presets_from_pc,
                    pc -> select(() -> picker.current(pc), pc));
        }
    }

    void select(Supplier<HostEndpoint> selected, ComputerDetails pc) {
        if (closed || current != null) return;
        current = selected;
        host = current.get();
        if (host == null || !pc.uuid.equals(host.hostUuid) || host.uniqueId == null) {
            fail(R.string.files_offline);
            return;
        }
        check(pc, null);
    }

    private boolean valid() {
        if (closed) return false;
        if (activity.isFinishing() || activity.isDestroyed()) {
            close();
            return false;
        }
        HostEndpoint now = current.get();
        if (!host.sameAddress(now) || !host.uniqueId.equals(now.uniqueId)
                || !Arrays.equals(host.clientCertificateDer, now.clientCertificateDer)) {
            fail(R.string.files_offline);
            return false;
        }
        if (controller == null && RunningTransfers.busy()) {
            fail(R.string.files_problem_busy);
            return false;
        }
        return true;
    }

    private void show(NavigationDialogBuilder builder) {
        if (dialog != null) dialog.dismiss();
        dialog = builder.setNegativeButton(android.R.string.cancel, (d, w) -> close())
                .setOnCancelListener(d -> close()).create();
        UiHelper.showDialog(activity, dialog);
    }

    private void check(ComputerDetails pc, RemoteFiles.Entry selected) {
        if (!valid()) return;
        NavigationDialogBuilder progress = new NavigationDialogBuilder(activity);
        progress.setTitle(pc.displayName()).setMessage(R.string.files_checking);
        show(progress);
        worker.execute(() -> {
            if (closed) return;
            try {
                String reply = new NativeApiClient(transport, host).fileCapabilities();
                if (closed) return;
                if (!sameServer(pc, reply)) {
                    main.post(() -> fail(R.string.files_offline));
                    return;
                }
                HostCapabilities caps = pc.caps.withNativeCapabilities(reply);
                int denial = FileProblems.accessText(FileProblems.access(caps, upload), upload);
                RemoteFiles list = denial == 0 && !upload ? RemoteFiles.parse(engine.list(host)) : null;
                main.post(() -> checked(pc, selected, denial, list));
            } catch (NativeApiException | JSONException | RuntimeException e) {
                main.post(() -> fail(R.string.files_problem_network));
            }
        });
    }

    private static boolean sameServer(ComputerDetails pc, String reply) {
        Object serverId = Json.parseObject(reply).getObject("host").raw("unique_id");
        return serverId instanceof String && !((String) serverId).isEmpty() && serverId.equals(pc.serverId());
    }

    private void checked(ComputerDetails pc, RemoteFiles.Entry selected, int denial, RemoteFiles list) {
        if (!valid()) return;
        if (denial != 0) {
            fail(denial);
        } else if (upload) {
            queue();
        } else if (list.problem != null) {
            fail(FileProblems.text(list.problem));
        } else if (selected == null) {
            choose(pc, list);
        } else if (!unchanged(selected, list)) {
            fail(R.string.files_problem_not_found);
        } else {
            size = selected.size;
            name = selected.name;
            queue();
        }
    }

    static boolean preset(String name) {
        return name.toLowerCase(Locale.ROOT).endsWith(".njpresets")
                && !name.contains("/") && !name.contains("\\") && !name.matches("(?s).*\\p{Cntrl}.*");
    }

    private static boolean unchanged(RemoteFiles.Entry selected, RemoteFiles list) {
        if (!preset(selected.name) || selected.size <= 0 || selected.size > ClientBackupManager.MAX_BACKUP_FILE_BYTES) {
            return false;
        }
        for (RemoteFiles.Entry file : list.files) {
            if (file.name.equals(selected.name)) {
                return file.size == selected.size && file.modifiedUnixMs == selected.modifiedUnixMs;
            }
        }
        return false;
    }

    private void choose(ComputerDetails pc, RemoteFiles list) {
        List<RemoteFiles.Entry> entries = new ArrayList<>();
        List<String> labels = new ArrayList<>();
        for (RemoteFiles.Entry file : list.files) {
            if (!preset(file.name)) continue;
            entries.add(file);
            labels.add(activity.getString(R.string.files_entry, file.name,
                    Formatter.formatShortFileSize(activity, file.size)));
        }
        if (entries.isEmpty()) {
            fail(R.string.touch_presets_none_pc);
            return;
        }
        NavigationDialogBuilder choices = new NavigationDialogBuilder(activity);
        choices.setTitle(pc.displayName()).setItems(labels.toArray(new String[0]), (d, index) -> {
            if (closed || d != dialog) return;
            RemoteFiles.Entry file = entries.get(index);
            if (file.size <= 0 || file.size > ClientBackupManager.MAX_BACKUP_FILE_BYTES) {
                fail(file.size <= 0 ? R.string.touch_presets_invalid : R.string.backup_file_too_large);
                return;
            }
            NavigationDialogBuilder confirm = new NavigationDialogBuilder(activity).startOnCancel();
            confirm.setTitle(pc.displayName()).setMessage(labels.get(index))
                    .setPositiveButton(R.string.files_download, (target, which) -> {
                        if (target == dialog) check(pc, file);
                    });
            show(confirm);
        });
        show(choices);
    }

    private void queue() {
        controller = new FileTransferController(engine, host, worker, main::post, this);
        // Rust's download_listed bounds the sink to this exact, already checked byte count.
        id = upload ? controller.send(name, size, () -> document.open(true))
                : controller.download(name, TouchPresetTransfer.FILENAME, size, () -> document.open(false), document::discard);
        if (id < 0) fail(R.string.files_problem_local);
        else onTransfersChanged(controller.rows());
    }

    @Override public void onUploaded() { }

    @Override public void onTransfersChanged(List<FileRow> rows) {
        if (closed || id < 0) return;
        for (FileRow row : rows) {
            if (row.id != id) continue;
            if (!row.isFinished()) {
                dialog.setMessage(name + (row.percent() < 0 ? "" : " · " + row.percent() + "%"));
                return;
            }
            id = -1; // Progress and run completion may both report the same terminal row.
            if (!valid()) return;
            if (row.state != FileRow.State.DONE) {
                fail(row.state == FileRow.State.CANCELLED ? R.string.files_cancelled : FileProblems.text(row.problem));
            } else if (row.upload != upload || !name.equals(row.name) || row.size != size || row.done != size
                    || row.cancelling) {
                fail(R.string.touch_presets_invalid);
            } else if (upload) {
                if (row.savedName == null || row.savedName.isEmpty()) {
                    fail(R.string.files_problem_host);
                    return;
                }
                close();
                Toast.makeText(activity, activity.getString(R.string.files_sent_as, row.savedName),
                        Toast.LENGTH_LONG).show();
            } else {
                worker.execute(this::readDownload);
            }
            return;
        }
    }

    private void readDownload() {
        try {
            String encrypted = document.consume(size);
            main.post(() -> {
                if (!valid()) return;
                close();
                activity.unlockPresets(encrypted);
            });
        } catch (IOException e) {
            main.post(() -> fail(R.string.files_problem_local));
        }
    }

    private void fail(int message) {
        if (closed) return;
        close();
        activity.showError(activity.getString(message));
    }

    void close() {
        if (closed) return;
        closed = true;
        activity.transferClosed(this);
        picker.close();
        if (dialog != null) dialog.dismiss();
        if (controller != null) controller.close();
        // The activity's serial worker runs cleanup after any detached descriptor has been closed.
        worker.execute(document::discard);
    }
}
