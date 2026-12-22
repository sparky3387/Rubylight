/** Paired-PC preset actions, from the native permission decision to the ordinary password and preview dialogs. */
package com.limelight.backup;

import android.app.Activity;
import android.app.Application;
import android.content.DialogInterface;
import android.content.Intent;
import android.net.Uri;
import android.os.Looper;
import android.view.View;
import android.view.ViewGroup;
import android.widget.EditText;
import android.widget.TextView;

import androidx.appcompat.app.AlertDialog;

import com.limelight.R;
import com.limelight.binding.input.pad.PadLayout;
import com.limelight.binding.input.pad.PadNamedPresets;
import com.limelight.files.FileRow;
import com.limelight.files.FileTransferActivity;
import com.limelight.files.FileTransferEngine;
import com.limelight.files.RunningTransfers;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.FileTransferBridge;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowDialog;
import org.robolectric.shadows.ShadowToast;
import org.robolectric.util.ReflectionHelpers;

import java.io.File;
import java.io.IOException;
import java.util.List;

import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 33, application = Application.class)
public class PresetPcTransferTest {
    private final ComputerDetails pc = NativeApiFixtures.nativeHost("pc", "PC", true);
    private HostEndpoint host = NativeApiFixtures.endpoint(pc, "client", NativeApiFixtures.crypto());
    private ActivityController<BackupSyncActivity> screen;
    private BackupSyncActivity activity;
    private PresetDocument document;
    private PresetPcTransfer attempt;
    private final Files files = new Files();
    private boolean upload;
    private boolean download;
    private int checks;
    private String serverId = "pc";

    /** Only the queued row is simulated. The test delivers the bytes and terminal snapshots independently. */
    private static class Files implements FileTransferEngine {
        long size = 5;
        int lists;
        int modified;
        String name;
        long queued;
        int destroyed;

        @Override public String list(HostEndpoint host) {
            lists++;
            return "{\"ok\":{\"folder\":\"Files\",\"free_bytes\":999,\"max_file_bytes\":999,\"files\":["
                    + "{\"name\":\"settings.json\",\"size\":5,\"modified_unix_ms\":1},"
                    + "{\"name\":\"Backup.NJPRESETS\",\"size\":" + size + ",\"modified_unix_ms\":" + modified + "}]}}";
        }
        @Override public long create() { return 1; }
        @Override public void destroy(long handle) { destroyed++; }
        @Override public long queueUpload(long handle, String name, long size) {
            this.name = name;
            queued = size;
            return 7;
        }
        @Override public long queueDownload(long handle, String name, String localName, long size) {
            assertEquals(TouchPresetTransfer.FILENAME, localName);
            return queueUpload(handle, name, size);
        }
        @Override public boolean cancel(long handle, long id) { return false; }
        @Override public void cancelAll(long handle) {}
        @Override public boolean retry(long handle, long id) { return false; }
        @Override public void clearFinished(long handle) {}
        @Override public String snapshot(long handle) { return "[]"; }
        @Override public String startNext(long handle) { return "[]"; }
        @Override public String run(long handle, long id, HostEndpoint host, int fd, FileTransferBridge.Progress p) {
            throw new AssertionError();
        }

        List<FileRow> terminal(int id, boolean upload, String state) {
            return FileRow.parse("[{\"id\":" + id + ",\"direction\":\"" + (upload ? "upload" : "download")
                    + "\",\"state\":\"" + state + "\",\"name\":\"" + name + "\",\"local_name\":\"local\",\"size\":"
                    + queued + ",\"done\":" + queued + ",\"saved_name\":\"nightjar-touch (1).njpresets\"}]");
        }
    }

    @Before public void setup() {
        screen = Robolectric.buildActivity(BackupSyncActivity.class).setup();
        activity = screen.get();
        document = PresetDocument.create(activity);
    }

    @After public void cleanup() {
        if (attempt != null) attempt.close();
        screen.close();
    }

    private void select(long bytes) {
        attempt = new PresetPcTransfer(activity, Runnable::run, files, (endpoint, op, arg) -> {
            assertEquals("files.capabilities", op);
            checks++;
            return NativeApiFixtures.ok("{\"api_version\":1,\"host\":{\"name\":\"PC\",\"version\":\"3.0.0\","
                    + "\"unique_id\":\"" + serverId + "\"},\"features\":[\"files.upload\",\"files.download\"],"
                    + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":false,"
                    + "\"file_upload\":" + upload + ",\"file_download\":" + download + "}}");
        }, document, bytes);
        attempt.select(() -> host, pc);
        idle();
    }

    private static void idle() {
        shadowOf(Looper.getMainLooper()).idle();
    }

    private static AlertDialog dialog() {
        return (AlertDialog) ShadowDialog.getLatestDialog();
    }

    private static void confirm() {
        dialog().getButton(DialogInterface.BUTTON_POSITIVE).performClick();
        idle();
    }

    private void choose() {
        files.name = null;
        download = true;
        select(0);
        assertEquals(1, dialog().getListView().getCount());
        dialog().getListView().performItemClick(null, 0, 0);
        idle();
        assertNull(files.name);
    }

    private void message(int id) {
        assertEquals(activity.getString(id), ((TextView) dialog().findViewById(android.R.id.message)).getText().toString());
    }

    @Test public void unavailableAndDeniedNeverListOrQueue() throws Exception {
        new PresetPcTransfer(activity, Runnable::run, null, null, document, 0).start();
        message(R.string.files_no_library);
        select(0);
        message(R.string.files_no_download_permission);
        select(document.write("bytes"));
        message(R.string.files_no_upload_permission);
        assertEquals(0, files.lists);
        assertNull(files.name);
        assertThrows(IOException.class, () -> document.consume(0));
    }

    @Test public void uploadOnlyUsesGeneratedNameAndShowsActualCollisionName() throws Exception {
        upload = true;
        select(document.write("bytes"));
        assertEquals(0, files.lists);
        assertEquals(TouchPresetTransfer.FILENAME, files.name);
        assertEquals(5, files.queued);
        attempt.onTransfersChanged(files.terminal(7, true, "done"));
        assertEquals(activity.getString(R.string.files_sent_as, "nightjar-touch (1).njpresets"),
                ShadowToast.getTextOfLatestToast());
        assertThrows(IOException.class, () -> document.consume(0));
    }

    @Test public void colocatedPcUsesRegistryKeyForSelectionAndRawServerIdForGrants() throws Exception {
        pc.uuid = "pc#48989";
        pc.serverId = "pc";
        host = NativeApiFixtures.endpoint(pc, "client", NativeApiFixtures.crypto());
        upload = download = true;
        serverId = pc.uuid;
        select(0);
        message(R.string.files_offline);
        assertEquals(0, files.lists);
        serverId = pc.serverId();
        select(document.write("bytes"));
        assertEquals(TouchPresetTransfer.FILENAME, files.name);
        assertEquals(5, files.queued);
    }

    @Test public void grantsFromAnotherServerNeverAuthorizeListingOrTransfers() throws Exception {
        upload = download = true;
        serverId = "other";
        select(document.write("bytes"));
        message(R.string.files_offline);
        select(0);
        message(R.string.files_offline);
        assertEquals(0, files.lists);
        assertNull(files.name);
        serverId = "pc";
        choose();
        serverId = "other";
        confirm();
        message(R.string.files_offline);
        assertEquals(1, files.lists);
        assertNull(files.name);
    }

    @Test public void oversizedAndUnsafeFilesNeverQueue() {
        assertFalse(PresetPcTransfer.preset("../test.njpresets"));
        assertFalse(PresetPcTransfer.preset("a.njpresets.json"));
        files.size = ClientBackupManager.MAX_BACKUP_FILE_BYTES + 1L;
        choose();
        message(R.string.backup_file_too_large);
        assertEquals(1, files.lists);
    }

    @Test public void stalePairingAndChangedFileAndRevokedGrantRequireNewSelection() {
        choose();
        files.modified++;
        confirm();
        message(R.string.files_problem_not_found);
        assertNull(files.name);
        choose();
        download = false;
        confirm();
        message(R.string.files_no_download_permission);
        assertNull(files.name);
        choose();
        host = NativeApiFixtures.endpoint(pc, "changed", NativeApiFixtures.crypto());
        confirm();
        message(R.string.files_offline);
        assertEquals(5, checks);
        assertNull(files.name);
    }

    @Test public void cancellationAndShortOrFailedDownloadsDiscardBytesEvenOnLateDone() throws Exception {
        for (String end : List.of("cancelled", "failed", "done")) {
            choose();
            confirm();
            document.write("few");
            if (end.equals("cancelled")) {
                dialog().cancel();
                idle();
            } else {
                attempt.onTransfersChanged(files.terminal(7, false, end));
            }
            attempt.onTransfersChanged(files.terminal(7, false, "done"));
            idle();
            assertThrows(IOException.class, () -> document.consume(0));
        }
        assertEquals(3, files.destroyed);
    }

    @Test public void wrongNameAndRecreationRejectCompletion() throws Exception {
        choose();
        confirm();
        files.name = "different.njpresets";
        document.write("bytes");
        attempt.onTransfersChanged(files.terminal(7, false, "done"));
        message(R.string.touch_presets_invalid);
        assertThrows(IOException.class, () -> document.consume(0));
        choose();
        confirm();
        document.write("bytes");
        ReflectionHelpers.setField(activity, "transfer", attempt);
        screen.recreate();
        attempt.onTransfersChanged(files.terminal(7, false, "done"));
        idle();
        assertEquals(2, files.destroyed);
        assertThrows(IOException.class, () -> document.consume(0));
    }

    @Test public void heldFilesAreNeverReplacedOrCancelled() throws Exception {
        var held = new FileTransferActivity.TransferWork(activity.getApplication());
        ReflectionHelpers.setField(held, "uuid", "other");
        ReflectionHelpers.setStaticField(RunningTransfers.class, "held", held);
        try {
            attempt = new PresetPcTransfer(activity, Runnable::run, files, null, document, document.write("bytes"));
            attempt.start();
            message(R.string.files_problem_busy);
            assertEquals("other", RunningTransfers.pcUuid());
            assertNull(files.name);
            assertThrows(IOException.class, () -> document.consume(0));
        } finally {
            ReflectionHelpers.setStaticField(RunningTransfers.class, "held", null);
        }
    }

    @Test public void attachedShareStartingBeforeOrAfterSelectionBlocksTransfer() throws Exception {
        var keeper = new FileTransferActivity.Keeper();
        var work = new FileTransferActivity.TransferWork(activity.getApplication());
        ReflectionHelpers.setField(keeper, "work", work);
        try {
            ReflectionHelpers.setField(work, "pendingDescribes", 1);
            attempt = new PresetPcTransfer(activity, Runnable::run, files, null, document, document.write("bytes"));
            attempt.start();
            message(R.string.files_problem_busy);
            assertNull(RunningTransfers.pcUuid());
            ReflectionHelpers.setField(work, "pendingDescribes", 0);
            assertFalse(RunningTransfers.busy());
            choose();
            ReflectionHelpers.setField(work, "pendingDescribes", 1);
            confirm();
            message(R.string.files_problem_busy);
            assertNull(files.name);
        } finally {
            ReflectionHelpers.setField(work, "pendingDescribes", 0);
            ReflectionHelpers.callInstanceMethod(keeper, "onCleared");
        }
        assertFalse(RunningTransfers.busy());
    }

    @Test public void savedTokenSurvivesRecreationAndPickerConsumesOrDiscardsIt() throws Exception {
        assertNull(PresetDocument.restore(activity, "../identity.json"));
        assertThrows(IOException.class, () -> document.write("x".repeat(ClientBackupManager.MAX_BACKUP_FILE_BYTES + 1)));
        for (boolean save : List.of(true, false)) {
            document = PresetDocument.create(activity);
            String encrypted = "ciphertext";
            document.write(encrypted);
            ReflectionHelpers.setField(activity, "pendingPresetExport", document);
            screen.recreate();
            activity = screen.get();
            PresetDocument restored = ReflectionHelpers.getField(activity, "pendingPresetExport");
            assertNotSame(document, restored);
            assertEquals(document.token, restored.token);
            File destination = File.createTempFile("export", ".njpresets", activity.getCacheDir());
            int request = ReflectionHelpers.getStaticField(BackupSyncActivity.class, "REQ_EXPORT_PRESETS");
            activity.onActivityResult(request, save ? Activity.RESULT_OK : Activity.RESULT_CANCELED,
                    new Intent().setData(Uri.fromFile(destination)));
            drainIo();
            assertEquals(save ? encrypted : "", java.nio.file.Files.readString(destination.toPath()));
            assertThrows(IOException.class, () -> document.consume(0));
            assertTrue(destination.delete());
        }
    }

    private void drainIo() throws Exception {
        java.util.concurrent.ExecutorService worker = ReflectionHelpers.getField(activity, "ioExecutor");
        worker.submit(() -> {}).get(10, java.util.concurrent.TimeUnit.SECONDS);
        idle();
    }

    private void stopAndReplayPositive() throws Exception {
        AlertDialog stale = dialog();
        var positive = stale.getButton(DialogInterface.BUTTON_POSITIVE);
        screen.pause().stop();
        assertFalse(stale.isShowing());
        screen.restart().start().resume();
        positive.performClick();
        idle();
        drainIo();
        assertSame(stale, dialog());
    }

    @Test public void dismissedPresetPromptsDoNotShowPasswordErrorsOnResume() throws Exception {
        activity.unlockPresets("unused");
        stopAndReplayPositive();
        PadNamedPresets.create(PadNamedPresets.store(activity), "Alpha", true, new PadLayout());
        var export = new java.util.ArrayList<View>();
        activity.getWindow().getDecorView().findViewsWithText(export,
                activity.getString(R.string.touch_presets_export), View.FIND_VIEWS_WITH_TEXT);
        assertEquals(1, export.size());
        export.get(0).performClick();
        password(dialog().getWindow().getDecorView()).setText("no match");
        stopAndReplayPositive();
    }

    @Test public void stopInvalidatesUnlockAndPreviewEvenIfAnOldClickArrivesOnResume() throws Exception {
        var store = PadNamedPresets.store(activity);
        PadNamedPresets.create(store, "Alpha", true, new PadLayout());
        String encrypted = TouchPresetTransfer.export(store, "password".toCharArray());
        store.edit().clear().commit();
        activity.unlockPresets(encrypted);
        password(dialog().getWindow().getDecorView()).setText("password");
        stopAndReplayPositive();
        activity.showPresetPreview(TouchPresetTransfer.prepare(store, encrypted, "password".toCharArray()));
        stopAndReplayPositive();
        assertTrue(store.getAll().isEmpty());
    }

    private static EditText password(View view) {
        if (view instanceof EditText) return (EditText) view;
        if (view instanceof ViewGroup) {
            ViewGroup group = (ViewGroup) view;
            for (int i = 0; i < group.getChildCount(); i++) {
                EditText child = password(group.getChildAt(i));
                if (child != null) return child;
            }
        }
        return null;
    }

    @Test public void onlyOneMatchingCompletionPromptsThenPreviewsWithoutImport() throws Exception {
        var store = PadNamedPresets.store(activity);
        PadNamedPresets.create(store, "Alpha", true, new PadLayout());
        String encrypted = TouchPresetTransfer.export(store, "password".toCharArray());
        store.edit().clear().putString("unrelated", "untouched").commit();
        var original = store.getAll();
        files.size = encrypted.getBytes(java.nio.charset.StandardCharsets.UTF_8).length;
        choose();
        confirm();
        assertEquals(2, checks);
        assertEquals(2, files.lists);
        assertEquals(files.size, files.queued);
        assertEquals("Backup.NJPRESETS", files.name);
        document.write(encrypted);
        attempt.onTransfersChanged(files.terminal(8, false, "done"));
        assertEquals(0, files.destroyed);
        attempt.onTransfersChanged(files.terminal(7, false, "done"));
        attempt.onTransfersChanged(files.terminal(7, false, "done"));
        idle();
        assertEquals(1, files.destroyed);
        assertThrows(IOException.class, () -> document.consume(0));
        AlertDialog unlock = dialog();
        password(unlock.getWindow().getDecorView()).setText("password");
        confirm();
        drainIo();
        assertTrue(((TextView) dialog().findViewById(android.R.id.message)).getText().toString().contains("Alpha"));
        dialog().cancel();
        idle();
        assertEquals(original, store.getAll());
        assertFalse(unlock.isShowing());
    }
}
