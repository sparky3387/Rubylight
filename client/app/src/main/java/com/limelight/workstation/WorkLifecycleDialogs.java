/** Confirmed lifecycle, handoff, transfer and consent dialogs for Nightjar Work. */
package com.limelight.workstation;

import android.content.Context;
import android.content.DialogInterface;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;
import androidx.appcompat.app.AlertDialog;

import com.limelight.R;
import com.limelight.ui.NavigationDialogBuilder;

import java.util.List;

/**
 * Destructive or consent-sensitive Work actions always pass through an explicit confirmation.
 * The End workstation and Restart workstation dialogs keep Cancel focused by default and never
 * blur the surface behind them.
 */
public final class WorkLifecycleDialogs {
    public static final String CANCEL = "Cancel";
    public static final String RESTART = "Restart workstation";
    public static final String END = "End workstation";
    public static final String CONTINUE = "Continue";
    public static final String TRANSFER = "Transfer";
    public static final String ACCEPT = "Accept";
    public static final String RESUME = "Resume";

    private WorkLifecycleDialogs() {
    }

    /** Restart stops and restarts the listed workstation apps; it never reboots the PC. */
    public static AlertDialog confirmRestart(@NonNull Context context,
                                             @Nullable List<String> affectedApps,
                                             @NonNull Runnable onConfirm) {
        StringBuilder message = new StringBuilder();
        message.append(context.getString(R.string.ws_dialog_restart_message_intro));
        if (affectedApps != null && !affectedApps.isEmpty()) {
            StringBuilder list = new StringBuilder();
            for (int i = 0; i < affectedApps.size(); i++) {
                if (i > 0) list.append(", ");
                list.append(affectedApps.get(i));
            }
            message.append("\n\n").append(context.getString(
                    R.string.ws_dialog_restart_affected_apps, list.toString()));
        } else {
            message.append("\n\n").append(context.getString(R.string.ws_dialog_restart_no_apps));
        }
        return confirm(context, context.getString(R.string.ws_dialog_restart_title),
                message.toString(), context.getString(R.string.ws_toolbar_restart), onConfirm);
    }

    /** End signs the workstation out and can lose unsaved documents; Cancel is the default. */
    public static AlertDialog confirmEnd(@NonNull Context context, @NonNull Runnable onConfirm) {
        return confirm(context, context.getString(R.string.ws_dialog_end_title),
                context.getString(R.string.ws_dialog_end_message),
                context.getString(R.string.ws_toolbar_end), onConfirm);
    }

    /** Releases control so another granted device can take over while work and viewers stay. */
    public static AlertDialog confirmHandoff(@NonNull Context context, @NonNull Runnable onConfirm) {
        return confirm(context, context.getString(R.string.ws_dialog_handoff_title),
                context.getString(R.string.ws_dialog_handoff_message),
                context.getString(R.string.ws_dialog_continue), onConfirm);
    }

    /** Explicit app transfer confirmation; it warns that the original window may change or close. */
    public static AlertDialog confirmTransfer(@NonNull Context context, long appId,
                                              long targetPresentation, @NonNull Runnable onConfirm) {
        return confirm(context, context.getString(R.string.ws_dialog_transfer_title),
                context.getString(R.string.ws_dialog_transfer_message, appId, targetPresentation),
                context.getString(R.string.ws_dialog_transfer_action), onConfirm);
    }

    /** Switching to the full desktop while viewers watch requires explicit confirmation and disconnects them. */
    public static AlertDialog confirmViewerSharing(@NonNull Context context, int viewerCount,
                                                   @NonNull Runnable onConfirm) {
        String message = context.getResources().getQuantityString(
                R.plurals.ws_confirm_desktop_message, viewerCount, viewerCount);
        return confirm(context, context.getString(R.string.ws_confirm_desktop_title), message,
                context.getString(R.string.ws_confirm_desktop_disconnect), onConfirm);
    }

    /** Explicit consent for a new file offer or a resumed transfer. */
    public static AlertDialog confirmFileTransfer(@NonNull Context context, @NonNull String name,
                                                  boolean resuming, @NonNull Runnable onConfirm) {
        String title = context.getString(resuming
                ? R.string.ws_dialog_file_resume_title : R.string.ws_dialog_file_accept_title);
        String message = context.getString(resuming
                ? R.string.ws_dialog_file_resume_message
                : R.string.ws_dialog_file_accept_message, name);
        String positive = context.getString(resuming
                ? R.string.ws_files_resume : R.string.ws_files_accept);
        return confirm(context, title, message, positive, onConfirm);
    }

    private static AlertDialog confirm(Context context, String title, String message,
                                       String positive, Runnable onConfirm) {
        AlertDialog dialog = new NavigationDialogBuilder(context)
                .setTitle(title)
                .setMessage(message)
                .setPositiveButton(positive, (d, which) -> onConfirm.run())
                .setNegativeButton(context.getString(R.string.ws_dialog_cancel), (d, which) -> { })
                .create();
        dialog.setOnShowListener(d -> {
            // Cancel is the safe default for a stray controller or keyboard confirmation.
            dialog.getButton(DialogInterface.BUTTON_NEGATIVE).requestFocus();
        });
        dialog.show();
        return dialog;
    }
}
