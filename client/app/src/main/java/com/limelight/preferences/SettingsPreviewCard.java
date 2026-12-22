package com.limelight.preferences;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.RectF;
import android.os.SystemClock;
import android.util.AttributeSet;
import android.util.TypedValue;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewParent;
import android.widget.LinearLayout;

import androidx.core.content.res.ResourcesCompat;
import androidx.dynamicanimation.animation.FloatValueHolder;
import androidx.dynamicanimation.animation.SpringAnimation;

import com.google.android.material.color.MaterialColors;
import com.limelight.R;
import com.limelight.ui.AppTheme;
import com.limelight.ui.Motion;
import com.limelight.ui.Springs;

/**
 * A flagship interactive settings preview card: renders a calibrated studio visualizer (motion-target
 * oscilloscope for Frame pacing, sunset HDR calibration plate with Before/After split loupe for HDR,
 * or anodized monitor viewport for Video scaling) over the choice caption.
 *
 * Springs smoothly to new choices, animates fluidly at 60 fps while hovered/focused/interacted,
 * supports direct horizontal touch/hover scrubbing on the HDR comparator, freezes cleanly when
 * idle or under Reduced Motion, and drops to pure opaque line schematics in High Contrast.
 */
public class SettingsPreviewCard extends LinearLayout {
    static final int NONE = -1, PACING = 0, TONE = 1, SCALING = 3;
    /** Luxurious calibrated studio viewport height over caption while keeping pickers compact. */
    private static final float PICTURE_DP = 64f, PAD_DP = 10f, GAP_DP = 8f, CHIP_MIN_HEIGHT_DP = 104f;
    // Material's disabled content opacity, as in color/text_on_surface.xml
    private static final float DISABLED_ALPHA = 0.38f;

    private final PreviewInks inks = new PreviewInks();
    private final Paint surface = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final RectF edge = new RectF();
    private final RectF box = new RectF();
    private final float radius, rim, ring;
    private final int pad, gap;
    private final FloatValueHolder progress = new FloatValueHolder(1f);
    private SpringAnimation spring;
    private int fillColor, rimColor, ringColor;
    private String owner;
    private int kind = NONE;
    private float from, to;
    private boolean chosen;

    // Interactive motion / touch-scrub state (active only on focus/hover/scrub when motion is enabled).
    private boolean hovering;
    private boolean scrubbing;
    private float downX, downY;
    private long lastTickMs;
    private boolean ticking;
    private final Runnable ticker = new Runnable() {
        @Override
        public void run() {
            if (!ticking || !isAttachedToWindow()) {
                ticking = false;
                return;
            }
            if (!shouldAnimateLive()) {
                ticking = false;
                lastTickMs = 0L;
                return;
            }
            long now = SystemClock.uptimeMillis();
            if (lastTickMs > 0L) {
                float dt = Math.min(0.05f, Math.max(0f, (now - lastTickMs) / 1000f));
                inks.phase = (inks.phase + dt) % 600f;
            }
            lastTickMs = now;
            invalidate();
            postOnAnimation(this);
        }
    };

    public SettingsPreviewCard(Context context, AttributeSet attrs) {
        super(context, attrs);
        setOrientation(VERTICAL);
        setWillNotDraw(false);
        float dp = getResources().getDisplayMetrics().density;
        inks.dp = dp;
        pad = Math.round(PAD_DP * dp);
        gap = Math.round(GAP_DP * dp);
        setPadding(pad, pad + Math.round(PICTURE_DP * dp) + gap, pad, pad);
        setMinimumHeight(Math.round(CHIP_MIN_HEIGHT_DP * dp));
        radius = getResources().getDimension(R.dimen.nj_radius_control);
        rim = Math.max(1f, dp);
        TypedValue value = new TypedValue();
        ring = context.getTheme().resolveAttribute(R.attr.nightjarFocusRingWidth, value, true)
                ? value.getDimension(getResources().getDisplayMetrics()) : 2f * dp;
        applyLook();
    }

    /** The card's colours for its look, and for the Obsidian Ruby selected container while it is the chosen one. */
    private void applyLook() {
        Context context = getContext();
        AppTheme.Look look = AppTheme.look(context);
        int label = MaterialColors.getColor(context, com.google.android.material.R.attr.colorOnSurface, 0xFFF5F7FA);
        int secondary = MaterialColors.getColor(context, com.google.android.material.R.attr.colorOnSurfaceVariant, 0xFFC7CDD9);
        int onChosen = MaterialColors.getColor(context, R.attr.glassOnSelected, label);
        inks.linesOnly = look == AppTheme.Look.HIGH_CONTRAST;
        inks.dayTheme = look == AppTheme.Look.DAY;
        inks.chosen = chosen;
        if (chosen) {
            inks.accent = inks.linesOnly ? onChosen : 0xFFFF567E;
            inks.neutral = inks.linesOnly ? onChosen : secondary;
        } else {
            inks.accent = ResourcesCompat.getColor(getResources(), look == AppTheme.Look.DAY ? R.color.nj_day_color_moon_ink
                    : inks.linesOnly ? R.color.nj_hc_color_moon : R.color.nj_color_on_selected, null);
            inks.neutral = inks.linesOnly ? label : secondary;
        }
        fillColor = MaterialColors.getColor(context, chosen ? R.attr.glassSelectedFill : R.attr.glassControlFill, 0x14FFFFFF);
        rimColor = MaterialColors.getColor(context, chosen ? R.attr.glassSelectedRim : R.attr.glassControlRim, 0x29FFFFFF);
        ringColor = MaterialColors.getColor(context, R.attr.glassRing, label);
        invalidate();
    }

    /**
     * Shows a picture's state. The same owner (a setting's key) with another state springs from the picture it showed
     * to the new one; a card that showed nothing yet, or another setting's picture, cuts.
     */
    void show(String owner, int kind, float state) {
        boolean same = owner != null && owner.equals(this.owner) && kind == this.kind;
        this.owner = owner;
        this.kind = kind;
        if (same && state == to) return;
        float shown = to;
        land();
        to = state;
        if (!same || Motion.reduced(getContext())) {
            from = state;
            invalidate();
            return;
        }
        from = shown;
        progress.setValue(0f);
        if (spring == null) {
            spring = new SpringAnimation(progress).setSpring(Springs.force(this, Springs.Kind.FOCUS).setFinalPosition(1f));
            spring.setMinimumVisibleChange(1f / 256f);
            spring.addUpdateListener((animation, value, velocity) -> invalidate());
        }
        spring.setStartValue(0f).start();
        invalidate();
    }

    /** Whether the picture is between two states right now. */
    boolean moving() {
        return spring != null && spring.isRunning();
    }

    int kind() {
        return kind;
    }

    /** The state the picture shows, or is on its way to. */
    float state() {
        return to;
    }

    /** The Obsidian Ruby container of the chosen card in a picker. */
    void setChosen(boolean chosen) {
        if (this.chosen == chosen) return;
        this.chosen = chosen;
        setSelected(chosen);
        applyLook();
    }

    boolean chosen() {
        return chosen;
    }

    /** Current normalized Before/After split position (exposed for interactive scrubbing tests). */
    float splitPosition() {
        return inks.split;
    }

    private boolean shouldAnimateLive() {
        return isEnabled() && !Motion.reduced(getContext()) && (hovering || isFocused() || scrubbing);
    }

    private void syncLiveAnimation() {
        inks.interactive = hovering || isFocused() || scrubbing;
        if (shouldAnimateLive()) {
            if (!ticking && isAttachedToWindow()) {
                ticking = true;
                lastTickMs = SystemClock.uptimeMillis();
                postOnAnimation(ticker);
            }
        } else {
            ticking = false;
            lastTickMs = 0L;
            if (Motion.reduced(getContext())) inks.phase = 0f;
            removeCallbacks(ticker);
        }
        invalidate();
    }

    private void land() {
        if (spring != null && spring.isRunning()) spring.cancel();
        progress.setValue(1f);
    }

    @Override
    protected void onDetachedFromWindow() {
        land();
        ticking = false;
        removeCallbacks(ticker);
        super.onDetachedFromWindow();
    }

    @Override
    public void setEnabled(boolean enabled) {
        super.setEnabled(enabled);
        syncLiveAnimation();
    }

    @Override
    protected void drawableStateChanged() {
        super.drawableStateChanged();
        syncLiveAnimation();
    }

    @Override
    protected void onFocusChanged(boolean gainFocus, int direction, android.graphics.Rect previouslyFocusedRect) {
        super.onFocusChanged(gainFocus, direction, previouslyFocusedRect);
        syncLiveAnimation();
    }

    @Override
    public boolean onHoverEvent(MotionEvent event) {
        int action = event.getActionMasked();
        if (action == MotionEvent.ACTION_HOVER_ENTER || action == MotionEvent.ACTION_HOVER_MOVE) {
            hovering = true;
            if (kind == TONE && box.width() > 1f) {
                inks.split = Math.max(0.12f, Math.min(0.88f, (event.getX() - box.left) / box.width()));
            }
            syncLiveAnimation();
        } else if (action == MotionEvent.ACTION_HOVER_EXIT) {
            hovering = false;
            syncLiveAnimation();
        }
        return super.onHoverEvent(event);
    }

    @Override
    public boolean onTouchEvent(MotionEvent event) {
        if (kind == TONE && isEnabled() && box.width() > 1f) {
            int action = event.getActionMasked();
            if (action == MotionEvent.ACTION_DOWN && box.contains(event.getX(), event.getY())) {
                downX = event.getX();
                downY = event.getY();
                scrubbing = false;
            } else if (action == MotionEvent.ACTION_MOVE) {
                float dx = Math.abs(event.getX() - downX);
                float dy = Math.abs(event.getY() - downY);
                if (!scrubbing && dx > 6f * inks.dp && dx > dy) {
                    scrubbing = true;
                    ViewParent parent = getParent();
                    if (parent != null) parent.requestDisallowInterceptTouchEvent(true);
                }
                if (scrubbing) {
                    inks.split = Math.max(0.12f, Math.min(0.88f, (event.getX() - box.left) / box.width()));
                    syncLiveAnimation();
                    return true;
                }
            } else if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
                if (scrubbing) {
                    scrubbing = false;
                    syncLiveAnimation();
                    return true;
                }
            }
        }
        return super.onTouchEvent(event);
    }

    @Override
    protected void onLayout(boolean changed, int left, int top, int right, int bottom) {
        super.onLayout(changed, left, top, right, bottom);
        float floor = getHeight() - pad;
        for (int i = 0; i < getChildCount(); i++) {
            View child = getChildAt(i);
            if (child.getVisibility() != GONE) {
                floor = child.getTop() - gap;
                break;
            }
        }
        box.set(pad, pad, getWidth() - pad, Math.max(pad, floor));
    }

    @Override
    protected void onDraw(Canvas canvas) {
        float half = rim / 2f;
        edge.set(half, half, getWidth() - half, getHeight() - half);
        surface.setStyle(Paint.Style.FILL);
        surface.setColor(fillColor);
        canvas.drawRoundRect(edge, radius, radius, surface);
        surface.setStyle(Paint.Style.STROKE);
        surface.setStrokeWidth(rim);
        surface.setColor(rimColor);
        canvas.drawRoundRect(edge, radius, radius, surface);
        if (isPressed()) {
            surface.setStyle(Paint.Style.FILL);
            surface.setColor(PreviewInks.faded(inks.neutral, 0.12f));
            canvas.drawRoundRect(edge, radius, radius, surface);
        }
        if (isFocused()) {
            half = ring / 2f;
            edge.set(half, half, getWidth() - half, getHeight() - half);
            surface.setStyle(Paint.Style.STROKE);
            surface.setStrokeWidth(ring);
            surface.setColor(ringColor);
            canvas.drawRoundRect(edge, radius, radius, surface);
        }
        if (kind == NONE || box.height() <= 0f || box.width() <= 0f) return;
        inks.dim = isEnabled() ? 1f : DISABLED_ALPHA;
        float t = progress.getValue();
        switch (kind) {
            case PACING:
                PreviewPacing.draw(canvas, box, Math.round(from), Math.round(to), t, inks);
                break;
            case TONE:
                PreviewTone.draw(canvas, box, Math.round(from), Math.round(to), t, inks);
                break;
            default:
                PreviewScaling.draw(canvas, box, Math.round(from), Math.round(to), t, inks);
                break;
        }
        // Subtle luminous selection indicator pip tucked in the top-right corner of the viewport bezel.
        if (chosen && !inks.linesOnly) {
            float dotX = box.right - 7f * inks.dp;
            float dotY = box.top + 7f * inks.dp;
            canvas.drawCircle(dotX, dotY, 4.5f * inks.dp, inks.fill(inks.rubyBright(), 0.34f));
            canvas.drawCircle(dotX, dotY, 2.3f * inks.dp, inks.fill(inks.rubyBright(), 1f));
        }
    }
}
