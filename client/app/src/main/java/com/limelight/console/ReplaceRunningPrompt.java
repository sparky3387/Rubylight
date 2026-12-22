package com.limelight.console;

import android.app.Activity;
import android.content.Context;
import android.content.DialogInterface;

import androidx.appcompat.app.AlertDialog;

import com.limelight.R;
import com.limelight.computers.GameAction;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;

import java.util.function.Consumer;

/**
 * What tapping a game asks while another game runs on the same PC: "Resume X", "Close X and start Y" or
 * Cancel. Starting replaces the running game, so unsaved progress there is lost; focus therefore starts on
 * Resume (or on Cancel when nothing can be resumed), never on the button that destroys it.
 */
final class ReplaceRunningPrompt {
    /** What the screen asking does with the answer. */
    interface Screen {
        HostFeed feed();

        GameDetailModel currentModel(ComputerDetails pc);

        void start(NvApp app, ComputerDetails computer);

        void resume(NvApp running, ComputerDetails computer);

        /** Closes the game on the PC; {@code onDone} learns on any thread whether it is closed. */
        void close(NvApp running, ComputerDetails computer, Consumer<Boolean> onDone);

        /** Another game than the one named runs now: the screen reads the PC again. */
        void reload();
    }

    /** The prompt for {@code plan}, acting on what the PC runs when it is answered. {@code activity} is the screen's own. */
    static AlertDialog ask(Activity activity, PlayPlan plan, GameDetailModel page, NvApp app, Screen screen) {
        ReplaceRunningPrompt prompt = new ReplaceRunningPrompt(activity, plan, page, app, screen);
        return build(activity, plan.runningTitle, page.title, plan.canResume ? prompt::resume : null, prompt::replace);
    }

    private final Activity activity;
    private final PlayPlan plan;
    private final GameDetailModel page;
    private final NvApp app, running;
    private final Screen screen;
    private final GameAction shown;

    private ReplaceRunningPrompt(Activity activity, PlayPlan plan, GameDetailModel page, NvApp app, Screen screen) {
        this.activity = activity;
        this.plan = plan;
        this.page = page;
        this.app = app;
        this.running = plan.runningApp();
        this.screen = screen;
        this.shown = new GameAction(screen.feed().host(page.hostUuid), screen.feed().binder());
    }

    /** Recheck both games. Closing the old game can itself take long enough for a new poll to arrive. */
    private ComputerDetails checked(boolean replace) {
        if (activity.isFinishing() || activity.isDestroyed()) return null;
        ComputerDetails pc = screen.feed().host(page.hostUuid);
        int issue = shown.problem(pc, screen.feed().binder(), replace);
        if (issue == 0) {
            GameDetailModel current = screen.currentModel(pc);
            PlayPlan.Check check = PlayPlan.recheck(running, pc.runningGameId, pc.runningGameUuid);
            if (current == null || !page.hostUuid.equals(current.hostUuid)
                    || check == PlayPlan.Check.CHANGED || check == PlayPlan.Check.GONE && !replace
                    || pc.hasRunningGame() && !shown.sameSession(pc)
                    || plan.runningTitle != null && current.otherRunningTitle != null
                    && !GameAction.sameApp(running, CoverLoaders.appOf(current.otherRunningTitle,
                            current.otherRunningAppId, current.otherRunningSource))) {
                issue = R.string.library_replace_changed;
            } else if (replace && (!current.canStart() || !GameAction.sameApp(page.app(), current.app()))) {
                issue = R.string.startup_app_missing;
            }
        }
        if (GameAction.allowed(activity, issue)) return pc;
        screen.reload();
        return null;
    }

    private void resume() {
        ComputerDetails pc = checked(false);
        if (pc != null) screen.resume(running, pc);
    }

    private void replace() {
        ComputerDetails computer = checked(true);
        if (computer == null) return;
        if (computer.hasRunningGame() && plan.closeNatively) {
            // Like Close game: through the native API, and only a closed game is followed by the start.
            screen.close(running, computer, closed -> {
                if (closed) {
                    activity.runOnUiThread(() -> {
                        ComputerDetails current = checked(true);
                        if (current != null) screen.start(app, current);
                    });
                }
            });
            return;
        }
        // Gone already, or the classic quit: the connection quits what runs, then starts.
        screen.start(app, computer);
    }

    /**
     * {@code resume} is null when the running game cannot be resumed from here; the button is left out.
     * {@code running} is null when the PC does not say which game runs; the prompt then does without its name.
     */
    static AlertDialog build(Context context, String running, String starting, Runnable resume, Runnable replace) {
        androidx.appcompat.app.AlertDialog.Builder builder = new com.limelight.ui.NavigationDialogBuilder(context).startOnCancel()
                .setMessage(running == null ? context.getString(R.string.library_replace_message, starting)
                        : context.getString(R.string.library_replace_message_running, running, starting))
                .setPositiveButton(running == null ? context.getString(R.string.library_replace_confirm)
                                : context.getString(R.string.library_replace_close_start, running, starting),
                        (dialog, which) -> replace.run())
                .setNegativeButton(android.R.string.cancel, null);
        if (resume != null) {
            builder.setNeutralButton(context.getString(R.string.library_replace_resume, running),
                    (dialog, which) -> resume.run());
        }
        AlertDialog dialog = builder.create();
        dialog.setOnShowListener(shown -> dialog.getButton(
                resume != null ? DialogInterface.BUTTON_NEUTRAL : DialogInterface.BUTTON_NEGATIVE).requestFocus());
        return dialog;
    }
}
