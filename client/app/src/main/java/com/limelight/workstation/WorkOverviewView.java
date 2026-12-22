/** Overview tab for a live Nightjar Work destination: readiness, members and primary actions. */
package com.limelight.workstation;

import android.content.Context;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.LinearLayout;
import android.widget.TextView;

import androidx.annotation.NonNull;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;
import com.limelight.ui.WrapRow;

/**
 * Shows readiness, controller and viewer membership, the local biometric/PIN notice and the
 * primary Start / Resume / Continue here / Watch actions. It never starts a workstation merely
 * by being rendered; only an explicit tap on a primary action asks the host.
 */
public final class WorkOverviewView extends LinearLayout {
    private final WorkHostState state;
    private final TextView readinessView;
    private final TextView controllerView;
    private final TextView viewersView;
    private final TextView noticeView;
    private final TextView workspaceHeading;
    private final LinearLayout workspaceSlot;
    private final TextView workspaceHint;
    private final TextView statusMessageView;
    private final WorkViewersView viewerManagement;
    private final WorkBrowserInviteView browserInvite;
    private final MaterialButton primaryButton;
    private final MaterialButton watchButton;
    private final MaterialButton handoffButton;
    private final MaterialButton refreshButton;

    public WorkOverviewView(@NonNull Context context, @NonNull WorkHostState state) {
        super(context);
        this.state = state;
        setOrientation(VERTICAL);
        setClipChildren(false);
        setClipToPadding(false);
        setSaveEnabled(false);
        setSaveFromParentEnabled(false);
        setPadding(0, WorkStyle.dp(context, 8), 0, WorkStyle.dp(context, 12));

        readinessView = WorkStyle.sectionTitle(context,
                context.getString(R.string.ws_overview_readiness_title));
        addView(readinessView, new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        controllerView = WorkStyle.text(context, "");
        WorkStyle.addWithTopMargin(this, controllerView, 6);
        viewersView = WorkStyle.supporting(context, "");
        WorkStyle.addWithTopMargin(this, viewersView, 4);

        noticeView = WorkStyle.supporting(context, "");
        noticeView.setPadding(WorkStyle.dp(context, 10), WorkStyle.dp(context, 8),
                WorkStyle.dp(context, 10), WorkStyle.dp(context, 8));
        noticeView.setBackground(WorkStyle.rounded(context, WorkStyle.surfaceVariant(context),
                WorkStyle.accent(context), 10, 1));
        noticeView.setTextColor(WorkStyle.onSurface(context));
        WorkStyle.addWithTopMargin(this, noticeView, 10);

        WrapRow actions = new WrapRow(context);
        actions.setPadding(0, WorkStyle.dp(context, 4), 0, 0);
        primaryButton = WorkStyle.button(context,
                context.getString(R.string.ws_overview_start), true);
        primaryButton.setId(View.generateViewId());
        actions.addView(primaryButton);
        watchButton = WorkStyle.button(context,
                context.getString(R.string.ws_overview_watch), false);
        watchButton.setId(View.generateViewId());
        LayoutParams watchParams = new LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        watchParams.setMarginStart(WorkStyle.dp(context, 8));
        actions.addView(watchButton, watchParams);
        addView(actions, new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        WrapRow secondary = new WrapRow(context);
        handoffButton = WorkStyle.smallButton(context,
                context.getString(R.string.ws_overview_handoff), false);
        handoffButton.setId(View.generateViewId());
        secondary.addView(handoffButton);
        refreshButton = WorkStyle.smallButton(context,
                context.getString(R.string.ws_overview_check_readiness), false);
        refreshButton.setId(View.generateViewId());
        LayoutParams refreshParams = new LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        refreshParams.setMarginStart(WorkStyle.dp(context, 8));
        secondary.addView(refreshButton, refreshParams);
        WorkStyle.addWithTopMargin(this, secondary, 8);

        statusMessageView = WorkStyle.supporting(context, "");
        statusMessageView.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        WorkStyle.addWithTopMargin(this, statusMessageView, 8);

        viewerManagement = new WorkViewersView(context, state);
        WorkStyle.addWithTopMargin(this, viewerManagement, 4);

        browserInvite = new WorkBrowserInviteView(context, state, this::render);
        WorkStyle.addWithTopMargin(this, browserInvite, 8);

        workspaceHeading = WorkStyle.sectionTitle(context,
                context.getString(R.string.ws_overview_recent_workspaces));
        WorkStyle.addWithTopMargin(this, workspaceHeading, 12);
        workspaceHint = WorkStyle.supporting(context,
                context.getString(R.string.ws_overview_recent_workspaces_hint));
        addView(workspaceHint, new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        workspaceSlot = new LinearLayout(context);
        workspaceSlot.setOrientation(VERTICAL);
        workspaceSlot.setSaveEnabled(false);
        workspaceSlot.setSaveFromParentEnabled(false);
        addView(workspaceSlot, new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        primaryButton.setOnClickListener(v -> {
            if (!state.hasStatus() || state.isEnded()) {
                state.start();
            } else if (state.isDetached()) {
                state.resume();
            } else if (state.hasAttachment()) {
                state.disconnect();
            } else if (state.grants().control) {
                state.handoff();
            } else {
                state.watch();
            }
        });
        watchButton.setOnClickListener(v -> state.watch());
        handoffButton.setOnClickListener(v -> {
            WorkHostState.AttachmentIdentity confirmed = state.currentAttachmentIdentity();
            WorkLifecycleDialogs.confirmHandoff(getContext(), () -> state.releaseControl(confirmed));
        });
        refreshButton.setOnClickListener(v -> state.refreshStatus());

        render();
    }

    /** Updates the existing controls in place; the workspace slot stays mounted for its panel. */
    public void render() {
        Context context = getContext();
        if (!state.hasStatus()) {
            readinessView.setText(context.getString(R.string.ws_overview_readiness_format,
                    context.getString(R.string.ws_overview_readiness_not_checked)));
        } else {
            String phase = state.phase();
            String label;
            if ("active".equals(phase)) {
                label = context.getString(state.isReady()
                        ? R.string.ws_overview_readiness_active_ready
                        : R.string.ws_overview_readiness_active_not_ready);
            } else if ("detached".equals(phase)) {
                label = context.getString(R.string.ws_overview_readiness_detached);
            } else if ("blocked".equals(phase)) {
                label = context.getString(R.string.ws_overview_readiness_blocked);
            } else if ("ended".equals(phase)) {
                label = context.getString(R.string.ws_overview_readiness_ended);
            } else {
                label = context.getString(R.string.ws_overview_readiness_phase, phase);
            }
            readinessView.setText(context.getString(R.string.ws_overview_readiness_format, label));
        }

        WorkHostState.Member controller = state.controller();
        controllerView.setText(controller == null
                ? context.getString(R.string.ws_overview_controller_none)
                : context.getString(R.string.ws_overview_controller_format,
                        controller.device.isEmpty()
                                ? context.getString(R.string.ws_overview_unknown_device)
                                : controller.device));
        String viewersValue;
        if (state.viewers().isEmpty()) {
            viewersValue = context.getString(R.string.ws_overview_none);
        } else {
            StringBuilder viewerList = new StringBuilder();
            for (int i = 0; i < state.viewers().size(); i++) {
                if (i > 0) viewerList.append(", ");
                WorkHostState.Member viewer = state.viewers().get(i);
                viewerList.append(viewer.device.isEmpty()
                        ? context.getString(R.string.ws_overview_unknown_device)
                        : viewer.device);
            }
            viewersValue = viewerList.toString();
        }
        viewersView.setText(context.getString(R.string.ws_overview_viewers_format, viewersValue));

        WorkHostState.Grants grants = state.grants();
        noticeView.setText(context.getString(grants.approvalRequired
                ? R.string.ws_overview_notice_approval
                : R.string.ws_overview_notice_biometric));

        boolean primaryIsWatch = false;
        if (!state.hasStatus() || state.isEnded()) {
            primaryButton.setText(context.getString(R.string.ws_overview_start));
        } else if (state.isDetached()) {
            primaryButton.setText(context.getString(R.string.ws_files_resume));
        } else if (state.hasAttachment()) {
            primaryButton.setText(context.getString(R.string.ws_toolbar_disconnect));
        } else if (grants.control) {
            primaryButton.setText(context.getString(R.string.ws_toolbar_continue_here));
        } else {
            primaryButton.setText(context.getString(R.string.ws_overview_watch));
            primaryIsWatch = true;
        }
        boolean showWatch = state.hasStatus() && !state.isEnded() && !state.isDetached()
                && !state.hasAttachment() && !primaryIsWatch;
        watchButton.setVisibility(showWatch ? View.VISIBLE : View.GONE);
        watchButton.setEnabled(showWatch);
        handoffButton.setVisibility(state.canReleaseControl() ? View.VISIBLE : View.GONE);
        handoffButton.setEnabled(state.canReleaseControl());

        viewerManagement.render();
        browserInvite.render();
        String message = state.lastError() != null ? state.lastError()
                : state.lastMessage() != null ? state.lastMessage() : "";
        statusMessageView.setText(message);
        statusMessageView.setVisibility(message.isEmpty() ? View.GONE : View.VISIBLE);
        statusMessageView.setTextColor(state.lastError() != null
                ? WorkStyle.accent(context) : WorkStyle.onSurfaceVariant(context));

        workspaceHint.setVisibility(workspaceSlot.getChildCount() == 0 ? View.VISIBLE : View.GONE);
        requestLayout();
    }

    /** Mounts a live WorkspacePanel inside the overview without replacing the surrounding controls. */
    public void setWorkspacePanel(View panel) {
        if (panel != null && panel.getParent() == workspaceSlot
                && workspaceSlot.getChildCount() == 1 && workspaceSlot.getChildAt(0) == panel) {
            workspaceHint.setVisibility(View.GONE);
            return;
        }
        workspaceSlot.removeAllViews();
        if (panel != null) {
            if (panel.getParent() instanceof ViewGroup) {
                ((ViewGroup) panel.getParent()).removeView(panel);
            }
            workspaceSlot.addView(panel, new LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        }
        workspaceHint.setVisibility(workspaceSlot.getChildCount() == 0 ? View.VISIBLE : View.GONE);
    }

    public void clearWorkspacePanel() {
        setWorkspacePanel(null);
    }

    public LinearLayout workspaceSlot() { return workspaceSlot; }
    public MaterialButton primaryButton() { return primaryButton; }
    public MaterialButton watchButton() { return watchButton; }
    public MaterialButton handoffButton() { return handoffButton; }
    public MaterialButton refreshButton() { return refreshButton; }
    public TextView readinessView() { return readinessView; }
    public TextView controllerView() { return controllerView; }
    public TextView viewersView() { return viewersView; }
    public TextView noticeView() { return noticeView; }
    public TextView statusMessageView() { return statusMessageView; }
    WorkViewersView viewerManagement() { return viewerManagement; }
}
