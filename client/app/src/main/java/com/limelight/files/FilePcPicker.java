/** The Files PC buttons in a cancellable dialog for a single foreground operation. */
package com.limelight.files;

import android.app.Activity;
import android.content.ComponentName;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.IBinder;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import androidx.appcompat.app.AlertDialog;

import com.limelight.R;
import com.limelight.binding.PlatformBinding;
import com.limelight.computers.ComputerManagerService;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.http.PairingManager;
import com.limelight.ui.NavigationDialogBuilder;
import com.limelight.utils.UiHelper;

import java.util.LinkedHashMap;
import java.util.Map;
import java.util.concurrent.Executor;
import java.util.function.Consumer;

public final class FilePcPicker implements ServiceConnection {
    private final Activity activity;
    private final Executor worker;
    private final Runnable cancel;
    private final FileTransferViews views;
    private final Map<String, ComputerDetails> computers = new LinkedHashMap<>();
    private ComputerManagerService.ComputerManagerBinder manager;
    private boolean bound;
    private AlertDialog dialog;
    private Consumer<ComputerDetails> pick;

    public FilePcPicker(Activity activity, Executor worker, Runnable cancel) {
        this.activity = activity;
        this.worker = worker;
        this.cancel = cancel;
        views = new FileTransferViews(activity);
    }

    public void show(int title, Consumer<ComputerDetails> pick) {
        this.pick = pick;
        ScrollView scroll = new ScrollView(activity);
        LinearLayout column = new LinearLayout(activity);
        column.setOrientation(LinearLayout.VERTICAL);
        scroll.addView(column);
        views.status = new TextView(activity);
        views.status.setText(R.string.files_checking);
        column.addView(views.status);
        views.pcs = new LinearLayout(activity);
        views.pcs.setOrientation(LinearLayout.VERTICAL);
        column.addView(views.pcs);
        dialog = new NavigationDialogBuilder(activity).setTitle(title).setView(scroll)
                .setNegativeButton(android.R.string.cancel, (d, w) -> cancel.run())
                .setOnCancelListener(d -> cancel.run()).create();
        UiHelper.showDialog(activity, dialog);
        bound = activity.bindService(new Intent(activity, ComputerManagerService.class), this, Activity.BIND_AUTO_CREATE);
        if (!bound) views.status.setText(R.string.error_manager_not_running);
    }

    @Override public void onServiceConnected(ComponentName name, IBinder binder) {
        if (!bound || !(binder instanceof ComputerManagerService.ComputerManagerBinder)) return;
        ComputerManagerService.ComputerManagerBinder candidate = (ComputerManagerService.ComputerManagerBinder) binder;
        worker.execute(() -> {
            boolean ready = candidate.waitForReady();
            activity.runOnUiThread(() -> {
                if (!bound) return;
                views.status.setText(ready ? R.string.files_no_pc : R.string.error_manager_not_running);
                if (!ready) return;
                manager = candidate;
                manager.startPolling(details -> {
                    ComputerDetails copy = new ComputerDetails(details);
                    activity.runOnUiThread(() -> update(copy));
                });
            });
        });
    }

    private void update(ComputerDetails pc) {
        if (!bound || pick == null || pc.uuid == null) return;
        computers.put(pc.uuid, pc);
        boolean online = views.showPcs(computers, (uuid, shown) -> {
            if (pick == null) return;
            Consumer<ComputerDetails> chosen = pick;
            pick = null;
            dialog.dismiss();
            chosen.accept(shown);
        });
        views.status.setVisibility(online ? TextView.GONE : TextView.VISIBLE);
    }

    /** The button may outlive the pairing or address it was drawn for. */
    public HostEndpoint current(ComputerDetails shown) {
        ComputerDetails pc = manager == null ? null : manager.getComputer(shown.uuid);
        if (!matches(shown, pc)) return null;
        return HostEndpoint.of(pc, manager.getUniqueId(), PlatformBinding.getCryptoProvider(activity.getApplicationContext()));
    }

    static boolean matches(ComputerDetails shown, ComputerDetails pc) {
        return pc != null && shown.uuid != null && shown.uuid.equals(pc.uuid)
                && pc.state == ComputerDetails.State.ONLINE && pc.pairState == PairingManager.PairState.PAIRED
                && pc.caps.has(HostCapabilities.Feature.NATIVE_API) && !HostEndpoint.endpointChanged(shown, pc);
    }

    @Override public void onServiceDisconnected(ComponentName name) {
        manager = null;
        cancel.run();
    }

    public void close() {
        pick = null;
        if (dialog != null) dialog.dismiss();
        if (manager != null) manager.stopPolling();
        manager = null;
        if (bound) activity.unbindService(this);
        bound = false;
    }
}
