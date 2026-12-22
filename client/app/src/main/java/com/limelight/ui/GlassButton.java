package com.limelight.ui;

import android.content.Context;
import android.content.res.ColorStateList;
import android.content.res.Resources;
import android.content.res.TypedArray;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.drawable.GradientDrawable;
import android.util.AttributeSet;

import androidx.core.content.res.ResourcesCompat;
import androidx.core.graphics.ColorUtils;

import com.google.android.material.button.MaterialButton;
import com.google.android.material.color.MaterialColors;
import com.limelight.R;

/** Flat action button with an outside keyboard and controller focus ring. */
public class GlassButton extends MaterialButton {
    private final Motion.Feedback feedback = new Motion.Feedback();
    private final boolean moon;
    private final boolean link;
    private final boolean highContrast;
    private final boolean day;
    private final FocusRing focusRing;
    private final float focusScale;
    private final float pressScale;
    private final GradientDrawable shape = new GradientDrawable();
    private final boolean constructed;

    private boolean danger;
    private int enabledTextColor;

    /** A button that cannot be pressed uses a muted surface and border instead of alpha-washing the capsule. */
    @Override
    public void setEnabled(boolean enabled) {
        super.setEnabled(enabled);
        setAlpha(1f);
        if (constructed) applyLook();
    }

    public GlassButton(Context context, AttributeSet attrs) {
        super(context, attrs);
        TypedArray a = context.obtainStyledAttributes(attrs, R.styleable.GlassButton);
        moon = a.getBoolean(R.styleable.GlassButton_glassMoon, false);
        link = a.getBoolean(R.styleable.GlassButton_glassLink, false);
        a.recycle();
        Resources res = context.getResources();
        AppTheme.Look look = AppTheme.look(context);
        highContrast = look == AppTheme.Look.HIGH_CONTRAST;
        day = look == AppTheme.Look.DAY;
        shape.setCornerRadius(res.getDimension(R.dimen.nj_radius_capsule));
        enabledTextColor = moon
                ? ResourcesCompat.getColor(res, highContrast ? R.color.nj_hc_color_on_moon : R.color.nj_color_on_moon, null)
                : getCurrentTextColor();
        setBackgroundTintList(null);
        setBackground(shape);
        setStateListAnimator(null);
        setElevation(0f);
        boolean reduced = Motion.reduced(context);
        focusScale = reduced ? 1f : ResourcesCompat.getFloat(res, R.dimen.nj_focus_scale_control);
        pressScale = reduced ? 1f : 0.97f;
        focusRing = new FocusRing(this, moon);
        if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.O) setDefaultFocusHighlightEnabled(false);
        constructed = true;
        applyLook();
    }

    private void applyLook() {
        Resources res = getResources();
        int strokePx = Math.max(1, Math.round(res.getDisplayMetrics().density * (highContrast ? 1.5f : 0.85f)));
        if (!isEnabled()) {
            if (link) {
                shape.setColor(Color.TRANSPARENT);
                shape.setStroke(0, Color.TRANSPARENT);
            } else {
                int mutedFill = highContrast ? 0xFF141414 : day ? 0x160F172A : 0xB8141720;
                int mutedRim = highContrast ? ResourcesCompat.getColor(res, R.color.nj_hc_color_rim, null)
                        : day ? 0x260F172A : 0x22FFFFFF;
                shape.setColor(mutedFill);
                shape.setStroke(strokePx, mutedRim);
            }
            int mutedText = highContrast ? 0xB0FFFFFF
                    : ColorUtils.setAlphaComponent(day ? 0xFF111318 : 0xFFF5F7FA, 118);
            setTextColor(mutedText);
            setIconTint(ColorStateList.valueOf(mutedText));
            invalidate();
            return;
        }
        if (danger) {
            int fill = highContrast ? 0xFF2B0D10 : ResourcesCompat.getColor(res,
                    day ? R.color.nj_day_color_danger_soft_fill : R.color.nj_color_danger_soft_fill, null);
            int border = highContrast ? ResourcesCompat.getColor(res, R.color.nj_hc_color_error, null)
                    : ResourcesCompat.getColor(res,
                    day ? R.color.nj_day_color_danger_border : R.color.nj_color_danger_border, null);
            int text = highContrast ? ResourcesCompat.getColor(res, R.color.nj_hc_color_error, null)
                    : ResourcesCompat.getColor(res,
                    day ? R.color.nj_day_color_danger_text : R.color.nj_color_danger_text, null);
            shape.setColor(fill);
            shape.setStroke(Math.max(1, Math.round(res.getDisplayMetrics().density * (highContrast ? 2f : 1.5f))), border);
            setTextColor(text);
            setIconTint(ColorStateList.valueOf(text));
        } else if (moon) {
            shape.setColor(ResourcesCompat.getColor(res, highContrast ? R.color.nj_hc_color_moon : R.color.nj_color_moon, null));
            shape.setStroke(0, Color.TRANSPARENT);
            setTextColor(enabledTextColor);
            setIconTint(ColorStateList.valueOf(enabledTextColor));
        } else if (link) {
            shape.setColor(Color.TRANSPARENT);
            shape.setStroke(0, Color.TRANSPARENT);
            setTextColor(enabledTextColor);
            setIconTint(ColorStateList.valueOf(enabledTextColor));
        } else {
            shape.setColor(MaterialColors.getColor(getContext(), R.attr.glassControlFill, 0));
            shape.setStroke(strokePx, MaterialColors.getColor(getContext(), highContrast
                    ? com.google.android.material.R.attr.colorOnSurface : R.attr.glassControlRim, 0));
            setTextColor(enabledTextColor);
            setIconTint(ColorStateList.valueOf(enabledTextColor));
        }
        invalidate();
    }

    /** Visually isolated outlined soft-danger treatment for destructive actions such as Quit game. */
    public void setDanger() {
        danger = true;
        applyLook();
    }

    @Override
    protected void onFocusChanged(boolean gainFocus, int direction, android.graphics.Rect previously) {
        super.onFocusChanged(gainFocus, direction, previously);
        retarget();
    }

    @Override
    public void setPressed(boolean pressed) {
        boolean changed = pressed != isPressed();
        super.setPressed(pressed);
        if (changed) retarget();
    }

    private void retarget() {
        if (constructed) feedback.move(this, isPressed() ? pressScale : isFocused() ? focusScale : 1f,
                1f, isFocused(), false);
    }

    @Override
    protected void onDetachedFromWindow() {
        feedback.cancel();
        setScaleX(1f);
        setScaleY(1f);
        setTranslationZ(0f);
        super.onDetachedFromWindow();
    }

    @Override
    public void draw(Canvas canvas) {
        super.draw(canvas);
        if (isFocused()) focusRing.drawRing(canvas, 0, 0, getWidth(), getHeight(), shape.getCornerRadius());
    }
}
