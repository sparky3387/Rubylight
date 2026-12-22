package com.limelight.ui;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.LinearGradient;
import android.graphics.Outline;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.RectF;
import android.graphics.Shader;
import android.util.AttributeSet;
import android.view.View;
import android.view.ViewOutlineProvider;
import android.widget.LinearLayout;

import androidx.core.content.res.ResourcesCompat;

import com.limelight.R;

import java.util.Collections;
import java.util.Set;
import java.util.WeakHashMap;
import java.util.function.BooleanSupplier;
import java.util.function.IntSupplier;

/**
 * A cover with a fine edge and a separate focus ring. A press pushes it in. While one cover of a {@link Group}
 * has focus the others step back. The art's slot keeps its size whatever is loading, so nothing jumps.
 */
public class CoverCard extends LinearLayout {
    /** Which side the lift of focus keeps still: neither, it grows about the middle; the start edge; the end edge. */
    public static final int LIFT_MIDDLE = 0;
    public static final int LIFT_FROM_START = 1;
    public static final int LIFT_FROM_END = 2;

    /** Covers that step back together. */
    public static final class Group {
        private final Set<CoverCard> cards = Collections.newSetFromMap(new WeakHashMap<>());
        private CoverCard focused;
        private boolean titleAboveShelf;

        /** TV Home already names the focused cover above the shelves. Keep the art and store badge clear. */
        public void setTitleAboveShelf(boolean above) {
            if (titleAboveShelf == above) return;
            titleAboveShelf = above;
            for (CoverCard card : cards) card.invalidate();
        }

        private void set(CoverCard card) {
            CoverCard before = focused;
            focused = card;
            if ((before == null) != (card == null)) {
                for (CoverCard other : cards) other.applyDim();
            } else if (before != null) {
                before.applyDim();
                card.applyDim();
            }
        }

        /** Focus left this card and no other cover took it. */
        private void release(CoverCard card) {
            if (focused == card && !card.showsFocus()) set(null);
        }

        /** No art to dim while nothing is focused. */
        boolean dims(CoverCard card) {
            return focused != null && focused != card;
        }
    }

    private View frame;
    private final Motion.Feedback feedback = new Motion.Feedback();
    private float restScale = 1f;
    private float stepBack;
    private float radius;
    private final Paint rim = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint focusScrim = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final android.text.TextPaint focusTitlePaint = new android.text.TextPaint(Paint.ANTI_ALIAS_FLAG);
    private final Paint focusCuePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Path playTriangle = new Path();
    private final Path focusClip = new Path();
    private CharSequence focusTitle;
    private float focusScrimTop = Float.NaN;
    private float focusScrimBottom = Float.NaN;
    private final float dimAlpha;
    private final float focusScaleUsual;
    private float focusScale;
    private final float pressScale;
    private final FocusRing focusRing;
    private final RectF rect = new RectF();
    private Group group;
    private final Runnable releaser = () -> {
        if (group != null) group.release(this);
    };
    private BooleanSupplier instant = () -> false;
    private IntSupplier liftFrom;
    private int lift = LIFT_MIDDLE;
    private final Path softClip = new Path();
    private final RectF softRect = new RectF();
    private final boolean highContrast;

    public CoverCard(Context context) {
        this(context, null);
    }

    public CoverCard(Context context, AttributeSet attrs) {
        super(context, attrs);
        android.content.res.Resources res = context.getResources();
        setOrientation(VERTICAL);
        setWillNotDraw(false);
        setClipChildren(false);
        setClipToPadding(false);
        highContrast = AppTheme.isHighContrast(context);
        boolean television = GlassForm.of(context) == GlassForm.TELEVISION;
        radius = res.getDimension(R.dimen.glass_cover_radius);
        rim.setStyle(Paint.Style.STROKE);
        rim.setColor(ResourcesCompat.getColor(res, highContrast ? R.color.nj_hc_color_rim : R.color.nj_cover_rim_top, null));
        rim.setStrokeWidth(highContrast ? res.getDimension(R.dimen.nj_glass_chrome_solid_rim_width) : Math.max(1f, res.getDisplayMetrics().density * 0.75f));
        float baseDim = AppTheme.look(context) == AppTheme.Look.DAY
                ? ResourcesCompat.getFloat(res, R.dimen.nj_day_focus_neighbour_alpha)
                : ResourcesCompat.getFloat(res, R.dimen.nj_focus_neighbour_dim);
        dimAlpha = television && !highContrast ? Math.max(baseDim, 0.88f) : baseDim;
        boolean reduced = Motion.reduced(context);
        focusScaleUsual = reduced ? 1f : ResourcesCompat.getFloat(res, television ? R.dimen.nj_focus_scale_cover_tv : R.dimen.nj_focus_scale_cover);
        focusScale = focusScaleUsual;
        pressScale = reduced ? 1f : 0.97f;
        focusRing = new FocusRing(this, false);
        float density = res.getDisplayMetrics().density;
        focusTitlePaint.setColor(ResourcesCompat.getColor(res, highContrast ? R.color.nj_hc_color_label : R.color.nj_color_label, null));
        focusTitlePaint.setTextSize(13f * res.getDisplayMetrics().scaledDensity);
        focusTitlePaint.setFakeBoldText(true);
        focusTitlePaint.setShadowLayer(4f * density, 0f, density, 0xB3000000);
        focusCuePaint.setColor(ResourcesCompat.getColor(res, highContrast ? R.color.nj_hc_color_moon : R.color.nj_color_moon, null));
        focusCuePaint.setStyle(Paint.Style.FILL);
    }

    /** Sets the bold title shown inside the bottom focus scrim when this cover card is focused or hovered. */
    public void setFocusTitle(CharSequence title) {
        this.focusTitle = title;
        invalidate();
    }

    /** The group that steps back together. */
    public void setGroup(Group group) {
        this.group = group;
        if (group != null) group.cards.add(this);
        applyDim();
    }

    /** While this is true (a held key), focus lands at once, with no spring. */
    public void setInstant(BooleanSupplier instant) {
        this.instant = instant;
    }

    /** A hero's cover is already large: a smaller lift. */
    public void setFocusScale(float scale) {
        focusScale = focusScaleUsual == 1f ? 1f : scale;
    }

    /**
     * Asked each time focus arrives: which side the lift keeps still ({@link #LIFT_MIDDLE}, {@link #LIFT_FROM_START} or
     * {@link #LIFT_FROM_END}). A card that rests on its row's margin lifts away from it, so its ring stays on the margin
     * instead of reaching into it; without a source a card lifts about its middle.
     */
    public void setLift(IntSupplier from) {
        liftFrom = from;
    }

    /**
     * The pivot across of a lift to {@code scale}: the middle, or so far outside the frame's start or end edge that the ring's
     * outer side, {@code outset} outside the frame, comes to rest on that edge.
     */
    static float liftPivot(int width, float frameLeft, float frameRight, float outset, float scale, int lift, boolean rtl) {
        if (lift == LIFT_MIDDLE || scale <= 1f) return width / 2f;
        // A point p goes to pivot + (p - pivot) * scale: the pivot that sends the ring's outer side to the frame's edge.
        float out = outset * scale / (scale - 1f);
        boolean left = (lift == LIFT_FROM_START) != rtl;
        return left ? frameLeft - out : frameRight + out;
    }

    private void placePivot() {
        int w = getWidth();
        int h = getHeight();
        if (w == 0 || h == 0) return;
        setPivotX(liftPivot(w, frame == null ? 0 : frame.getLeft(), frame == null ? w : frame.getRight(), focusRing.outset(),
                focusScale, lift, getLayoutDirection() == LAYOUT_DIRECTION_RTL));
        setPivotY(h / 2f);
    }

    @Override
    protected void onLayout(boolean changed, int l, int t, int r, int b) {
        super.onLayout(changed, l, t, r, b);
        placePivot();
    }

    @Override
    protected void onFinishInflate() {
        super.onFinishInflate();
        frame = findViewById(R.id.console_cover_frame);
        if (frame == null) return;
        frame.setOutlineProvider(new ViewOutlineProvider() {
            @Override public void getOutline(View view, Outline outline) {
                outline.setRoundRect(0, 0, view.getWidth(), view.getHeight(), radius);
            }
        });
        frame.setClipToOutline(true);
    }

    @Override
    protected void onDetachedFromWindow() {
        super.onDetachedFromWindow();
        feedback.cancel();
        setScaleX(restScale);
        setScaleY(restScale);
        setTranslationZ(0f);
        removeCallbacks(releaser);
        releaser.run();
    }

    private void applyDim() {
        if (frame != null) frame.setAlpha(group != null && group.dims(this) ? dimAlpha : 1f - stepBack * (1f - dimAlpha));
    }

    /**
     * A carousel's place for this cover: its scale at rest and how far it stepped back, 0 to 1. A press and focus go on top
     * of the scale. While pressed the animation keeps its own target and the next change takes this one up.
     */
    public void setRest(float scale, float back) {
        if (scale == restScale && back == stepBack) return;
        restScale = scale;
        stepBack = back;
        applyDim();
        if (isPressed()) return;
        feedback.cancel();
        float at = scale * (showsFocus() ? focusScale : 1f);
        setScaleX(at);
        setScaleY(at);
    }

    /** A full-width feature keeps its outline inside the viewport. */
    public void setEdgeToEdge() {
        radius = 0;
        setFocusScale(1f);
        if (frame != null) frame.invalidateOutline();
    }

    @Override
    public boolean hasOverlappingRendering() {
        return false;
    }

    @Override
    protected void onFocusChanged(boolean gainFocus, int direction, android.graphics.Rect previously) {
        super.onFocusChanged(gainFocus, direction, previously);
        onFocusShown(gainFocus);
    }

    /** Whether this card shows focus now. A card in a grid shows the grid's selection instead (GridCover). */
    protected boolean showsFocus() {
        return isFocused();
    }

    protected final void onFocusShown(boolean shown) {
        if (shown && liftFrom != null) {
            int from = liftFrom.getAsInt();
            if (from != lift || from != LIFT_MIDDLE) {
                lift = from;
                placePivot();
            }
        }
        if (group != null) {
            // A move between covers loses focus here before the next one gains it: on the next turn, if at all.
            if (shown) group.set(this);
            else if (group.focused == this) post(releaser);
        }
        retarget();
        invalidate();
    }

    @Override
    public void setPressed(boolean pressed) {
        boolean changed = pressed != isPressed();
        super.setPressed(pressed);
        if (changed) retarget();
    }

    @Override
    public void setHovered(boolean hovered) {
        boolean changed = hovered != isHovered();
        super.setHovered(hovered);
        if (changed) invalidate();
    }

    private void retarget() {
        float target = restScale * (isPressed() ? pressScale : showsFocus() ? focusScale : 1f);
        feedback.move(this, target, restScale, showsFocus(), instant.getAsBoolean());
    }

    void finishFeedback() {
        feedback.finish();
    }

    /** A card coming back from the recycled pool starts at rest. */
    public void reset() {
        feedback.move(this, restScale * (showsFocus() ? focusScale : 1f), restScale, showsFocus(), true);
        applyDim();
    }

    /**
     * A software canvas, which draws a picture of this view (a screenshot, a drag shadow), knows no outline clip: there the
     * art is clipped to the same round rectangle by hand, so no square corner shows behind the rim.
     */
    @Override
    protected boolean drawChild(Canvas canvas, View child, long drawingTime) {
        if (child != frame || canvas.isHardwareAccelerated()) return super.drawChild(canvas, child, drawingTime);
        int saved = canvas.save();
        softClip.rewind();
        softRect.set(child.getLeft(), child.getTop(), child.getRight(), child.getBottom());
        softClip.addRoundRect(softRect, radius, radius, Path.Direction.CW);
        canvas.clipPath(softClip);
        boolean more = super.drawChild(canvas, child, drawingTime);
        canvas.restoreToCount(saved);
        return more;
    }

    @Override
    protected void dispatchDraw(Canvas canvas) {
        if (frame == null) {
            super.dispatchDraw(canvas);
            return;
        }
        // An artwork-free feature still has a focused title and action.
        View target = frame.getVisibility() == GONE ? this : frame;
        float l = target == this ? 0 : frame.getLeft();
        float t = target == this ? 0 : frame.getTop();
        float r = l + target.getWidth();
        float b = t + target.getHeight();
        boolean focused = showsFocus();
        if (focused) focusRing.drawHalo(canvas, l, t, r, b, radius);
        super.dispatchDraw(canvas);
        if ((focused || isHovered()) && focusTitle != null && focusTitle.length() > 0
                && (group == null || !group.titleAboveShelf)) {
            drawFocusOverlay(canvas, l, t, r, b);
        }
        if (radius > 0 || highContrast) {
            float inset = rim.getStrokeWidth() / 2f;
            rect.set(l + inset, t + inset, r - inset, b - inset);
            canvas.drawRoundRect(rect, radius, radius, rim);
        }
        if (focused) {
            float inset = radius == 0 ? focusRing.outset() : 0;
            focusRing.drawRing(canvas, l + inset, t + inset, r - inset, b - inset, radius);
        }
    }

    /** Bottom focus scrim revealing bold game title + subtle Ruby play cue without cluttering unfocused covers. */
    private void drawFocusOverlay(Canvas canvas, float l, float t, float r, float b) {
        float w = r - l;
        float h = b - t;
        if (w <= 0f || h <= 0f) return;
        float density = getResources().getDisplayMetrics().density;
        float band = Math.min(h * 0.44f, 68f * density);
        float scrimTop = b - band;
        if (scrimTop != focusScrimTop || b != focusScrimBottom || focusScrim.getShader() == null) {
            focusScrimTop = scrimTop;
            focusScrimBottom = b;
            focusScrim.setShader(new LinearGradient(0f, scrimTop, 0f, b,
                    new int[] {0x00090A0D, 0xC8090A0D, 0xF0090A0D}, new float[] {0f, 0.55f, 1f}, Shader.TileMode.CLAMP));
        }
        int save = canvas.save();
        focusClip.rewind();
        softRect.set(l, t, r, b);
        focusClip.addRoundRect(softRect, radius, radius, Path.Direction.CW);
        canvas.clipPath(focusClip);
        canvas.drawRect(l, scrimTop, r, b, focusScrim);
        boolean rtl = getLayoutDirection() == LAYOUT_DIRECTION_RTL;
        float padX = 10f * density;
        float padBottom = 10f * density;
        float tri = 8f * density;
        float baseline = b - padBottom;
        float triCenterY = baseline - focusTitlePaint.getTextSize() * 0.34f;
        playTriangle.rewind();
        if (rtl) {
            float triRight = r - padX;
            playTriangle.moveTo(triRight, triCenterY - tri * 0.55f);
            playTriangle.lineTo(triRight - tri * 0.85f, triCenterY);
            playTriangle.lineTo(triRight, triCenterY + tri * 0.55f);
        } else {
            playTriangle.moveTo(l + padX, triCenterY - tri * 0.55f);
            playTriangle.lineTo(l + padX + tri * 0.85f, triCenterY);
            playTriangle.lineTo(l + padX, triCenterY + tri * 0.55f);
        }
        playTriangle.close();
        canvas.drawPath(playTriangle, focusCuePaint);
        // Reserve bottom-end space for the corner store micro-badge (right in LTR, left in RTL).
        float textEdge = rtl ? (r - padX - tri - 5f * density) : (l + padX + tri + 5f * density);
        float avail = rtl ? Math.max(0f, textEdge - (l + 34f * density)) : Math.max(0f, (r - 34f * density) - textEdge);
        if (avail > 16f * density) {
            CharSequence ellipsized = android.text.TextUtils.ellipsize(focusTitle,
                    focusTitlePaint, avail, android.text.TextUtils.TruncateAt.END);
            focusTitlePaint.setTextAlign(rtl ? Paint.Align.RIGHT : Paint.Align.LEFT);
            canvas.drawText(ellipsized, 0, ellipsized.length(), textEdge, baseline, focusTitlePaint);
            focusTitlePaint.setTextAlign(Paint.Align.LEFT);
        }
        canvas.restoreToCount(save);
    }
}
