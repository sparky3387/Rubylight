/** Compact multi-surface window and display switcher for Nightjar Work. */
package com.limelight.workstation;

import android.app.ActivityOptions;
import android.content.ActivityNotFoundException;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Rect;
import android.os.Build;
import android.os.Bundle;
import android.view.View;
import android.view.ViewGroup;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.TextView;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;

/**
 * A compact horizontal strip of the workstation's app windows and displays. On Android devices
 * that support freeform windows it also exposes an explicit launch intent hook; elsewhere the
 * in-app switcher remains available.
 */
public final class WorkWindowSwitcher extends LinearLayout {
    public static final String ACTION_WORK_APP_WINDOW =
            "com.limelight.action.WORK_APP_WINDOW";
    public static final String EXTRA_APP_ID = "com.limelight.extra.WORK_APP_ID";

    /** Notified when the user picks an app window or display surface. */
    public interface SelectionListener {
        default void onSelectApp(@NonNull WorkHostState.App app) { }
        default void onSelectDisplay(@NonNull WorkHostState.Display display) { }
    }

    private final WorkHostState state;
    @Nullable private SelectionListener selectionListener;
    private final LinearLayout strip;
    private final TextView emptyView;
    @Nullable private Long selectedAppId;
    @Nullable private Long selectedDisplayId;
    private boolean open;

    public WorkWindowSwitcher(@NonNull Context context, @NonNull WorkHostState state) {
        super(context);
        this.state = state;
        setOrientation(VERTICAL);
        setBackground(WorkStyle.rounded(context, WorkStyle.surface(context),
                WorkStyle.separator(context), 12, 1));
        setPadding(WorkStyle.dp(context, 8), WorkStyle.dp(context, 8),
                WorkStyle.dp(context, 8), WorkStyle.dp(context, 8));
        setSaveEnabled(false);
        setSaveFromParentEnabled(false);

        HorizontalScrollView scroll = new HorizontalScrollView(context);
        scroll.setHorizontalScrollBarEnabled(false);
        scroll.setFocusable(false);
        scroll.setSaveEnabled(false);
        strip = new LinearLayout(context);
        strip.setOrientation(HORIZONTAL);
        strip.setSaveEnabled(false);
        strip.setSaveFromParentEnabled(false);
        scroll.addView(strip, new HorizontalScrollView.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        addView(scroll, new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        emptyView = WorkStyle.supporting(context, "");
        addView(emptyView, new LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

        render();
        super.setVisibility(View.GONE);
        open = false;
    }

    public void setSelectionListener(@Nullable SelectionListener listener) {
        selectionListener = listener;
    }

    /** Rebuilds the strip from the current state without contacting the host. */
    public void render() {
        Context context = getContext();
        strip.removeAllViews();
        int surfaces = 0;

        for (WorkHostState.App app : state.apps()) {
            MaterialButton button = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_apps_item_id, app.appId)
                            + " · " + WorkSubViews.localizedAppState(context, app.state),
                    false);
            button.setSelected(selectedAppId != null && selectedAppId == app.appId);
            final WorkHostState.App target = app;
            button.setOnClickListener(v -> {
                selectedAppId = target.appId;
                selectedDisplayId = null;
                if (selectionListener != null) selectionListener.onSelectApp(target);
                else if (!"running".equals(target.state)) state.launchApp(target.appId);
                render();
            });
            LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            params.setMarginEnd(WorkStyle.dp(context, 6));
            strip.addView(button, params);
            surfaces++;

            if (supportsFreeformWindows(context)) {
                MaterialButton window = WorkStyle.smallButton(context,
                        context.getString(R.string.ws_apps_open_in_window), false);
                window.setOnClickListener(v -> launchInFreeformWindow(context, target.appId, null));
                LinearLayout.LayoutParams windowParams = new LinearLayout.LayoutParams(
                        ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
                windowParams.setMarginEnd(WorkStyle.dp(context, 8));
                strip.addView(window, windowParams);
            }
        }

        for (WorkHostState.Display display : state.displays()) {
            String label = context.getString(R.string.ws_displays_item_title, display.id)
                    + " · " + display.width + "×" + display.height;
            MaterialButton button = WorkStyle.smallButton(context, label, false);
            button.setSelected(selectedDisplayId != null && selectedDisplayId == display.id);
            final WorkHostState.Display target = display;
            button.setOnClickListener(v -> {
                selectedDisplayId = target.id;
                selectedAppId = null;
                if (selectionListener != null) selectionListener.onSelectDisplay(target);
                render();
            });
            LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            params.setMarginEnd(WorkStyle.dp(context, 6));
            strip.addView(button, params);
            surfaces++;
        }

        if (surfaces == 0) {
            MaterialButton apps = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_switcher_load_apps), false);
            apps.setOnClickListener(v -> state.refreshApps());
            strip.addView(apps);
            MaterialButton displays = WorkStyle.smallButton(context,
                    context.getString(R.string.ws_switcher_load_displays), false);
            displays.setOnClickListener(v -> state.refreshDisplays());
            LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            params.setMarginStart(WorkStyle.dp(context, 6));
            strip.addView(displays, params);
            emptyView.setText(context.getString(R.string.ws_switcher_empty));
            emptyView.setVisibility(View.VISIBLE);
        } else {
            emptyView.setVisibility(View.GONE);
        }
        requestLayout();
    }

    public void toggle() {
        if (open) hide(); else show();
    }

    public void show() {
        open = true;
        super.setVisibility(View.VISIBLE);
        render();
    }

    public void hide() {
        open = false;
        super.setVisibility(View.GONE);
    }

    public boolean isOpen() {
        return open;
    }

    public LinearLayout strip() {
        return strip;
    }

    public int surfaceCount() {
        return state.apps().size() + state.displays().size();
    }

    /** True when the Android device advertises system freeform window management. */
    public static boolean supportsFreeformWindows(@NonNull Context context) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return false;
        return context.getPackageManager().hasSystemFeature(
                PackageManager.FEATURE_FREEFORM_WINDOW_MANAGEMENT);
    }

    /**
     * Builds the explicit freeform-window launch intent for one Work app. The caller checks
     * {@link #supportsFreeformWindows(Context)} first; the intent never carries attachment tokens.
     */
    @NonNull
    public static Intent freeformWindowIntent(@NonNull Context context, long appId) {
        Intent intent = new Intent(ACTION_WORK_APP_WINDOW);
        intent.setPackage(context.getPackageName());
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_MULTIPLE_TASK);
        intent.putExtra(EXTRA_APP_ID, appId);
        return intent;
    }

    /**
     * Tries to open one app surface in a system freeform window when the device supports it.
     * Returns false without throwing when freeform windows are unavailable or no activity handles
     * the launch hook.
     */
    public static boolean launchInFreeformWindow(@NonNull Context context, long appId,
                                                 @Nullable Rect bounds) {
        if (!supportsFreeformWindows(context)) return false;
        Intent intent = freeformWindowIntent(context, appId);
        try {
            if (bounds != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                ActivityOptions options = ActivityOptions.makeBasic();
                options.setLaunchBounds(bounds);
                Bundle bundle = options.toBundle();
                context.startActivity(intent, bundle);
            } else {
                context.startActivity(intent);
            }
            return true;
        } catch (ActivityNotFoundException | SecurityException | IllegalArgumentException ignored) {
            return false;
        }
    }
}
