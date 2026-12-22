/** Compact, auto-hiding, zero-blur toolbar for a live Nightjar Work destination. */
package com.limelight.workstation;

import android.content.Context;
import android.content.res.ColorStateList;
import android.graphics.Typeface;
import android.os.Handler;
import android.os.Looper;
import android.text.TextUtils;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.TextView;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;
import com.limelight.ui.AppTheme;

import java.util.ArrayList;
import java.util.List;

/**
 * Work controls stay reachable by touch and controller on phones, foldables, tablets, TV and
 * handhelds. The secondary action row auto-hides after a short idle period while the local input
 * release and indicators remain visible. Surfaces are opaque and never use blur.
 */
public final class WorkToolbar extends LinearLayout {
    private static final long AUTO_HIDE_DELAY_MS = 4000L;

    /** Parent hook for opening the shared window/display switcher strip and agent preemption. */
    public interface Callbacks {
        void onToggleWindowSwitcher();
        /** Called when the user clicks the one-click Take over chip to preempt the AI agent. */
        default void onAgentTakeOver() { }
        /** Called when the user explicitly requests pausing the AI agent. */
        default void onAgentPause() { }
    }

    private static final int AGENT_VISUAL_INACTIVE = 0;
    private static final int AGENT_VISUAL_ACTIVE = 1;
    private static final int AGENT_VISUAL_PAUSED = 2;

    private final WorkHostState state;
    private final Callbacks callbacks;
    @Nullable private final Handler handler;
    private final Runnable autoHide = this::hideControls;

    private final LinearLayout compactRow;
    private final MaterialButton releaseButton;
    private final TextView agentBadge;
    private final MaterialButton agentTakeOverButton;
    private final MaterialButton agentFeedToggleButton;
    private final LinearLayout agentFeedContainer;
    private final MaterialButton toggleButton;
    private final TextView sharingIndicator;
    private final TextView recordingIndicator;
    private final TextView audienceIndicator;
    private final HorizontalScrollView controlsScroll;
    private final LinearLayout controlsRow;
    private final MaterialButton switcherButton;
    private final MaterialButton continueButton;
    private final MaterialButton disconnectButton;
    private final MaterialButton restartButton;
    private final MaterialButton endButton;
    private boolean autoHidden;
    private boolean agentFeedExpanded;
    private int lastAgentVisualState = -1;
    private boolean lastHighContrast;
    @Nullable private Runnable agentTakeOverHandler;
    @Nullable private Runnable agentPauseHandler;

    public WorkToolbar(@NonNull Context context, @NonNull WorkHostState state,
                       @NonNull Callbacks callbacks) {
        super(context);
        this.state = state;
        this.callbacks = callbacks;
        setOrientation(VERTICAL);
        setBackground(WorkStyle.rounded(context, WorkStyle.surface(context),
                WorkStyle.separator(context), 12, 1));
        setPadding(WorkStyle.dp(context, 8), WorkStyle.dp(context, 6),
                WorkStyle.dp(context, 8), WorkStyle.dp(context, 6));
        setSaveEnabled(false);
        setSaveFromParentEnabled(false);
        setFocusable(false);
        setDescendantFocusability(FOCUS_AFTER_DESCENDANTS);
        Looper looper = Looper.getMainLooper();
        handler = looper == null ? null : new Handler(looper);

        compactRow = WorkStyle.row(context);
        releaseButton = WorkStyle.smallButton(context,
                context.getString(R.string.ws_toolbar_release_input), true);
        releaseButton.setId(View.generateViewId());
        releaseButton.setContentDescription(
                context.getString(R.string.ws_toolbar_release_input_desc));
        releaseButton.setOnClickListener(v -> {
            state.releaseLocalInput();
            render();
        });
        compactRow.addView(releaseButton);

        agentBadge = WorkStyle.text(context,
                context.getString(R.string.ws_toolbar_agent_active));
        agentBadge.setId(View.generateViewId());
        agentBadge.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        agentBadge.setTypeface(AppTheme.uiTypeface(context, true, Typeface.DEFAULT_BOLD));
        agentBadge.setSingleLine(true);
        agentBadge.setEllipsize(TextUtils.TruncateAt.END);
        agentBadge.setGravity(Gravity.CENTER_VERTICAL);
        agentBadge.setPadding(WorkStyle.dp(context, 10), WorkStyle.dp(context, 6),
                WorkStyle.dp(context, 10), WorkStyle.dp(context, 6));
        agentBadge.setFocusable(false);
        agentBadge.setVisibility(View.GONE);
        LayoutParams agentBadgeParams = new LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        agentBadgeParams.setMarginStart(WorkStyle.dp(context, 6));
        compactRow.addView(agentBadge, agentBadgeParams);

        agentTakeOverButton = WorkStyle.smallButton(context,
                context.getString(R.string.ws_toolbar_agent_take_over), false);
        agentTakeOverButton.setId(View.generateViewId());
        agentTakeOverButton.setContentDescription(
                context.getString(R.string.ws_toolbar_agent_take_over_desc));
        agentTakeOverButton.setVisibility(View.GONE);
        agentTakeOverButton.setOnClickListener(v -> {
            Runnable handler = agentTakeOverHandler;
            if (handler != null) {
                handler.run();
            } else {
                callbacks.onAgentTakeOver();
            }
        });
        LayoutParams takeOverParams = new LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        takeOverParams.setMarginStart(WorkStyle.dp(context, 6));
        compactRow.addView(agentTakeOverButton, takeOverParams);

        agentFeedToggleButton = WorkStyle.smallButton(context,
                context.getString(R.string.ws_toolbar_agent_actions), false);
        agentFeedToggleButton.setId(View.generateViewId());
        agentFeedToggleButton.setContentDescription(
                context.getString(R.string.ws_toolbar_agent_actions_desc));
        agentFeedToggleButton.setVisibility(View.GONE);
        agentFeedToggleButton.setOnClickListener(v -> setAgentFeedExpanded(!agentFeedExpanded));
        LayoutParams feedToggleParams = new LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        feedToggleParams.setMarginStart(WorkStyle.dp(context, 6));
        compactRow.addView(agentFeedToggleButton, feedToggleParams);

        toggleButton = WorkStyle.smallButton(context,
                context.getString(R.string.ws_toolbar_hide_controls), false);
        toggleButton.setId(View.generateViewId());
        toggleButton.setOnClickListener(v -> {
            if (autoHidden) showControls(); else hideControls();
        });
        toggleButton.setOnFocusChangeListener((v, hasFocus) -> {
            if (hasFocus && autoHidden) showControls();
        });
        LayoutParams toggleParams = new LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        toggleParams.setMarginStart(WorkStyle.dp(context, 6));
        compactRow.addView(toggleButton, toggleParams);

        sharingIndicator = WorkStyle.supporting(context,
                context.getString(R.string.ws_toolbar_not_sharing));
        sharingIndicator.setSingleLine(true);
        LayoutParams indicatorParams = new LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        indicatorParams.setMarginStart(WorkStyle.dp(context, 8));
        compactRow.addView(sharingIndicator, indicatorParams);

        recordingIndicator = WorkStyle.supporting(context,
                context.getString(R.string.ws_toolbar_not_recording));
        recordingIndicator.setSingleLine(true);
        LayoutParams recordingParams = new LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        recordingParams.setMarginStart(WorkStyle.dp(context, 6));
        compactRow.addView(recordingIndicator, recordingParams);

        audienceIndicator = WorkStyle.supporting(context,
                context.getString(R.string.ws_toolbar_audience_count, 0));
        audienceIndicator.setSingleLine(true);
        LayoutParams audienceParams = new LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        audienceParams.setMarginStart(WorkStyle.dp(context, 6));
        compactRow.addView(audienceIndicator, audienceParams);
        HorizontalScrollView compactScroll = new HorizontalScrollView(context);
        compactScroll.setHorizontalScrollBarEnabled(false);
        compactScroll.setHorizontalFadingEdgeEnabled(true);
        compactScroll.setFadingEdgeLength(WorkStyle.dp(context, 16));
        compactScroll.setFocusable(false);
        compactScroll.setSaveEnabled(false);
        compactScroll.addView(compactRow, new HorizontalScrollView.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        addView(compactScroll, new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        agentFeedContainer = new LinearLayout(context);
        agentFeedContainer.setId(View.generateViewId());
        agentFeedContainer.setOrientation(VERTICAL);
        agentFeedContainer.setPadding(WorkStyle.dp(context, 10), WorkStyle.dp(context, 6),
                WorkStyle.dp(context, 10), WorkStyle.dp(context, 6));
        agentFeedContainer.setSaveEnabled(false);
        agentFeedContainer.setSaveFromParentEnabled(false);
        agentFeedContainer.setFocusable(false);
        agentFeedContainer.setVisibility(View.GONE);
        LayoutParams feedParams = new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        feedParams.topMargin = WorkStyle.dp(context, 6);
        addView(agentFeedContainer, feedParams);

        controlsScroll = new HorizontalScrollView(context);
        controlsScroll.setHorizontalScrollBarEnabled(false);
        controlsScroll.setHorizontalFadingEdgeEnabled(true);
        controlsScroll.setFadingEdgeLength(WorkStyle.dp(context, 16));
        controlsScroll.setFocusable(false);
        controlsScroll.setSaveEnabled(false);
        controlsRow = new LinearLayout(context);
        controlsRow.setOrientation(HORIZONTAL);
        controlsRow.setGravity(Gravity.CENTER_VERTICAL);
        controlsRow.setSaveEnabled(false);
        controlsRow.setSaveFromParentEnabled(false);
        controlsRow.setPadding(0, WorkStyle.dp(context, 6), 0, 0);

        switcherButton = addControl(context.getString(R.string.ws_toolbar_switch_window), false);
        switcherButton.setOnClickListener(v -> callbacks.onToggleWindowSwitcher());
        continueButton = addControl(context.getString(R.string.ws_toolbar_continue_here), true);
        continueButton.setOnClickListener(v -> {
            if (!state.hasStatus() || state.isEnded()) {
                state.start();
            } else if (state.isDetached()) {
                state.resume();
            } else if (state.hasAttachment()) {
                WorkHostState.AttachmentIdentity confirmed = state.currentAttachmentIdentity();
                WorkLifecycleDialogs.confirmHandoff(getContext(),
                        () -> state.releaseControl(confirmed));
            } else if (state.grants().control) {
                state.handoff();
            } else {
                state.watch();
            }
        });
        disconnectButton = addControl(context.getString(R.string.ws_toolbar_disconnect), false);
        disconnectButton.setContentDescription(
                context.getString(R.string.ws_toolbar_disconnect_desc));
        disconnectButton.setOnClickListener(v -> state.disconnect());
        restartButton = addControl(context.getString(R.string.ws_toolbar_restart), false);
        restartButton.setOnClickListener(v -> {
            List<String> affected = new ArrayList<>();
            for (WorkHostState.App app : state.apps()) {
                affected.add(getContext().getString(R.string.ws_apps_item_id, app.appId));
            }
            if (affected.isEmpty() && state.appCount() > 0) {
                affected.add(getContext().getString(
                        R.string.ws_apps_reported_by_host, state.appCount()));
            }
            WorkLifecycleDialogs.confirmRestart(getContext(), affected, () -> state.restart(true));
        });
        endButton = addControl(context.getString(R.string.ws_toolbar_end), false);
        endButton.setOnClickListener(v ->
                WorkLifecycleDialogs.confirmEnd(getContext(), () -> state.end(true)));

        controlsScroll.addView(controlsRow, new HorizontalScrollView.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        addView(controlsScroll, new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        setOnFocusChangeListener((v, hasFocus) -> {
            if (hasFocus) {
                showControls();
            } else if (!controlsRow.hasFocus()) {
                scheduleAutoHide();
            }
        });
        render();
        scheduleAutoHide();
    }

    private MaterialButton addControl(String label, boolean primary) {
        MaterialButton button = WorkStyle.smallButton(getContext(), label, primary);
        button.setId(View.generateViewId());
        button.setOnFocusChangeListener((v, hasFocus) -> {
            if (hasFocus) {
                showControls();
            } else if (!controlsRow.hasFocus()) {
                scheduleAutoHide();
            }
        });
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        params.setMarginEnd(WorkStyle.dp(getContext(), 6));
        controlsRow.addView(button, params);
        return button;
    }

    /** Updates indicators and labels without touching visibility or blur. */
    public void render() {
        Context context = getContext();
        sharingIndicator.setText(state.isSharing()
                ? context.getString(R.string.ws_toolbar_sharing_count, state.audienceCount())
                : context.getString(R.string.ws_toolbar_not_sharing));
        sharingIndicator.setTextColor(state.isSharing()
                ? WorkStyle.accentInk(context) : WorkStyle.onSurfaceVariant(context));
        boolean recording = state.isRecording() || state.isMicrophoneActive();
        recordingIndicator.setText(context.getString(
                recording ? R.string.ws_toolbar_recording : R.string.ws_toolbar_not_recording));
        recordingIndicator.setContentDescription(context.getString(recording
                ? (state.isMicrophoneActive()
                        ? R.string.ws_toolbar_mic_recording_desc
                        : R.string.ws_toolbar_recording_desc)
                : R.string.ws_toolbar_mic_off_desc));
        recordingIndicator.setTextColor(recording
                ? WorkStyle.accentInk(context) : WorkStyle.onSurfaceVariant(context));
        audienceIndicator.setText(context.getString(R.string.ws_toolbar_audience_count,
                state.audienceCount()));
        releaseButton.setText(context.getString(state.isInputReleased()
                ? R.string.ws_toolbar_input_released : R.string.ws_toolbar_release_input));
        boolean canContinue = state.hasAttachment() ? state.canReleaseControl() : state.grants().control;
        continueButton.setVisibility(canContinue ? View.VISIBLE : View.GONE);
        String continueLabel;
        if (!state.hasStatus() || state.isEnded()) {
            continueLabel = context.getString(R.string.ws_overview_start);
        } else if (state.isDetached()) {
            continueLabel = context.getString(R.string.ws_files_resume);
        } else if (state.hasAttachment()) {
            continueLabel = context.getString(R.string.ws_overview_handoff);
        } else {
            continueLabel = context.getString(R.string.ws_toolbar_continue_here);
        }
        continueButton.setText(continueLabel);
        toggleButton.setText(context.getString(autoHidden
                ? R.string.ws_toolbar_show_controls : R.string.ws_toolbar_hide_controls));
        renderAgentHud(context);
    }

    private void renderAgentHud(Context context) {
        WorkHostState.AgentHudInfo hud = state.agentHud();
        boolean showAgent = hud.active() || hud.paused();
        boolean paused = hud.paused();
        boolean highContrast = AppTheme.isHighContrast(context);
        int visualState = !showAgent
                ? AGENT_VISUAL_INACTIVE
                : (paused ? AGENT_VISUAL_PAUSED : AGENT_VISUAL_ACTIVE);

        if (visualState != lastAgentVisualState || highContrast != lastHighContrast) {
            lastAgentVisualState = visualState;
            lastHighContrast = highContrast;
            if (!showAgent) {
                setBackground(WorkStyle.rounded(context, WorkStyle.surface(context),
                        WorkStyle.separator(context), 12, 1));
            } else {
                int border = WorkStyle.agentBorder(context, paused);
                int fill = WorkStyle.agentFill(context, paused);
                int rim = WorkStyle.agentRim(context, paused);
                int ink = WorkStyle.agentInk(context, paused);
                setBackground(WorkStyle.rounded(context, WorkStyle.surface(context),
                        border, 12, 2));
                agentBadge.setBackground(WorkStyle.rounded(context, fill, rim, 8, 1));
                agentBadge.setTextColor(ink);
                styleAgentChip(agentTakeOverButton, context, paused);
                styleAgentToggleChip(agentFeedToggleButton, context, paused);
                agentFeedContainer.setBackground(WorkStyle.rounded(context, fill, rim, 8, 1));
            }
        }

        if (!showAgent) {
            agentFeedExpanded = false;
            agentBadge.setVisibility(View.GONE);
            agentTakeOverButton.setVisibility(View.GONE);
            agentFeedToggleButton.setVisibility(View.GONE);
            agentFeedContainer.setVisibility(View.GONE);
            agentFeedContainer.removeAllViews();
            return;
        }

        String badgeText;
        if (paused) {
            badgeText = context.getString(R.string.ws_toolbar_agent_paused);
        } else if (!hud.takeoverHotkey().isEmpty()) {
            badgeText = context.getString(
                    R.string.ws_toolbar_agent_active_hotkey, hud.takeoverHotkey());
        } else {
            badgeText = context.getString(R.string.ws_toolbar_agent_active);
        }
        agentBadge.setText(badgeText);
        agentBadge.setContentDescription(badgeText);
        agentBadge.setVisibility(View.VISIBLE);
        // Only show the one-click Take over chip while the agent is actively driving input.
        agentTakeOverButton.setVisibility(!paused && hud.active() ? View.VISIBLE : View.GONE);
        agentFeedToggleButton.setVisibility(View.VISIBLE);
        renderAgentFeed(context, hud, paused);
    }

    private void renderAgentFeed(Context context, WorkHostState.AgentHudInfo hud, boolean paused) {
        agentFeedToggleButton.setSelected(agentFeedExpanded);
        androidx.core.view.ViewCompat.setStateDescription(agentFeedToggleButton,
                context.getString(agentFeedExpanded ? R.string.native_on : R.string.native_off));
        agentFeedContainer.removeAllViews();
        if (!agentFeedExpanded) {
            agentFeedContainer.setVisibility(View.GONE);
            return;
        }
        agentFeedContainer.setVisibility(View.VISIBLE);
        int ink = WorkStyle.agentInk(context, paused);
        int secondary = (ink & 0x00FFFFFF) | 0xD9000000;
        List<WorkHostState.AgentActionItem> actions = hud.recentActions();
        if (actions.isEmpty()) {
            TextView empty = WorkStyle.supporting(context,
                    context.getString(R.string.ws_toolbar_agent_feed_empty));
            empty.setTextColor(ink);
            empty.setSingleLine(true);
            empty.setEllipsize(TextUtils.TruncateAt.END);
            agentFeedContainer.addView(empty);
            return;
        }
        int limit = Math.min(actions.size(), WorkHostState.AgentHudInfo.MAX_RECENT_ACTIONS);
        for (int i = 0; i < limit; i++) {
            WorkHostState.AgentActionItem item = actions.get(i);
            LinearLayout row = WorkStyle.row(context);
            String leftText = item.summary().isEmpty()
                    ? item.tool()
                    : (item.tool().isEmpty() ? item.summary() : item.tool() + " · " + item.summary());
            TextView actionView = WorkStyle.supporting(context, leftText);
            actionView.setTextColor(ink);
            actionView.setSingleLine(true);
            actionView.setEllipsize(TextUtils.TruncateAt.END);
            LayoutParams actionParams = new LayoutParams(
                    0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f);
            row.addView(actionView, actionParams);

            if (!item.outcome().isEmpty()) {
                TextView outcomeView = WorkStyle.supporting(context, item.outcome());
                outcomeView.setTextColor(secondary);
                outcomeView.setSingleLine(true);
                LayoutParams outcomeParams = new LayoutParams(
                        ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
                outcomeParams.setMarginStart(WorkStyle.dp(context, 8));
                row.addView(outcomeView, outcomeParams);
            }
            LayoutParams rowParams = new LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            if (i > 0) rowParams.topMargin = WorkStyle.dp(context, 2);
            agentFeedContainer.addView(row, rowParams);
        }
    }

    private static void styleAgentChip(MaterialButton button, Context context, boolean paused) {
        int border = WorkStyle.agentBorder(context, paused);
        int fill = WorkStyle.agentFill(context, paused);
        int ink = WorkStyle.agentInk(context, paused);
        int ring = WorkStyle.color(context, R.attr.glassRing, border);
        button.setBackgroundTintList(new ColorStateList(
                new int[][]{
                        {android.R.attr.state_enabled, android.R.attr.state_focused},
                        {android.R.attr.state_enabled, android.R.attr.state_pressed},
                        {-android.R.attr.state_enabled},
                        {}
                },
                new int[]{border, border, WorkStyle.surfaceVariant(context), fill}));
        button.setTextColor(new ColorStateList(
                new int[][]{
                        {android.R.attr.state_enabled, android.R.attr.state_focused},
                        {android.R.attr.state_enabled, android.R.attr.state_pressed},
                        {-android.R.attr.state_enabled},
                        {}
                },
                new int[]{fill, fill, WorkStyle.onSurfaceVariant(context), ink}));
        button.setStrokeColor(new ColorStateList(
                new int[][]{
                        {android.R.attr.state_enabled, android.R.attr.state_focused},
                        {}
                },
                new int[]{ring, border}));
        button.setStrokeWidth(WorkStyle.dp(context, AppTheme.isHighContrast(context) ? 2 : 1));
    }

    /** Neutral at rest; uses the autonomous-agent teal/amber palette (never Ruby Play) when expanded/selected. */
    private static void styleAgentToggleChip(MaterialButton button, Context context, boolean paused) {
        int border = WorkStyle.agentBorder(context, paused);
        int fill = WorkStyle.agentFill(context, paused);
        int ink = WorkStyle.agentInk(context, paused);
        int ring = WorkStyle.color(context, R.attr.glassRing, border);
        int restStroke = WorkStyle.color(context, R.attr.glassControlRim, WorkStyle.separator(context));
        button.setBackgroundTintList(new ColorStateList(
                new int[][]{
                        {android.R.attr.state_enabled, android.R.attr.state_focused},
                        {android.R.attr.state_enabled, android.R.attr.state_selected},
                        {android.R.attr.state_enabled, android.R.attr.state_pressed},
                        {-android.R.attr.state_enabled},
                        {}
                },
                new int[]{border, fill, WorkStyle.surfaceVariant(context), WorkStyle.surfaceVariant(context),
                        WorkStyle.surfaceContainer(context)}));
        button.setTextColor(new ColorStateList(
                new int[][]{
                        {android.R.attr.state_enabled, android.R.attr.state_focused},
                        {android.R.attr.state_enabled, android.R.attr.state_selected},
                        {-android.R.attr.state_enabled},
                        {}
                },
                new int[]{fill, ink, WorkStyle.onSurfaceVariant(context), WorkStyle.onSurface(context)}));
        button.setStrokeColor(new ColorStateList(
                new int[][]{
                        {android.R.attr.state_enabled, android.R.attr.state_focused},
                        {android.R.attr.state_enabled, android.R.attr.state_selected},
                        {-android.R.attr.state_enabled},
                        {}
                },
                new int[]{ring, border, WorkStyle.separator(context), restStroke}));
        button.setStrokeWidth(WorkStyle.dp(context, AppTheme.isHighContrast(context) ? 2 : 1));
    }

    /**
     * Installs optional live session-transport handlers for agent takeover and pause.
     * When set, clicking the Take over chip invokes {@code onTakeOver} directly instead
     * of the fallback {@link Callbacks#onAgentTakeOver()} hook.
     */
    public void setAgentControlHandlers(@Nullable Runnable onTakeOver,
                                        @Nullable Runnable onPause) {
        this.agentTakeOverHandler = onTakeOver;
        this.agentPauseHandler = onPause;
    }

    /** Triggers the active agent pause callback (preferring the live transport handler). */
    public void requestAgentPause() {
        Runnable handler = agentPauseHandler;
        if (handler != null) {
            handler.run();
        } else {
            callbacks.onAgentPause();
        }
    }

    /** True while an AI agent is actively driving or paused; parent viewports draw a 2dp border. */
    public boolean isAgentBorderActive() {
        WorkHostState.AgentHudInfo hud = state.agentHud();
        return hud.active() || hud.paused();
    }

    /** Expands or collapses the compact 5-row recent AI agent actions strip. */
    public void setAgentFeedExpanded(boolean expanded) {
        agentFeedExpanded = expanded && isAgentBorderActive();
        renderAgentFeed(getContext(), state.agentHud(), state.agentHud().paused());
    }

    public boolean isAgentFeedExpanded() {
        return agentFeedExpanded;
    }

    /** Shows the secondary action row and schedules auto-hide after the idle delay. */
    public void showControls() {
        autoHidden = false;
        controlsScroll.setVisibility(View.VISIBLE);
        toggleButton.setText(getContext().getString(R.string.ws_toolbar_hide_controls));
        scheduleAutoHide();
    }

    /** Hides the secondary action row while keeping input release and indicators reachable. */
    public void hideControls() {
        if (controlsRow.hasFocus() && !isInTouchMode()) {
            // A controller user is still inside the actions; keep them visible.
            scheduleAutoHide();
            return;
        }
        autoHidden = true;
        controlsScroll.setVisibility(View.GONE);
        toggleButton.setText(getContext().getString(R.string.ws_toolbar_show_controls));
    }

    public boolean isAutoHidden() {
        return autoHidden;
    }

    public void scheduleAutoHide() {
        if (handler == null) return;
        handler.removeCallbacks(autoHide);
        if (autoHidden) return;
        handler.postDelayed(autoHide, AUTO_HIDE_DELAY_MS);
    }

    @Override
    protected void onDetachedFromWindow() {
        if (handler != null) handler.removeCallbacks(autoHide);
        super.onDetachedFromWindow();
    }

    @Override
    protected void onAttachedToWindow() {
        super.onAttachedToWindow();
        scheduleAutoHide();
    }

    public View compactRow() { return compactRow; }
    public TextView agentBadge() { return agentBadge; }
    public MaterialButton agentTakeOverButton() { return agentTakeOverButton; }
    public MaterialButton agentFeedToggleButton() { return agentFeedToggleButton; }
    public LinearLayout agentFeedContainer() { return agentFeedContainer; }
    public MaterialButton releaseInputButton() { return releaseButton; }
    public MaterialButton toggleButton() { return toggleButton; }
    public MaterialButton switcherButton() { return switcherButton; }
    public MaterialButton continueButton() { return continueButton; }
    public MaterialButton disconnectButton() { return disconnectButton; }
    public MaterialButton restartButton() { return restartButton; }
    public MaterialButton endButton() { return endButton; }
    public TextView sharingIndicator() { return sharingIndicator; }
    public TextView recordingIndicator() { return recordingIndicator; }
    public TextView audienceIndicator() { return audienceIndicator; }
    @Nullable public View controlsRow() { return controlsRow; }
    @Nullable public View controlsScroll() { return controlsScroll; }
}
