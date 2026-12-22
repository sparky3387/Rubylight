/** Shared opaque, focus-visible styling helpers for Nightjar's Work destination views. */
package com.limelight.workstation;

import android.content.Context;
import android.content.res.ColorStateList;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.text.TextUtils;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.LinearLayout;
import android.widget.TextView;

import androidx.annotation.NonNull;
import androidx.core.content.ContextCompat;
import androidx.core.widget.TextViewCompat;

import com.google.android.material.button.MaterialButton;
import com.google.android.material.color.MaterialColors;
import com.limelight.R;
import com.limelight.ui.AppTheme;

/** Neutral opaque surfaces, fine dividers, ruby accent and visible focus; never uses blur. */
final class WorkStyle {
    // Zero-blur opaque autonomous-agent tokens (Obsidian Ruby: teal active, amber paused; never Ruby Play #CE1E49).
    static final int AGENT_ACTIVE_BORDER = 0xFF14B8A6;
    static final int AGENT_ACTIVE_FILL = 0xFF0A2422;
    static final int AGENT_ACTIVE_RIM = 0xFF0F766E;
    static final int AGENT_ACTIVE_INK = 0xFF99F6E4;

    static final int AGENT_PAUSED_BORDER = 0xFFF59E0B;
    static final int AGENT_PAUSED_FILL = 0xFF2D1E06;
    static final int AGENT_PAUSED_RIM = 0xFFB45309;
    static final int AGENT_PAUSED_INK = 0xFFFDE68A;

    private WorkStyle() {
    }

    static int dp(Context context, int value) {
        return Math.round(value * context.getResources().getDisplayMetrics().density);
    }

    static int color(Context context, int attr, int fallback) {
        try {
            return MaterialColors.getColor(context, attr, fallback);
        } catch (RuntimeException ignored) {
            return fallback;
        }
    }

    static int surface(Context context) {
        return color(context, com.google.android.material.R.attr.colorSurface, 0xFF12151C);
    }

    static int surfaceVariant(Context context) {
        return color(context, com.google.android.material.R.attr.colorSurfaceVariant, 0xFF20242D);
    }

    static int surfaceContainer(Context context) {
        return color(context, com.google.android.material.R.attr.colorSurfaceContainerHigh, 0xFF2A2F3A);
    }

    static int onSurface(Context context) {
        return color(context, com.google.android.material.R.attr.colorOnSurface, 0xFFF2F4F8);
    }

    static int onSurfaceVariant(Context context) {
        return color(context, com.google.android.material.R.attr.colorOnSurfaceVariant, 0xFFBEC4CF);
    }

    static int separator(Context context) {
        if (AppTheme.isHighContrast(context)) {
            return ContextCompat.getColor(context, R.color.nj_hc_color_rim);
        }
        return color(context, R.attr.glassSeparator, 0xFF3A404C);
    }

    static int accent(Context context) {
        boolean highContrast = AppTheme.isHighContrast(context);
        return ContextCompat.getColor(context,
                highContrast ? R.color.nj_hc_color_moon : R.color.nj_color_moon);
    }

    /** Text-safe accent ink meeting WCAG 4.5:1 (>= 7:1 in High Contrast) over Work surfaces. */
    static int accentInk(Context context) {
        if (AppTheme.isHighContrast(context)) {
            return ContextCompat.getColor(context, R.color.nj_hc_color_moon);
        }
        return ContextCompat.getColor(context,
                AppTheme.look(context) == AppTheme.Look.DAY
                        ? R.color.nj_day_color_moon_ink : R.color.nj_color_moon_ink);
    }

    static int onAccent(Context context) {
        boolean highContrast = AppTheme.isHighContrast(context);
        return ContextCompat.getColor(context,
                highContrast ? R.color.nj_hc_color_on_moon : R.color.nj_color_on_moon);
    }

    static int agentBorder(Context context, boolean paused) {
        if (AppTheme.isHighContrast(context)) {
            return Color.WHITE;
        }
        return paused ? AGENT_PAUSED_BORDER : AGENT_ACTIVE_BORDER;
    }

    static int agentFill(Context context, boolean paused) {
        if (AppTheme.isHighContrast(context)) {
            return Color.BLACK;
        }
        return paused ? AGENT_PAUSED_FILL : AGENT_ACTIVE_FILL;
    }

    static int agentRim(Context context, boolean paused) {
        if (AppTheme.isHighContrast(context)) {
            return ContextCompat.getColor(context, R.color.nj_hc_color_rim);
        }
        return paused ? AGENT_PAUSED_RIM : AGENT_ACTIVE_RIM;
    }

    static int agentInk(Context context, boolean paused) {
        if (AppTheme.isHighContrast(context)) {
            return Color.WHITE;
        }
        return paused ? AGENT_PAUSED_INK : AGENT_ACTIVE_INK;
    }

    static GradientDrawable rounded(Context context, int fill, int stroke, int radiusDp, int strokeDp) {
        GradientDrawable drawable = new GradientDrawable();
        drawable.setShape(GradientDrawable.RECTANGLE);
        drawable.setColor(fill);
        drawable.setCornerRadius(dp(context, radiusDp));
        if (strokeDp > 0) {
            drawable.setStroke(Math.max(1, dp(context, strokeDp)), stroke);
        }
        return drawable;
    }

    static LinearLayout card(Context context) {
        LinearLayout card = new LinearLayout(context);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setPadding(dp(context, 14), dp(context, 12), dp(context, 14), dp(context, 12));
        card.setBackground(rounded(context, surfaceVariant(context), separator(context), 14, 1));
        card.setSaveEnabled(false);
        card.setSaveFromParentEnabled(false);
        return card;
    }

    static TextView text(Context context, CharSequence value) {
        TextView view = new TextView(context);
        view.setText(value);
        view.setTextColor(onSurface(context));
        view.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14);
        view.setLineSpacing(0, 1.15f);
        view.setFocusable(false);
        view.setSaveEnabled(false);
        return view;
    }

    static TextView supporting(Context context, CharSequence value) {
        TextView view = text(context, value);
        view.setTextColor(onSurfaceVariant(context));
        view.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        return view;
    }

    static TextView sectionTitle(Context context, CharSequence value) {
        TextView view = text(context, value);
        view.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16);
        view.setTypeface(AppTheme.uiTypeface(context, true, Typeface.DEFAULT_BOLD));
        view.setPadding(0, dp(context, 4), 0, dp(context, 4));
        return view;
    }

    static View divider(Context context) {
        View line = new View(context);
        line.setBackgroundColor(separator(context));
        line.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        line.setSaveEnabled(false);
        return line;
    }

    static MaterialButton button(Context context, CharSequence label, boolean primary) {
        MaterialButton button = new MaterialButton(context, null, R.attr.nightjarButtonTonalStyle);
        configure(button, context, label, primary);
        return button;
    }

    static MaterialButton smallButton(Context context, CharSequence label, boolean primary) {
        MaterialButton button = new MaterialButton(context, null, R.attr.nightjarButtonTonalStyle);
        configure(button, context, label, primary);
        button.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        button.setPadding(dp(context, 10), dp(context, 6), dp(context, 10), dp(context, 6));
        return button;
    }

    private static void configure(MaterialButton button, Context context, CharSequence label,
                                  boolean primary) {
        int touch = Math.max(dp(context, 48), context.getResources().getDimensionPixelSize(
                R.dimen.home_destination_height));
        button.setText(label);
        button.setAllCaps(false);
        button.setCornerRadius(dp(context, 10));
        button.setMinHeight(touch);
        button.setMinimumHeight(touch);
        button.setMinWidth(touch);
        button.setMinimumWidth(touch);
        button.setInsetTop(0);
        button.setInsetBottom(0);
        button.setPadding(dp(context, 14), dp(context, 8), dp(context, 14), dp(context, 8));
        button.setMaxLines(3);
        button.setEllipsize(TextUtils.TruncateAt.END);
        button.setElevation(0f);
        button.setStateListAnimator(null);
        button.setFocusable(true);
        button.setFocusableInTouchMode(false);
        button.setSaveEnabled(false);
        button.setSaveFromParentEnabled(false);
        int accent = accent(context);
        int ring = color(context, R.attr.glassRing, accent);
        int fill = primary ? accent : surfaceContainer(context);
        int text = primary ? onAccent(context) : onSurface(context);
        button.setBackgroundTintList(new ColorStateList(
                new int[][]{
                        {android.R.attr.state_enabled, android.R.attr.state_focused},
                        {android.R.attr.state_enabled, android.R.attr.state_selected},
                        {android.R.attr.state_enabled, android.R.attr.state_pressed},
                        {-android.R.attr.state_enabled},
                        {}
                },
                new int[]{
                        accent,
                        accent,
                        primary ? accent : surfaceVariant(context),
                        surfaceVariant(context),
                        fill
                }));
        button.setTextColor(new ColorStateList(
                new int[][]{
                        {android.R.attr.state_enabled, android.R.attr.state_focused},
                        {android.R.attr.state_enabled, android.R.attr.state_selected},
                        {-android.R.attr.state_enabled},
                        {}
                },
                new int[]{
                        onAccent(context),
                        onAccent(context),
                        onSurfaceVariant(context),
                        text
                }));
        button.setStrokeColor(new ColorStateList(
                new int[][]{
                        {android.R.attr.state_enabled, android.R.attr.state_focused},
                        {-android.R.attr.state_enabled},
                        {}
                },
                new int[]{
                        ring,
                        separator(context),
                        primary ? accent : color(context, R.attr.glassControlRim, separator(context))
                }));
        button.setStrokeWidth(dp(context, AppTheme.isHighContrast(context) ? 2 : 1));
    }

    static LinearLayout row(Context context) {
        LinearLayout row = new LinearLayout(context);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setSaveEnabled(false);
        row.setSaveFromParentEnabled(false);
        return row;
    }

    static void addWithTopMargin(LinearLayout parent, View child, int topDp) {
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        params.topMargin = dp(parent.getContext(), topDp);
        parent.addView(child, params);
    }
}
