/** Slides the current destination under its label, independently of controller focus. */
package com.limelight.console;

import android.animation.ValueAnimator;
import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.util.AttributeSet;
import android.view.View;
import android.view.animation.DecelerateInterpolator;
import android.widget.LinearLayout;

import com.google.android.material.color.MaterialColors;
import com.limelight.R;
import com.limelight.ui.AppTheme;
import com.limelight.ui.Motion;

public final class HomeTabBar extends LinearLayout {
    private final Paint marker = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final float density;
    private final float radius;
    private ValueAnimator glide;
    private float position;
    private float target;

    public HomeTabBar(Context context, AttributeSet attrs) {
        super(context, attrs);
        marker.setColor(AppTheme.isHighContrast(context)
                ? MaterialColors.getColor(this, R.attr.glassRing)
                : MaterialColors.getColor(this, androidx.appcompat.R.attr.colorPrimary));
        fill.setColor(MaterialColors.getColor(this, R.attr.glassControlFill));
        density = getResources().getDisplayMetrics().density;
        radius = getResources().getDimension(R.dimen.nj_radius_control);
    }

    void select(boolean work, boolean animate) {
        if (glide != null) glide.cancel();
        target = work ? 1f : 0f;
        if (!animate || !isLaidOut() || !Motion.canAnimate(getContext())) {
            position = target;
            invalidate();
            return;
        }
        glide = ValueAnimator.ofFloat(position, target);
        glide.setDuration(180);
        glide.setInterpolator(new DecelerateInterpolator());
        glide.addUpdateListener(value -> {
            position = (float) value.getAnimatedValue();
            invalidate();
        });
        glide.start();
    }

    @Override protected void onDetachedFromWindow() {
        if (glide != null) glide.cancel();
        position = target;
        super.onDetachedFromWindow();
    }

    @Override protected void dispatchDraw(Canvas canvas) {
        View games = getChildAt(0);
        View work = getChildAt(1);
        if (games != null && work != null) {
            float left = games.getLeft() + position * (work.getLeft() - games.getLeft());
            float right = games.getRight() + position * (work.getRight() - games.getRight());
            float bottom = getHeight() - 4f * density;
            float inset = (right - left) * .22f;
            canvas.drawRoundRect(left, 3f * density, right, bottom, radius, radius, fill);
            canvas.drawRoundRect(left + inset, bottom - 3f * density, right - inset, bottom, density, density, marker);
        }
        super.dispatchDraw(canvas);
    }
}
