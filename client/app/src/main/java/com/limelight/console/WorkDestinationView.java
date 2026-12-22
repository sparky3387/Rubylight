/** Truthful Work destination surface shared by Home and the PC library. */
package com.limelight.console;

import android.annotation.SuppressLint;
import android.content.Context;
import android.content.res.ColorStateList;
import android.content.res.Configuration;
import android.content.res.Resources;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.text.TextUtils;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;
import androidx.appcompat.content.res.AppCompatResources;
import androidx.core.content.ContextCompat;
import androidx.core.view.ViewCompat;
import androidx.core.widget.ImageViewCompat;
import androidx.core.widget.TextViewCompat;

import com.google.android.material.button.MaterialButton;
import com.google.android.material.color.MaterialColors;
import com.limelight.R;
import com.limelight.nativeapi.NativeApiException;
import com.limelight.nativeapi.NativeWorkstationAgent;
import com.limelight.ui.AppTheme;
import com.limelight.workstation.WorkHostState;
import com.limelight.workstation.WorkSessionController;
import com.limelight.workstation.WorkSubViews;
import com.limelight.workstation.WorkSurfaceHost;
import com.limelight.workstation.WorkToolbar;
import com.limelight.workstation.WorkWindowSwitcher;
import com.limelight.workstation.WorkspacePanel;

import java.util.Locale;
import java.util.function.Consumer;

/**
 * Renders the active PC's live Work continuity header and truthful unbound guidance inside
 * {@code R.id.home_work_area}, preserving {@code R.id.home_work_status} for the unbound state
 * and mounting any live {@link com.limelight.workstation.WorkspacePanel} beneath the header divider.
 */
final class WorkDestinationView {
    interface Callbacks {
        void onDetails();
        void onRefresh();
        void onGames();
        void onPcs();
    }

    private final Context context;
    private final ScrollView viewport;
    private final View status;
    private final FrameLayout contentSlot;
    private final TextView titleView;
    private final TextView onlineView;
    private final LinearLayout sessionBadge;
    private final View sessionDot;
    private final TextView sessionStatusView;
    private final MaterialButton detailsButton;
    private final TextView workspacesTitle;
    private final TextView limitationView;
    private final TextView hostStepView;
    private final WrapLayout actionsRow;
    private final MaterialButton refreshButton;
    private final MaterialButton gamesButton;
    private final MaterialButton pcsButton;

    private final int touchTargetPx;
    private final int spaceXs;
    private final int spaceS;
    private final int spaceM;
    private final int spaceL;
    private final int controlRadiusPx;
    private final int panelRadiusPx;
    private final int iconSizePx;
    private final boolean highContrast;
    private final boolean television;

    private enum Session { NONE, CONNECTED, INTERRUPTED }
    @Nullable private Session session;
    @Nullable private WorkspacePanel attachedPanel;
    @Nullable private WorkHostState hostState;
    @Nullable private WorkSessionController boundController;
    @Nullable private Consumer<NativeWorkstationAgent.Action> agentActionHandler;
    @Nullable private NativeWorkstationAgent.Status agentStatus;
    @Nullable private String agentFeedback;
    private boolean agentFeedbackError;
    @Nullable private LinearLayout boundRoot;
    @Nullable private WorkToolbar boundToolbar;
    @Nullable private LinearLayout boundAgentBanner;
    @Nullable private TextView boundAgentTitle;
    @Nullable private TextView boundAgentDetail;
    @Nullable private TextView boundAgentFeedback;
    @Nullable private LinearLayout boundAgentAuditList;
    @Nullable private MaterialButton boundAgentApproveButton;
    @Nullable private MaterialButton boundAgentDenyButton;
    @Nullable private MaterialButton boundAgentPauseButton;
    @Nullable private MaterialButton boundAgentTakeOverButton;
    @Nullable private MaterialButton boundAgentResetButton;
    @Nullable private WorkWindowSwitcher boundSwitcher;
    @Nullable private WorkSurfaceHost boundSurfaceHost;
    @Nullable private WorkSubViews boundSubViews;
    private final WorkSessionController.AgentStatusListener boundAgentListener =
            (status, feedback, isError) -> renderAgentStatus(status, feedback, isError);
    private final WorkHostState.Listener boundListener = new WorkHostState.Listener() {
        @Override public void onWorkStateChanged(@NonNull WorkHostState state) {
            if (state == hostState) renderBoundChrome();
        }
        @Override public void onWorkError(@NonNull String action, @NonNull NativeApiException error) {
            if (hostState != null) renderBoundChrome();
        }
    };

    WorkDestinationView(@NonNull Context context, @NonNull FrameLayout area, @NonNull ScrollView status,
                        @NonNull Callbacks callbacks) {
        this.context = context;
        this.status = status;

        Resources res = context.getResources();
        float density = res.getDisplayMetrics().density;
        touchTargetPx = Math.max(res.getDimensionPixelSize(R.dimen.touch_target),
                res.getDimensionPixelSize(R.dimen.home_destination_height));
        spaceXs = res.getDimensionPixelSize(R.dimen.nj_space_xs);
        spaceS = res.getDimensionPixelSize(R.dimen.nj_space_s);
        spaceM = res.getDimensionPixelSize(R.dimen.nj_space_m);
        spaceL = res.getDimensionPixelSize(R.dimen.nj_space_l);
        controlRadiusPx = res.getDimensionPixelSize(R.dimen.nj_radius_control);
        panelRadiusPx = res.getDimensionPixelSize(R.dimen.nj_radius_panel);
        iconSizePx = Math.round(18 * density);
        highContrast = AppTheme.isHighContrast(context);
        television = (res.getConfiguration().uiMode & Configuration.UI_MODE_TYPE_MASK)
                == Configuration.UI_MODE_TYPE_TELEVISION;

        // The safe area includes the stationary destination tabs and the bottom navigation.
        area.setClipChildren(true);
        area.setClipToPadding(true);
        area.setSaveEnabled(false);
        area.setSaveFromParentEnabled(false);

        if (status.getParent() instanceof ViewGroup) {
            ((ViewGroup) status.getParent()).removeView(status);
        }

        // The entire page has one scroll range. A large PC name or larger type must never
        // pin the guidance or a live panel below the visible area on a landscape phone.
        viewport = new ScrollView(context);
        viewport.setFocusable(false);
        viewport.setFocusableInTouchMode(false);
        viewport.setSaveEnabled(false);
        viewport.setSaveFromParentEnabled(false);
        viewport.setSmoothScrollingEnabled(false);
        viewport.setScrollBarStyle(View.SCROLLBARS_INSIDE_INSET);
        area.addView(viewport, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));

        int maxWidthPx = res.getDimensionPixelSize(R.dimen.nj_layout_settings_max_width);
        MaxWidthLinearLayout shell = new MaxWidthLinearLayout(context, maxWidthPx);
        shell.setOrientation(LinearLayout.VERTICAL);
        shell.setClipChildren(false);
        shell.setClipToPadding(false);
        shell.setSaveEnabled(false);
        shell.setSaveFromParentEnabled(false);
        viewport.addView(shell, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.START));

        int minTitleWidthPx = Math.round(160 * density);
        HeaderBandLayout headerBand = new HeaderBandLayout(context, spaceM, spaceS, minTitleWidthPx);
        int headerPadV = television ? spaceS : spaceM;
        headerBand.setPadding(0, headerPadV, 0, headerPadV);
        shell.addView(headerBand, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        LinearLayout identity = new LinearLayout(context);
        identity.setOrientation(LinearLayout.VERTICAL);
        identity.setClipChildren(false);
        identity.setClipToPadding(false);
        identity.setSaveEnabled(false);
        identity.setSaveFromParentEnabled(false);
        headerBand.addView(identity, new ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        titleView = new TextView(context);
        TextViewCompat.setTextAppearance(titleView, R.style.TextAppearance_Nightjar_Glass_PaneTitle);
        titleView.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurface));
        titleView.setMaxLines(2);
        titleView.setEllipsize(TextUtils.TruncateAt.END);
        titleView.setFocusable(false);
        titleView.setSaveEnabled(false);
        ViewCompat.setAccessibilityHeading(titleView, true);
        identity.addView(titleView, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        WrapLayout statusRow = new WrapLayout(context, spaceS, spaceXs);
        LinearLayout.LayoutParams statusRowParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        statusRowParams.topMargin = spaceXs;
        identity.addView(statusRow, statusRowParams);

        LinearLayout onlineBadge = new LinearLayout(context);
        onlineBadge.setOrientation(LinearLayout.HORIZONTAL);
        onlineBadge.setGravity(Gravity.CENTER_VERTICAL);
        onlineBadge.setSaveEnabled(false);
        int okDotPx = Math.round(8 * density);
        View okDot = new View(context);
        okDot.setBackground(circleDrawable(colorAttr(R.attr.glassOk)));
        okDot.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        onlineBadge.addView(okDot, new LinearLayout.LayoutParams(okDotPx, okDotPx));

        onlineView = new TextView(context);
        onlineView.setText(R.string.pc_status_online);
        TextViewCompat.setTextAppearance(onlineView, R.style.TextAppearance_Nightjar_Supporting);
        onlineView.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurfaceVariant));
        onlineView.setFocusable(false);
        onlineView.setSaveEnabled(false);
        LinearLayout.LayoutParams onlineLabelParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        onlineLabelParams.setMarginStart(spaceXs);
        onlineBadge.addView(onlineView, onlineLabelParams);
        statusRow.addView(onlineBadge);

        sessionBadge = new LinearLayout(context);
        sessionBadge.setOrientation(LinearLayout.HORIZONTAL);
        sessionBadge.setGravity(Gravity.CENTER_VERTICAL);
        sessionBadge.setPadding(spaceS, spaceXs, spaceS, spaceXs);
        sessionBadge.setSaveEnabled(false);
        int sessionDotPx = Math.round(6 * density);
        sessionDot = new View(context);
        sessionDot.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        sessionBadge.addView(sessionDot, new LinearLayout.LayoutParams(sessionDotPx, sessionDotPx));

        sessionStatusView = new TextView(context);
        TextViewCompat.setTextAppearance(sessionStatusView, R.style.TextAppearance_Nightjar_Caption);
        sessionStatusView.setFocusable(false);
        sessionStatusView.setSaveEnabled(false);
        ViewCompat.setAccessibilityLiveRegion(sessionStatusView, ViewCompat.ACCESSIBILITY_LIVE_REGION_POLITE);
        LinearLayout.LayoutParams sessionLabelParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        sessionLabelParams.setMarginStart(spaceXs);
        sessionBadge.addView(sessionStatusView, sessionLabelParams);
        statusRow.addView(sessionBadge);

        detailsButton = createTonalButton(context.getString(R.string.title_details), R.drawable.ic_info);
        detailsButton.setId(View.generateViewId());
        detailsButton.setOnClickListener(v -> callbacks.onDetails());
        detailsButton.setVisibility(View.GONE);
        headerBand.addView(detailsButton, new ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        shell.addView(createHairline(density), new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, Math.max(1, Math.round(density))));

        contentSlot = new FrameLayout(context);
        contentSlot.setClipChildren(false);
        contentSlot.setClipToPadding(false);
        contentSlot.setSaveEnabled(false);
        contentSlot.setSaveFromParentEnabled(false);
        shell.addView(contentSlot, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        status.setFocusable(false);
        status.setFocusableInTouchMode(false);
        status.setSaveEnabled(false);
        status.setSaveFromParentEnabled(false);
        status.setDescendantFocusability(ViewGroup.FOCUS_AFTER_DESCENDANTS);
        status.setVerticalScrollBarEnabled(false);
        status.removeAllViews();

        LinearLayout body = new LinearLayout(context);
        body.setOrientation(LinearLayout.VERTICAL);
        body.setClipChildren(false);
        body.setClipToPadding(false);
        body.setSaveEnabled(false);
        body.setSaveFromParentEnabled(false);
        body.setPadding(0, spaceL, 0, spaceL);

        LinearLayout card = new LinearLayout(context);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setClipChildren(false);
        card.setClipToPadding(false);
        card.setSaveEnabled(false);
        card.setSaveFromParentEnabled(false);
        card.setPadding(spaceL, spaceL, spaceL, spaceL);
        card.setBackground(flatSurfaceDrawable(
                colorAttr(R.attr.glassDetailCardFill),
                colorAttr(R.attr.glassDetailCardRim),
                panelRadiusPx,
                highContrast ? 2 : 1,
                density));

        LinearLayout cardHeadingRow = new LinearLayout(context);
        cardHeadingRow.setOrientation(LinearLayout.HORIZONTAL);
        cardHeadingRow.setGravity(Gravity.CENTER_VERTICAL);
        cardHeadingRow.setSaveEnabled(false);

        View rubyAccent = new View(context);
        int accentColor = ContextCompat.getColor(context,
                highContrast ? R.color.nj_hc_color_moon : R.color.nj_color_moon);
        GradientDrawable accentDrawable = new GradientDrawable();
        accentDrawable.setShape(GradientDrawable.RECTANGLE);
        accentDrawable.setCornerRadius(Math.round(2 * density));
        accentDrawable.setColor(accentColor);
        rubyAccent.setBackground(accentDrawable);
        rubyAccent.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        LinearLayout.LayoutParams accentParams = new LinearLayout.LayoutParams(
                Math.max(2, Math.round(3 * density)), Math.round(18 * density));
        accentParams.setMarginEnd(spaceS);
        cardHeadingRow.addView(rubyAccent, accentParams);

        workspacesTitle = new TextView(context);
        workspacesTitle.setText(R.string.home_workspaces);
        TextViewCompat.setTextAppearance(workspacesTitle, R.style.TextAppearance_Nightjar_Glass_Section);
        workspacesTitle.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurface));
        workspacesTitle.setFocusable(false);
        workspacesTitle.setSaveEnabled(false);
        ViewCompat.setAccessibilityHeading(workspacesTitle, true);
        cardHeadingRow.addView(workspacesTitle, new LinearLayout.LayoutParams(
                0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        card.addView(cardHeadingRow, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        limitationView = new TextView(context);
        limitationView.setText(R.string.ws_cannot_start);
        TextViewCompat.setTextAppearance(limitationView, R.style.TextAppearance_Nightjar_Body);
        limitationView.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurface));
        limitationView.setFocusable(false);
        limitationView.setSaveEnabled(false);
        LinearLayout.LayoutParams limitationParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        limitationParams.topMargin = spaceS;
        card.addView(limitationView, limitationParams);

        LinearLayout.LayoutParams dividerParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, Math.max(1, Math.round(density)));
        dividerParams.topMargin = spaceM;
        dividerParams.bottomMargin = spaceM;
        card.addView(createHairline(density), dividerParams);

        LinearLayout stepRow = new LinearLayout(context);
        stepRow.setOrientation(LinearLayout.HORIZONTAL);
        stepRow.setGravity(Gravity.TOP);
        stepRow.setSaveEnabled(false);

        ImageView hostIcon = new ImageView(context);
        Drawable pcDrawable = AppCompatResources.getDrawable(context, R.drawable.ic_computer);
        if (pcDrawable != null) hostIcon.setImageDrawable(pcDrawable);
        ImageViewCompat.setImageTintList(hostIcon,
                ColorStateList.valueOf(colorAttr(com.google.android.material.R.attr.colorOnSurfaceVariant)));
        hostIcon.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        LinearLayout.LayoutParams iconParams = new LinearLayout.LayoutParams(iconSizePx, iconSizePx);
        iconParams.topMargin = Math.round(2 * density);
        iconParams.setMarginEnd(spaceS);
        stepRow.addView(hostIcon, iconParams);

        hostStepView = new TextView(context);
        TextViewCompat.setTextAppearance(hostStepView, R.style.TextAppearance_Nightjar_Supporting);
        hostStepView.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurfaceVariant));
        hostStepView.setFocusable(false);
        hostStepView.setSaveEnabled(false);
        stepRow.addView(hostStepView, new LinearLayout.LayoutParams(
                0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f));
        card.addView(stepRow, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        body.addView(card, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        actionsRow = new WrapLayout(context, spaceS, spaceS);
        LinearLayout.LayoutParams actionsParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        actionsParams.topMargin = spaceL;
        body.addView(actionsRow, actionsParams);

        refreshButton = new MaterialButton(context);
        configureButton(refreshButton, context.getString(R.string.ws_refresh), R.drawable.ic_refresh);
        contrastFocus(refreshButton);
        refreshButton.setId(View.generateViewId());
        refreshButton.setOnClickListener(v -> callbacks.onRefresh());
        actionsRow.addView(refreshButton);

        gamesButton = createTonalButton(context.getString(R.string.home_games), R.drawable.ic_gamepad);
        gamesButton.setId(View.generateViewId());
        gamesButton.setOnClickListener(v -> callbacks.onGames());
        actionsRow.addView(gamesButton);

        pcsButton = createTonalButton(context.getString(R.string.console_empty_open_hosts),
                R.drawable.ic_glass_pcs);
        pcsButton.setId(View.generateViewId());
        pcsButton.setOnClickListener(v -> callbacks.onPcs());
        pcsButton.setVisibility(View.GONE);
        actionsRow.addView(pcsButton);

        status.addView(body, new ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        contentSlot.addView(status, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        updateSession();
        updateFocusLinks();
    }

    void bind(@NonNull String pcName, boolean openDetails, boolean switchPc, boolean openPcs) {
        boolean renamed = !TextUtils.equals(titleView.getText(), pcName) || hostStepView.length() == 0;
        if (renamed) {
            titleView.setText(pcName);
            hostStepView.setText(context.getString(R.string.ws_check_device, pcName));
        }

        if (openDetails && (renamed || detailsButton.getVisibility() != View.VISIBLE)) {
            detailsButton.setContentDescription(context.getString(
                    R.string.library_item_description, context.getString(R.string.title_details), pcName));
        }
        detailsButton.setVisibility(openDetails ? View.VISIBLE : View.GONE);

        pcsButton.setVisibility(openPcs ? View.VISIBLE : View.GONE);
        if (openPcs) {
            String label = context.getString(switchPc ? R.string.console_section_hosts : R.string.console_empty_open_hosts);
            if (!TextUtils.equals(pcsButton.getText(), label)) pcsButton.setText(label);
        }

        updateFocusLinks();
    }

    /**
     * Binds or clears the live Workstation Mode state. A non-null state replaces the truthful
     * unbound guidance with the 8.0 Work destination (sub-navigation, auto-hiding toolbar,
     * window switcher and integrated WorkspacePanel). Restoring or rendering this view never
     * starts a workstation or a stream; only explicit controls call the host.
     */
    void bindHostState(@Nullable WorkHostState state) {
        if (hostState == state && (state == null || boundRoot != null)) {
            if (state != null) renderBoundChrome();
            return;
        }
        if (hostState != null) hostState.removeListener(boundListener);
        if (boundController != null) boundController.removeAgentStatusListener(boundAgentListener);
        if (attachedPanel != null && attachedPanel.getParent() instanceof ViewGroup) {
            ((ViewGroup) attachedPanel.getParent()).removeView(attachedPanel);
        }
        if (boundSubViews != null) boundSubViews.dispose();
        if (boundRoot != null) contentSlot.removeView(boundRoot);
        hostState = state;
        boundController = null;
        agentStatus = null;
        agentFeedback = null;
        agentFeedbackError = false;
        boundRoot = null;
        boundToolbar = null;
        boundAgentBanner = null;
        boundAgentTitle = null;
        boundAgentDetail = null;
        boundAgentFeedback = null;
        boundAgentAuditList = null;
        boundAgentApproveButton = null;
        boundAgentDenyButton = null;
        boundAgentPauseButton = null;
        boundAgentTakeOverButton = null;
        boundAgentResetButton = null;
        boundSwitcher = null;
        boundSurfaceHost = null;
        boundSubViews = null;

        if (state == null) {
            if (attachedPanel != null) {
                status.setVisibility(View.GONE);
                FrameLayout.LayoutParams params = new FrameLayout.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
                params.topMargin = television ? spaceXs : spaceM;
                params.bottomMargin = television ? spaceS : spaceL;
                contentSlot.addView(attachedPanel, params);
            } else {
                status.setVisibility(View.VISIBLE);
            }
            updateSession();
            updateFocusLinks();
            return;
        }

        LinearLayout root = new LinearLayout(context);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setClipChildren(false);
        root.setClipToPadding(false);
        root.setSaveEnabled(false);
        root.setSaveFromParentEnabled(false);
        root.setPadding(0, television ? spaceXs : spaceS, 0, television ? spaceS : spaceL);

        WorkToolbar toolbar = new WorkToolbar(context, state, new WorkToolbar.Callbacks() {
            @Override
            public void onToggleWindowSwitcher() {
                if (boundSwitcher != null) boundSwitcher.toggle();
            }

            @Override
            public void onAgentTakeOver() {
                dispatchAgentAction(NativeWorkstationAgent.Action.TAKEOVER);
            }

            @Override
            public void onAgentPause() {
                dispatchAgentAction(NativeWorkstationAgent.Action.PAUSE);
            }
        });
        root.addView(toolbar, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        LinearLayout agentBanner = createAgentSupervisionBanner();
        LinearLayout.LayoutParams agentBannerParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        agentBannerParams.topMargin = spaceS;
        root.addView(agentBanner, agentBannerParams);

        WorkWindowSwitcher switcher = new WorkWindowSwitcher(context, state);
        LinearLayout.LayoutParams switcherParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        switcherParams.topMargin = spaceS;
        root.addView(switcher, switcherParams);

        WorkSurfaceHost surfaceHost = new WorkSurfaceHost(context);
        surfaceHost.setBlanked(true);
        surfaceHost.setVisibility(state.hasAttachment() ? View.VISIBLE : View.GONE);
        float density = context.getResources().getDisplayMetrics().density;
        LinearLayout.LayoutParams surfaceParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, Math.round(220 * density));
        surfaceParams.topMargin = spaceS;
        root.addView(surfaceHost, surfaceParams);

        WorkSubViews subViews = new WorkSubViews(context, state);
        LinearLayout.LayoutParams subParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        subParams.topMargin = spaceS;
        root.addView(subViews, subParams);

        boundRoot = root;
        boundToolbar = toolbar;
        boundAgentBanner = agentBanner;
        boundSwitcher = switcher;
        boundSurfaceHost = surfaceHost;
        boundSubViews = subViews;
        contentSlot.addView(root, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        status.setVisibility(View.GONE);
        state.addListener(boundListener);
        boundController = WorkSessionController.forState(state);
        if (boundController != null) {
            boundController.addAgentStatusListener(boundAgentListener);
        }
        if (attachedPanel != null) subViews.overviewView().setWorkspacePanel(attachedPanel);
        renderBoundChrome();
        viewport.scrollTo(0, 0);
        updateSession();
        updateFocusLinks();
    }

    private LinearLayout createAgentSupervisionBanner() {
        float density = context.getResources().getDisplayMetrics().density;
        LinearLayout banner = new LinearLayout(context);
        banner.setId(View.generateViewId());
        banner.setOrientation(LinearLayout.VERTICAL);
        banner.setClipChildren(false);
        banner.setClipToPadding(false);
        banner.setSaveEnabled(false);
        banner.setSaveFromParentEnabled(false);
        banner.setPadding(spaceM, spaceS, spaceM, spaceS);
        banner.setBackground(flatSurfaceDrawable(
                colorAttr(R.attr.glassDetailCardFill),
                colorAttr(R.attr.glassDetailCardRim),
                panelRadiusPx,
                highContrast ? 2 : 1,
                density));
        banner.setVisibility(View.GONE);

        TextView title = new TextView(context);
        title.setId(View.generateViewId());
        TextViewCompat.setTextAppearance(title, R.style.TextAppearance_Nightjar_Glass_Section);
        title.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurface));
        title.setFocusable(false);
        title.setSaveEnabled(false);
        ViewCompat.setAccessibilityLiveRegion(title, ViewCompat.ACCESSIBILITY_LIVE_REGION_POLITE);
        banner.addView(title, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        TextView detail = new TextView(context);
        detail.setId(View.generateViewId());
        TextViewCompat.setTextAppearance(detail, R.style.TextAppearance_Nightjar_Supporting);
        detail.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurfaceVariant));
        detail.setFocusable(false);
        detail.setSaveEnabled(false);
        detail.setVisibility(View.GONE);
        LinearLayout.LayoutParams detailParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        detailParams.topMargin = spaceXs;
        banner.addView(detail, detailParams);

        WrapLayout buttonRow = new WrapLayout(context, spaceS, spaceS);
        LinearLayout.LayoutParams rowParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        rowParams.topMargin = spaceS;
        banner.addView(buttonRow, rowParams);

        MaterialButton approveButton = createAgentActionButton(
                context.getString(R.string.pairing_approve), NativeWorkstationAgent.Action.APPROVE);
        MaterialButton denyButton = createAgentActionButton(
                context.getString(R.string.pairing_deny), NativeWorkstationAgent.Action.DENY);
        MaterialButton pauseButton = createAgentActionButton(
                context.getString(R.string.ws_toolbar_agent_pause), NativeWorkstationAgent.Action.PAUSE);
        MaterialButton takeOverButton = createAgentActionButton(
                context.getString(R.string.ws_toolbar_agent_take_over), NativeWorkstationAgent.Action.TAKEOVER);
        MaterialButton resetButton = createAgentActionButton(
                context.getString(R.string.stream_hotkey_reset), NativeWorkstationAgent.Action.RESET);

        buttonRow.addView(approveButton);
        buttonRow.addView(denyButton);
        buttonRow.addView(pauseButton);
        buttonRow.addView(takeOverButton);
        buttonRow.addView(resetButton);

        LinearLayout auditList = new LinearLayout(context);
        auditList.setOrientation(LinearLayout.VERTICAL);
        auditList.setFocusable(false);
        auditList.setSaveEnabled(false);
        auditList.setVisibility(View.GONE);
        LinearLayout.LayoutParams auditParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        auditParams.topMargin = spaceS;
        banner.addView(auditList, auditParams);

        TextView feedbackView = new TextView(context);
        feedbackView.setId(View.generateViewId());
        TextViewCompat.setTextAppearance(feedbackView, R.style.TextAppearance_Nightjar_Caption);
        feedbackView.setFocusable(false);
        feedbackView.setSaveEnabled(false);
        feedbackView.setVisibility(View.GONE);
        ViewCompat.setAccessibilityLiveRegion(feedbackView, ViewCompat.ACCESSIBILITY_LIVE_REGION_POLITE);
        LinearLayout.LayoutParams fbParams = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        fbParams.topMargin = spaceXs;
        banner.addView(feedbackView, fbParams);

        boundAgentTitle = title;
        boundAgentDetail = detail;
        boundAgentAuditList = auditList;
        boundAgentFeedback = feedbackView;
        boundAgentApproveButton = approveButton;
        boundAgentDenyButton = denyButton;
        boundAgentPauseButton = pauseButton;
        boundAgentTakeOverButton = takeOverButton;
        boundAgentResetButton = resetButton;
        return banner;
    }

    private MaterialButton createAgentActionButton(@NonNull String label,
                                                   @NonNull NativeWorkstationAgent.Action action) {
        MaterialButton button = new MaterialButton(context, null, R.attr.nightjarButtonTonalStyle);
        button.setText(label);
        button.setAllCaps(false);
        button.setCornerRadius(controlRadiusPx);
        button.setMinHeight(touchTargetPx);
        button.setMinimumHeight(touchTargetPx);
        button.setMinWidth(touchTargetPx);
        button.setMinimumWidth(touchTargetPx);
        button.setInsetTop(0);
        button.setInsetBottom(0);
        button.setPadding(spaceM, spaceXs, spaceM, spaceXs);
        button.setMaxLines(2);
        button.setEllipsize(TextUtils.TruncateAt.END);
        button.setElevation(0f);
        button.setStateListAnimator(null);
        button.setFocusable(true);
        button.setFocusableInTouchMode(false);
        button.setSaveEnabled(false);
        button.setSaveFromParentEnabled(false);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            button.setDefaultFocusHighlightEnabled(false);
        }
        int ink = colorAttr(com.google.android.material.R.attr.colorOnSurface);
        button.setBackgroundTintList(ColorStateList.valueOf(colorAttr(R.attr.glassControlFill)));
        button.setTextColor(ink);
        contrastFocus(button);
        button.setId(View.generateViewId());
        button.setVisibility(View.GONE);
        button.setOnClickListener(v -> dispatchAgentAction(action));
        return button;
    }

    /** Optional direct test seam overriding controller dispatch for agent actions. */
    void setAgentActionHandler(@Nullable Consumer<NativeWorkstationAgent.Action> handler) {
        this.agentActionHandler = handler;
        updateAgentBanner();
    }

    void dispatchAgentAction(@NonNull NativeWorkstationAgent.Action action) {
        if (hostState != null && (action == NativeWorkstationAgent.Action.PAUSE
                || action == NativeWorkstationAgent.Action.TAKEOVER
                || action == NativeWorkstationAgent.Action.DENY)) {
            hostState.releaseLocalInput();
        }
        Consumer<NativeWorkstationAgent.Action> custom = agentActionHandler;
        if (custom != null) {
            custom.accept(action);
            if (boundToolbar != null) boundToolbar.render();
            return;
        }
        WorkSessionController controller = boundController != null
                ? boundController : WorkSessionController.forState(hostState);
        if (controller != null) {
            controller.dispatchAgentAction(action);
        }
        if (boundToolbar != null) boundToolbar.render();
    }

    /** Projects live host AI agent state and action feedback onto the bound Work HUD banner. */
    void renderAgentStatus(@Nullable NativeWorkstationAgent.Status status,
                           @Nullable String feedback,
                           boolean isError) {
        this.agentStatus = status;
        this.agentFeedback = feedback;
        this.agentFeedbackError = isError;
        updateAgentBanner();
    }

    private void updateAgentBanner() {
        if (boundAgentBanner == null || boundAgentTitle == null || boundAgentDetail == null
                || boundAgentFeedback == null || boundAgentAuditList == null
                || boundAgentApproveButton == null || boundAgentDenyButton == null
                || boundAgentPauseButton == null || boundAgentTakeOverButton == null
                || boundAgentResetButton == null) {
            return;
        }
        NativeWorkstationAgent.Status status = agentStatus;
        boolean hasFeedback = agentFeedback != null && !agentFeedback.trim().isEmpty();
        boolean show = (status != null && status.requiresAttentionBanner()) || hasFeedback;
        if (!show) {
            boundAgentBanner.setVisibility(View.GONE);
            boundAgentAuditList.removeAllViews();
            boundAgentAuditList.setVisibility(View.GONE);
            return;
        }

        boolean available = status != null && status.available;
        boolean awaiting = available
                && (status.state == NativeWorkstationAgent.State.AWAITING_APPROVAL || status.awaitingApproval);
        boolean killed = available
                && (status.state == NativeWorkstationAgent.State.KILLED || status.killed);
        boolean paused = available
                && (status.state == NativeWorkstationAgent.State.PAUSED || status.paused);
        boolean active = available
                && (status.state == NativeWorkstationAgent.State.ACTIVE || status.active);

        String heading = null;
        if (killed) {
            heading = context.getString(R.string.ws_toolbar_agent_killed);
        } else if (awaiting) {
            heading = context.getString(R.string.ws_toolbar_agent_awaiting_approval);
        } else if (paused) {
            heading = context.getString(R.string.ws_toolbar_agent_paused);
        } else if (active) {
            heading = status.panicHotkeyRegistered && !status.panicHotkey.isEmpty()
                    ? context.getString(R.string.ws_toolbar_agent_active_hotkey, status.panicHotkey)
                    : context.getString(R.string.ws_toolbar_agent_active);
        }
        if (heading != null) {
            boundAgentTitle.setText(heading);
            boundAgentTitle.setVisibility(View.VISIBLE);
        } else {
            boundAgentTitle.setText("");
            boundAgentTitle.setVisibility(View.GONE);
        }

        StringBuilder details = new StringBuilder();
        if (available) {
            if (status.agentName != null && !status.agentName.isEmpty()) {
                details.append(status.agentName);
            }
            if (status.reason != null && !status.reason.isEmpty()) {
                if (details.length() > 0) details.append(" · ");
                details.append(status.reason);
            }
            if (status.maxActionsPerSec > 0) {
                if (details.length() > 0) details.append(" · ");
                details.append(String.format(Locale.US, "%d/%d/s",
                        status.actionsPerSec, status.maxActionsPerSec));
            }
            if (paused && status.cooldownRemainingMs > 0L) {
                if (details.length() > 0) details.append(" · ");
                details.append(String.format(Locale.US, "%.1fs",
                        status.cooldownRemainingMs / 1000.0));
            }
        }
        if (details.length() > 0) {
            boundAgentDetail.setText(details.toString());
            boundAgentDetail.setVisibility(View.VISIBLE);
        } else {
            boundAgentDetail.setVisibility(View.GONE);
        }

        boolean canControl = agentActionHandler != null
                || (boundController != null && boundController.canControlAgent());
        boundAgentApproveButton.setVisibility(canControl && awaiting ? View.VISIBLE : View.GONE);
        boundAgentDenyButton.setVisibility(canControl && awaiting ? View.VISIBLE : View.GONE);
        boundAgentPauseButton.setVisibility(canControl && active ? View.VISIBLE : View.GONE);
        boundAgentTakeOverButton.setVisibility(canControl && (active || paused) ? View.VISIBLE : View.GONE);
        boundAgentResetButton.setVisibility(canControl && killed ? View.VISIBLE : View.GONE);

        boundAgentAuditList.removeAllViews();
        if (available && !status.auditTail.isEmpty()) {
            boundAgentAuditList.setVisibility(View.VISIBLE);
            int ink = colorAttr(com.google.android.material.R.attr.colorOnSurfaceVariant);
            for (NativeWorkstationAgent.AuditRow row : status.auditTail) {
                String line = row.summary.isEmpty()
                        ? row.tool
                        : (row.tool.isEmpty() ? row.summary : row.tool + " · " + row.summary);
                if (!row.outcome.isEmpty()) {
                    line = line + " [" + row.outcome + "]";
                }
                TextView tv = new TextView(context);
                TextViewCompat.setTextAppearance(tv, R.style.TextAppearance_Nightjar_Caption);
                tv.setText(line);
                tv.setTextColor(ink);
                tv.setSingleLine(true);
                tv.setEllipsize(TextUtils.TruncateAt.END);
                tv.setFocusable(false);
                tv.setSaveEnabled(false);
                boundAgentAuditList.addView(tv, new LinearLayout.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
            }
        } else {
            boundAgentAuditList.setVisibility(View.GONE);
        }

        if (hasFeedback) {
            boundAgentFeedback.setText(agentFeedback);
            int color = agentFeedbackError
                    ? colorAttr(androidx.appcompat.R.attr.colorError)
                    : colorAttr(com.google.android.material.R.attr.colorOnSurfaceVariant);
            boundAgentFeedback.setTextColor(color);
            boundAgentFeedback.setVisibility(View.VISIBLE);
        } else {
            boundAgentFeedback.setVisibility(View.GONE);
        }

        boundAgentBanner.setVisibility(View.VISIBLE);
    }

    /** Alias for {@link #bindHostState(WorkHostState)} for callers that prefer set-style naming. */
    void setHostState(@Nullable WorkHostState state) {
        bindHostState(state);
    }

    private void renderBoundChrome() {
        if (hostState == null) return;
        if (boundToolbar != null) boundToolbar.render();
        updateAgentBanner();
        if (boundSwitcher != null) boundSwitcher.render();
        if (boundSurfaceHost != null) {
            boundSurfaceHost.setVisibility(hostState.hasAttachment() ? View.VISIBLE : View.GONE);
        }
        updateSession();
    }

    void attachPanel(@NonNull WorkspacePanel panel) {
        if (hostState != null && boundSubViews != null) {
            if (attachedPanel == panel
                    && panel.getParent() == boundSubViews.overviewView().workspaceSlot()) {
                updateSession();
                return;
            }
            detachPanel();
            attachedPanel = panel;
            boundSubViews.overviewView().setWorkspacePanel(panel);
            updateSession();
            updateFocusLinks();
            return;
        }
        if (attachedPanel == panel && panel.getParent() == contentSlot) {
            updateSession();
            return;
        }
        detachPanel();
        attachedPanel = panel;
        if (panel.getParent() instanceof ViewGroup) {
            ((ViewGroup) panel.getParent()).removeView(panel);
        }
        FrameLayout.LayoutParams params = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        params.topMargin = television ? spaceXs : spaceM;
        params.bottomMargin = television ? spaceS : spaceL;
        contentSlot.addView(panel, params);
        status.setVisibility(View.GONE);
        viewport.scrollTo(0, 0);
        updateSession();
        updateFocusLinks();
    }

    void detachPanel() {
        if (attachedPanel == null) return;
        if (hostState != null && boundSubViews != null) {
            boundSubViews.overviewView().clearWorkspacePanel();
            attachedPanel = null;
            updateSession();
            updateFocusLinks();
            return;
        }
        contentSlot.removeView(attachedPanel);
        attachedPanel = null;
        viewport.scrollTo(0, 0);
        status.setVisibility(View.VISIBLE);
        updateSession();
        updateFocusLinks();
    }

    void clear() {
        viewport.scrollTo(0, 0);
        titleView.setText("");
        hostStepView.setText("");
        detailsButton.setContentDescription(null);
        detailsButton.setVisibility(View.GONE);
        pcsButton.setVisibility(View.GONE);
        detachPanel();
    }

    void announceRechecked() {
        CharSequence state = sessionStatusView.getText();
        if (state != null && state.length() > 0) {
            sessionStatusView.announceForAccessibility(state);
        }
    }

    @Nullable
    View firstFocusable() {
        if (detailsButton.getVisibility() == View.VISIBLE && detailsButton.isFocusable()) {
            return detailsButton;
        }
        return firstContentControl();
    }

    @Nullable
    View firstContentControl() {
        if (hostState != null && boundRoot != null) {
            for (View control : boundRoot.getFocusables(View.FOCUS_FORWARD)) {
                if (control.isEnabled() && control.isFocusable() && control.isShown()) return control;
            }
            return null;
        }
        if (attachedPanel == null) return refreshButton;
        // The panel and its scroll container are deliberately not focusable. In particular,
        // an interrupted session's sole control is Retry inside a freshly rebuilt scroll body.
        for (View control : attachedPanel.getFocusables(View.FOCUS_FORWARD)) {
            if (control.isEnabled() && control.isFocusable()) return control;
        }
        return null;
    }

    private void updateFocusLinks() {
        int downId = View.NO_ID;
        if (hostState != null) {
            View first = firstContentControl();
            if (first != null && first.getId() != View.NO_ID) downId = first.getId();
        } else if (attachedPanel == null) {
            downId = refreshButton.getId();
        }
        detailsButton.setNextFocusUpId(R.id.home_work);
        detailsButton.setNextFocusDownId(downId);
        actionsRow.setNextFocusUpId(detailsButton.getVisibility() == View.VISIBLE ? detailsButton.getId() : R.id.home_work);
    }

    private void updateSession() {
        Session next;
        if (hostState != null) {
            if (hostState.isBlocked()) {
                next = Session.INTERRUPTED;
            } else if (hostState.isActive()
                    && (hostState.hasAttachment() || attachedPanel != null)) {
                next = Session.CONNECTED;
            } else if (attachedPanel != null) {
                next = attachedPanel.isInterrupted() ? Session.INTERRUPTED : Session.CONNECTED;
            } else {
                next = Session.NONE;
            }
        } else {
            next = attachedPanel == null ? Session.NONE
                    : attachedPanel.isInterrupted() ? Session.INTERRUPTED : Session.CONNECTED;
        }
        if (session == next) return;
        session = next;
        float density = context.getResources().getDisplayMetrics().density;
        int strokeDp = highContrast ? 2 : 1;
        if (session == Session.CONNECTED) {
            int fill = colorAttr(R.attr.glassSelectedFill);
            int rim = colorAttr(R.attr.glassSelectedRim);
            int text = colorAttr(R.attr.glassOnSelected);
            int dotColor = highContrast
                    ? ContextCompat.getColor(context, R.color.nj_hc_color_on_moon)
                    : ContextCompat.getColor(context, R.color.nj_color_moon);
            sessionBadge.setBackground(flatSurfaceDrawable(fill, rim, controlRadiusPx, strokeDp, density));
            sessionDot.setBackground(circleDrawable(dotColor));
            sessionStatusView.setText(R.string.ws_session_connected);
            sessionStatusView.setTextColor(text);
            sessionStatusView.setTypeface(AppTheme.uiTypeface(context, true, Typeface.DEFAULT_BOLD));
        } else {
            int fill = colorAttr(R.attr.glassControlFill);
            int rim = colorAttr(R.attr.glassControlRim);
            int text = colorAttr(com.google.android.material.R.attr.colorOnSurfaceVariant);
            sessionBadge.setBackground(flatSurfaceDrawable(fill, rim, controlRadiusPx, strokeDp, density));
            sessionDot.setBackground(circleDrawable(text));
            sessionStatusView.setText(session == Session.INTERRUPTED ? R.string.ws_interrupted : R.string.ws_no_active_session);
            sessionStatusView.setTextColor(text);
            sessionStatusView.setTypeface(AppTheme.uiTypeface(context, false, Typeface.DEFAULT));
        }
    }

    private MaterialButton createTonalButton(@NonNull String label, int iconRes) {
        MaterialButton button = new MaterialButton(context, null, R.attr.nightjarButtonTonalStyle);
        configureButton(button, label, iconRes);
        int ink = colorAttr(com.google.android.material.R.attr.colorOnSurface);
        button.setBackgroundTintList(ColorStateList.valueOf(colorAttr(R.attr.glassControlFill)));
        button.setTextColor(ink);
        button.setIconTint(ColorStateList.valueOf(ink));
        contrastFocus(button);
        return button;
    }

    private void contrastFocus(MaterialButton button) {
        if (!highContrast) return;
        // The high-contrast theme outlines controls in white at rest. Invert the surface
        // on focus so a remote user can still tell which action is about to run.
        int[][] states = {{android.R.attr.state_focused}, {}};
        int light = colorAttr(R.attr.glassRing);
        int dark = colorAttr(R.attr.glassOnSelected);
        button.setBackgroundTintList(new ColorStateList(states,
                new int[]{light, button.getBackgroundTintList().getDefaultColor()}));
        ColorStateList label = new ColorStateList(states, new int[]{dark, button.getTextColors().getDefaultColor()});
        button.setTextColor(label);
        button.setIconTint(label);
        button.setStrokeColor(new ColorStateList(states, new int[]{dark, button.getStrokeColor().getDefaultColor()}));
    }

    private void configureButton(@NonNull MaterialButton button, @NonNull String label, int iconRes) {
        button.setText(label);
        button.setAllCaps(false);
        button.setCornerRadius(controlRadiusPx);
        button.setMinHeight(touchTargetPx);
        button.setMinimumHeight(touchTargetPx);
        button.setMinWidth(touchTargetPx);
        button.setMinimumWidth(touchTargetPx);
        button.setInsetTop(0);
        button.setInsetBottom(0);
        button.setPadding(spaceL, spaceS, spaceL, spaceS);
        button.setMaxLines(2);
        button.setEllipsize(TextUtils.TruncateAt.END);
        button.setIconResource(iconRes);
        button.setIconGravity(MaterialButton.ICON_GRAVITY_TEXT_START);
        button.setIconSize(iconSizePx);
        button.setIconPadding(spaceS);
        button.setElevation(0f);
        button.setStateListAnimator(null);
        button.setFocusable(true);
        button.setFocusableInTouchMode(false);
        button.setSaveEnabled(false);
        button.setSaveFromParentEnabled(false);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            button.setDefaultFocusHighlightEnabled(false);
        }
    }

    private View createHairline(float density) {
        View line = new View(context);
        line.setBackgroundColor(colorAttr(R.attr.glassSeparator));
        line.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        line.setSaveEnabled(false);
        return line;
    }

    private static Drawable flatSurfaceDrawable(int fill, int rim, int radiusPx, int strokeDp, float density) {
        GradientDrawable drawable = new GradientDrawable();
        drawable.setShape(GradientDrawable.RECTANGLE);
        drawable.setCornerRadius(radiusPx);
        drawable.setColor(fill);
        drawable.setStroke(Math.max(1, Math.round(strokeDp * density)), rim);
        return drawable;
    }

    private static Drawable circleDrawable(int color) {
        GradientDrawable dot = new GradientDrawable();
        dot.setShape(GradientDrawable.OVAL);
        dot.setColor(color);
        return dot;
    }

    private int colorAttr(int attr) {
        return MaterialColors.getColor(context, attr, Color.TRANSPARENT);
    }

    TextView titleView() { return titleView; }
    TextView onlineView() { return onlineView; }
    TextView sessionStatusView() { return sessionStatusView; }
    TextView workspacesTitleView() { return workspacesTitle; }
    TextView limitationView() { return limitationView; }
    TextView hostStepView() { return hostStepView; }
    MaterialButton detailsButton() { return detailsButton; }
    MaterialButton refreshButton() { return refreshButton; }
    MaterialButton gamesButton() { return gamesButton; }
    MaterialButton pcsButton() { return pcsButton; }
    FrameLayout contentSlot() { return contentSlot; }
    @Nullable WorkHostState hostState() { return hostState; }
    @Nullable WorkToolbar workToolbar() { return boundToolbar; }
    @Nullable LinearLayout agentBanner() { return boundAgentBanner; }
    @Nullable TextView agentTitleView() { return boundAgentTitle; }
    @Nullable TextView agentDetailView() { return boundAgentDetail; }
    @Nullable TextView agentFeedbackView() { return boundAgentFeedback; }
    @Nullable MaterialButton agentApproveButton() { return boundAgentApproveButton; }
    @Nullable MaterialButton agentDenyButton() { return boundAgentDenyButton; }
    @Nullable MaterialButton agentPauseButton() { return boundAgentPauseButton; }
    @Nullable MaterialButton agentTakeOverButton() { return boundAgentTakeOverButton; }
    @Nullable MaterialButton agentResetButton() { return boundAgentResetButton; }
    @Nullable WorkWindowSwitcher windowSwitcher() { return boundSwitcher; }
    @Nullable WorkSurfaceHost primarySurfaceHost() { return boundSurfaceHost; }
    @Nullable WorkSubViews workSubViews() { return boundSubViews; }

    /** Constrains wide-screen content width while keeping full width on phones. */
    @SuppressLint("ViewConstructor")
    private static final class MaxWidthLinearLayout extends LinearLayout {
        private final int maxWidthPx;

        MaxWidthLinearLayout(Context context, int maxWidthPx) {
            super(context);
            this.maxWidthPx = maxWidthPx;
        }

        @Override
        protected void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
            int mode = MeasureSpec.getMode(widthMeasureSpec);
            int size = MeasureSpec.getSize(widthMeasureSpec);
            if (maxWidthPx > 0 && mode != MeasureSpec.UNSPECIFIED && size > maxWidthPx) {
                widthMeasureSpec = MeasureSpec.makeMeasureSpec(maxWidthPx, mode);
            }
            super.onMeasure(widthMeasureSpec, heightMeasureSpec);
        }
    }

    /** Places the PC identity block beside Details when spacious, or stacks cleanly on narrow/scaled layouts. */
    @SuppressLint("ViewConstructor")
    private static final class HeaderBandLayout extends ViewGroup {
        private final int horizontalGap;
        private final int verticalGap;
        private final int minTitleWidth;
        private boolean stacked;

        HeaderBandLayout(Context context, int horizontalGap, int verticalGap, int minTitleWidth) {
            super(context);
            this.horizontalGap = horizontalGap;
            this.verticalGap = verticalGap;
            this.minTitleWidth = minTitleWidth;
            setClipChildren(false);
            setClipToPadding(false);
            setSaveEnabled(false);
            setSaveFromParentEnabled(false);
        }

        @Override
        protected void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
            int padH = getPaddingLeft() + getPaddingRight();
            int padV = getPaddingTop() + getPaddingBottom();
            int widthMode = MeasureSpec.getMode(widthMeasureSpec);
            int avail = widthMode == MeasureSpec.UNSPECIFIED
                    ? Integer.MAX_VALUE : Math.max(0, MeasureSpec.getSize(widthMeasureSpec) - padH);

            View primary = getChildCount() > 0 ? getChildAt(0) : null;
            View action = getChildCount() > 1 ? getChildAt(1) : null;
            boolean hasAction = action != null && action.getVisibility() != GONE;

            int actionW = 0;
            int actionH = 0;
            if (hasAction) {
                int actionSpec = widthMode == MeasureSpec.UNSPECIFIED
                        ? MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
                        : MeasureSpec.makeMeasureSpec(avail, MeasureSpec.AT_MOST);
                action.measure(actionSpec, MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED));
                actionW = action.getMeasuredWidth();
                actionH = action.getMeasuredHeight();
            }

            stacked = hasAction && widthMode != MeasureSpec.UNSPECIFIED
                    && (avail - actionW - horizontalGap) < minTitleWidth;

            int primaryW = 0;
            int primaryH = 0;
            if (primary != null && primary.getVisibility() != GONE) {
                int targetW;
                if (widthMode == MeasureSpec.UNSPECIFIED) {
                    targetW = 0;
                } else if (hasAction && !stacked) {
                    targetW = Math.max(0, avail - actionW - horizontalGap);
                } else {
                    targetW = avail;
                }
                int primarySpec = widthMode == MeasureSpec.UNSPECIFIED
                        ? MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
                        : MeasureSpec.makeMeasureSpec(targetW, MeasureSpec.EXACTLY);
                primary.measure(primarySpec, MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED));
                primaryW = primary.getMeasuredWidth();
                primaryH = primary.getMeasuredHeight();
            }

            int totalW;
            int totalH;
            if (!hasAction) {
                totalW = primaryW;
                totalH = primaryH;
            } else if (stacked) {
                totalW = Math.max(primaryW, actionW);
                totalH = primaryH + verticalGap + actionH;
            } else {
                totalW = primaryW + horizontalGap + actionW;
                totalH = Math.max(primaryH, actionH);
            }

            setMeasuredDimension(
                    resolveSize(totalW + padH, widthMeasureSpec),
                    resolveSize(totalH + padV, heightMeasureSpec));
        }

        @Override
        protected void onLayout(boolean changed, int l, int t, int r, int b) {
            boolean rtl = getLayoutDirection() == LAYOUT_DIRECTION_RTL;
            int width = r - l;
            int padLeft = getPaddingLeft();
            int padTop = getPaddingTop();
            int padRight = getPaddingRight();

            View primary = getChildCount() > 0 ? getChildAt(0) : null;
            View action = getChildCount() > 1 ? getChildAt(1) : null;
            boolean hasAction = action != null && action.getVisibility() != GONE;

            int pw = primary != null && primary.getVisibility() != GONE ? primary.getMeasuredWidth() : 0;
            int ph = primary != null && primary.getVisibility() != GONE ? primary.getMeasuredHeight() : 0;
            int aw = hasAction ? action.getMeasuredWidth() : 0;
            int ah = hasAction ? action.getMeasuredHeight() : 0;

            if (!hasAction) {
                if (primary != null && primary.getVisibility() != GONE) {
                    int left = rtl ? width - padRight - pw : padLeft;
                    primary.layout(left, padTop, left + pw, padTop + ph);
                }
                return;
            }

            if (stacked) {
                if (primary != null && primary.getVisibility() != GONE) {
                    int pLeft = rtl ? width - padRight - pw : padLeft;
                    primary.layout(pLeft, padTop, pLeft + pw, padTop + ph);
                }
                int aTop = padTop + ph + verticalGap;
                int aLeft = rtl ? width - padRight - aw : padLeft;
                action.layout(aLeft, aTop, aLeft + aw, aTop + ah);
            } else {
                int rowH = Math.max(ph, ah);
                if (primary != null && primary.getVisibility() != GONE) {
                    int pTop = padTop + (rowH - ph) / 2;
                    int pLeft = rtl ? width - padRight - pw : padLeft;
                    primary.layout(pLeft, pTop, pLeft + pw, pTop + ph);
                }
                int aTop = padTop + (rowH - ah) / 2;
                int aLeft = rtl ? padLeft : width - padRight - aw;
                action.layout(aLeft, aTop, aLeft + aw, aTop + ah);
            }
        }
    }

    /** Wrapping flow layout for status cues and action buttons across narrow phones and scaled fonts. */
    @SuppressLint("ViewConstructor")
    private static final class WrapLayout extends ViewGroup {
        private final int horizontalGap;
        private final int verticalGap;

        WrapLayout(Context context, int horizontalGap, int verticalGap) {
            super(context);
            this.horizontalGap = horizontalGap;
            this.verticalGap = verticalGap;
            setClipChildren(false);
            setClipToPadding(false);
            setSaveEnabled(false);
            setSaveFromParentEnabled(false);
        }

        @Override
        protected void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
            int widthMode = MeasureSpec.getMode(widthMeasureSpec);
            int widthSize = MeasureSpec.getSize(widthMeasureSpec);
            int padH = getPaddingLeft() + getPaddingRight();
            int padV = getPaddingTop() + getPaddingBottom();
            int maxLineWidth = widthMode == MeasureSpec.UNSPECIFIED
                    ? Integer.MAX_VALUE : Math.max(0, widthSize - padH);

            int childWidthSpec = widthMode == MeasureSpec.UNSPECIFIED
                    ? MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
                    : MeasureSpec.makeMeasureSpec(maxLineWidth, MeasureSpec.AT_MOST);
            int childHeightSpec = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED);

            int lineWidth = 0;
            int lineHeight = 0;
            int maxWidth = 0;
            int totalHeight = 0;
            boolean hasVisible = false;

            for (int i = 0; i < getChildCount(); i++) {
                View child = getChildAt(i);
                if (child.getVisibility() == GONE) continue;
                child.measure(childWidthSpec, childHeightSpec);
                int cw = child.getMeasuredWidth();
                int ch = child.getMeasuredHeight();
                if (!hasVisible) {
                    hasVisible = true;
                    lineWidth = cw;
                    lineHeight = ch;
                } else if (lineWidth + horizontalGap + cw <= maxLineWidth) {
                    lineWidth += horizontalGap + cw;
                    lineHeight = Math.max(lineHeight, ch);
                } else {
                    maxWidth = Math.max(maxWidth, lineWidth);
                    totalHeight += lineHeight + verticalGap;
                    lineWidth = cw;
                    lineHeight = ch;
                }
            }
            if (hasVisible) {
                maxWidth = Math.max(maxWidth, lineWidth);
                totalHeight += lineHeight;
            }
            setMeasuredDimension(
                    resolveSize(maxWidth + padH, widthMeasureSpec),
                    resolveSize(totalHeight + padV, heightMeasureSpec));
        }

        @Override
        protected void onLayout(boolean changed, int l, int t, int r, int b) {
            boolean rtl = getLayoutDirection() == LAYOUT_DIRECTION_RTL;
            int width = r - l;
            int padLeft = getPaddingLeft();
            int padRight = getPaddingRight();
            int maxLineWidth = Math.max(0, width - padLeft - padRight);

            int count = getChildCount();
            int rowStart = 0;
            int y = getPaddingTop();
            while (rowStart < count) {
                int rowWidth = 0;
                int rowHeight = 0;
                int rowEnd = rowStart;
                boolean rowHasItem = false;
                while (rowEnd < count) {
                    View child = getChildAt(rowEnd);
                    if (child.getVisibility() == GONE) {
                        rowEnd++;
                        continue;
                    }
                    int cw = child.getMeasuredWidth();
                    int ch = child.getMeasuredHeight();
                    if (!rowHasItem) {
                        rowHasItem = true;
                        rowWidth = cw;
                        rowHeight = ch;
                        rowEnd++;
                    } else if (rowWidth + horizontalGap + cw <= maxLineWidth) {
                        rowWidth += horizontalGap + cw;
                        rowHeight = Math.max(rowHeight, ch);
                        rowEnd++;
                    } else {
                        break;
                    }
                }
                if (!rowHasItem) break;

                int x = 0;
                for (int i = rowStart; i < rowEnd; i++) {
                    View child = getChildAt(i);
                    if (child.getVisibility() == GONE) continue;
                    int cw = child.getMeasuredWidth();
                    int ch = child.getMeasuredHeight();
                    int childTop = y + (rowHeight - ch) / 2;
                    int childLeft = rtl ? (width - padRight - x - cw) : (padLeft + x);
                    child.layout(childLeft, childTop, childLeft + cw, childTop + ch);
                    // Up from a wrapped control should reach the preceding row before Details.
                    if (getNextFocusUpId() != NO_ID) {
                        child.setNextFocusUpId(rowStart == 0 ? getNextFocusUpId() : NO_ID);
                    }
                    x += cw + horizontalGap;
                }
                y += rowHeight + verticalGap;
                rowStart = rowEnd;
            }
        }
    }
}
