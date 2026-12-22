package com.limelight.binding.input.pad;

import android.annotation.SuppressLint;
import android.content.Context;
import android.content.res.Resources;
import android.graphics.Canvas;
import android.graphics.DashPathEffect;
import android.graphics.Paint;
import android.graphics.Rect;
import android.graphics.RectF;
import android.graphics.Typeface;
import android.os.Build;
import android.os.SystemClock;
import android.text.TextPaint;
import android.view.MotionEvent;
import android.view.View;

import androidx.core.content.ContextCompat;
import androidx.core.graphics.ColorUtils;
import androidx.core.view.ViewCompat;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Locale;

import com.limelight.R;
import com.limelight.binding.input.LayoutStick;
import com.limelight.ui.AppTheme;
import com.limelight.ui.Haptics;
import com.limelight.ui.Motion;

/**
 * The full-screen editing and live-test surface behind {@link PadEditor}'s dock: in Edit Mode it
 * draws the dimmed stream, dot grid, controls with outlines, corner resize handles, mirror symmetry
 * ghost guides, smart-alignment guides, and a live floating scale/position badge while dragging or
 * resizing. In instant Live Test / Play Mode ({@link PadEditor#isTestMode}) every control on the
 * draft layout becomes multi-touch interactive with real press glows, halos, stick deflection,
 * spring-back, and touchpad trails without exiting Studio or sending host input.
 */
@SuppressLint("ViewConstructor") // Created by PadEditor.
final class PadEditorSurface extends View {
    /** How far outside a control's box its outline and its corner handles are drawn, in dp. */
    static final float OUTLINE_DP = 3;
    /** In dp, and not in the tokens: the outline's corner radius and a corner handle's weight. */
    private static final float OUTLINE_RADIUS_DP = 10, HANDLE_WEIGHT_DP = 3.5f;
    /** Dots mark every third grid intersection. Snapping still uses the full grid. */
    private static final int GRID_EVERY = 3;
    private static final PadLayout.Control[] CONTROLS = PadLayout.Control.values();
    /** A guide's light around its line: this many times as wide, at this share of its colour. */
    private static final float GUIDE_SPILL = 4, GUIDE_SPILL_ALPHA = .22f;
    private static final int MAX_TEST_POINTERS = 6;

    private final PadEditor editor;
    private final PadPainter painter;
    private final PadLayout draft;
    private final PadSnapGrid snap;
    private final PadCustomInspector.TouchZoneDrawer touchZoneDrawer;
    private final float density, gridStep, handle;
    private final boolean highContrast;
    private final Paint scrim = new Paint(), testScrim = new Paint(), grid = new Paint(),
            guide = new Paint(Paint.ANTI_ALIAS_FLAG), guideSpill = new Paint(Paint.ANTI_ALIAS_FLAG),
            faint = new Paint(Paint.ANTI_ALIAS_FLAG), picked = new Paint(Paint.ANTI_ALIAS_FLAG),
            under = new Paint(Paint.ANTI_ALIAS_FLAG), ghostEdge = new Paint(Paint.ANTI_ALIAS_FLAG),
            ghostFill = new Paint(Paint.ANTI_ALIAS_FLAG), hudFill = new Paint(Paint.ANTI_ALIAS_FLAG),
            hudRim = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final TextPaint hudText = new TextPaint(Paint.ANTI_ALIAS_FLAG);
    private final RectF rect = new RectF(), auxRect = new RectF();
    private final Paint touchFill = new Paint(), touchEdge = new Paint(Paint.ANTI_ALIAS_FLAG);
    private float[] gridPoints;
    private final float[] box = new float[4], other = new float[4];
    private final PadPainter.State idle = new PadPainter.State(), pointerIdle = new PadPainter.State();
    private float offsetX, offsetY, pinchDistance, pinchWidth, pinchHeight, anchorX, anchorY, downX, downY;
    /** A finger that has moved this far along an axis is dragging along it, not tapping. */
    private final float slop;
    private boolean dragging, pinching, movedX, movedY;
    /** Whether this gesture has changed the layout yet: its first change is what Undo takes back. */
    private boolean changing;
    /** The corner handle being dragged ({@link #corner}'s bits), or -1. */
    private int resizing = -1;

    // Zero-allocation Live Test / Play Mode state (100% local preview; zero host packets sent).
    private final PadPainter.State[] testStates = new PadPainter.State[CONTROLS.length];
    private final int[] testHeldParts = new int[CONTROLS.length];
    private final long[][] testReleasedAt = new long[CONTROLS.length][PadPainter.PARTS];
    private final int[] testPointerIds = new int[MAX_TEST_POINTERS];
    private final PadLayout.Control[] testPointerControl = new PadLayout.Control[MAX_TEST_POINTERS];
    private final String[] testPointerCustomId = new String[MAX_TEST_POINTERS];
    private final float[] testPointerOriginX = new float[MAX_TEST_POINTERS];
    private final float[] testPointerOriginY = new float[MAX_TEST_POINTERS];
    private final StringBuilder hudBuilder = new StringBuilder(64);
    private long lastTestFrameMs;
    private final String testIdleHint;

    PadEditorSurface(Context context, PadEditor editor, PadPainter painter, PadLayout draft, float density) {
        super(context);
        this.editor = editor;
        this.painter = painter;
        this.draft = draft;
        this.density = density;
        this.touchZoneDrawer = new PadCustomInspector.TouchZoneDrawer(context, density);
        this.testIdleHint = context.getString(R.string.controller_live_try);
        Resources resources = context.getResources();
        gridStep = resources.getDimension(R.dimen.nj_pad_studio_grid);
        handle = resources.getDimension(R.dimen.nj_pad_studio_handle);
        snap = new PadSnapGrid(gridStep, resources.getDimension(R.dimen.nj_pad_studio_snap_distance));
        slop = android.view.ViewConfiguration.get(context).getScaledTouchSlop();
        highContrast = AppTheme.isHighContrast(context);
        scrim.setColor(highContrast ? 0xCC000000 : 0x99000000);
        testScrim.setColor(highContrast ? 0x88000000 : 0x42000000);
        grid.setColor(ContextCompat.getColor(context,
                highContrast ? R.color.nj_hc_color_rim : R.color.nj_pad_studio_grid_color));
        grid.setStrokeCap(Paint.Cap.ROUND);
        grid.setStrokeWidth(Math.max(1, 2 * density));
        grid.setAlpha(highContrast ? 128 : 64);
        int guideColor = ContextCompat.getColor(context,
                highContrast ? R.color.nj_hc_color_moon : R.color.nj_pad_studio_guide_color);
        float guideWidth = resources.getDimension(R.dimen.nj_pad_studio_guide_width);
        touchFill.setColor(ColorUtils.setAlphaComponent(guideColor, highContrast ? 48 : 30));
        touchEdge.setColor(guideColor);
        touchEdge.setStrokeWidth(guideWidth);
        touchEdge.setStyle(Paint.Style.STROKE);
        touchEdge.setPathEffect(new DashPathEffect(new float[] {5 * density, 4 * density}, 0));
        guide.setColor(guideColor);
        guide.setStrokeWidth(highContrast ? Math.max(guideWidth, 2f * density) : guideWidth);
        guideSpill.setColor(ColorUtils.setAlphaComponent(guideColor,
                Math.round(android.graphics.Color.alpha(guideColor) * GUIDE_SPILL_ALPHA)));
        guideSpill.setStrokeWidth(guideWidth * GUIDE_SPILL);
        ghostEdge.setStyle(Paint.Style.STROKE);
        ghostEdge.setStrokeWidth((highContrast ? 1.8f : 1.3f) * density);
        ghostEdge.setColor(ColorUtils.setAlphaComponent(guideColor, highContrast ? 235 : 170));
        ghostEdge.setPathEffect(new DashPathEffect(new float[] {6 * density, 4 * density}, 0));
        ghostFill.setColor(ColorUtils.setAlphaComponent(guideColor, highContrast ? 28 : 22));
        hudFill.setColor(highContrast ? 0xFF000000 : 0xEB151821);
        hudRim.setStyle(Paint.Style.STROKE);
        hudRim.setStrokeWidth((highContrast ? 1.5f : 1f) * density);
        hudRim.setColor(highContrast ? guideColor : ColorUtils.setAlphaComponent(guideColor, 0xCC));
        hudText.setColor(0xFFFFFFFF);
        hudText.setTextAlign(Paint.Align.CENTER);
        hudText.setTextSize(12f * density);
        hudText.setTypeface(AppTheme.uiTypeface(context, true, Typeface.create("sans-serif-medium", Typeface.NORMAL)));
        // Every control's touch box, faintly; the picked one's in the studio's accent over a dark hairline.
        faint.setStyle(Paint.Style.STROKE);
        faint.setStrokeWidth(Math.max(1, (highContrast ? 1.5f : 1f) * density));
        faint.setColor(ContextCompat.getColor(context,
                highContrast ? R.color.nj_hc_color_rim : R.color.nj_pad_studio_inspector_rim));
        picked.setStyle(Paint.Style.STROKE);
        picked.setColor(ContextCompat.getColor(context,
                highContrast ? R.color.nj_hc_color_moon : R.color.nj_pad_studio_selected_rim));
        under.setStyle(Paint.Style.STROKE);
        under.setColor(ContextCompat.getColor(context, R.color.nj_pad_skin_shadow));
        // The sticks show the deadzone they play with.
        idle.deadzone = editor.stickDeadzone();
        for (int i = 0; i < CONTROLS.length; i++) {
            testStates[i] = new PadPainter.State();
            testStates[i].deadzone = idle.deadzone;
        }
        Arrays.fill(testPointerIds, MotionEvent.INVALID_POINTER_ID);
    }

    /** How many alignment guides the surface shows now, for tests. */
    int guides() {
        return snap.guides();
    }

    /** Clears all live-test touches, presses, stick deflections, and animations. */
    void resetTestPlay() {
        Arrays.fill(testPointerIds, MotionEvent.INVALID_POINTER_ID);
        Arrays.fill(testPointerControl, null);
        Arrays.fill(testPointerCustomId, null);
        Arrays.fill(testHeldParts, 0);
        for (int i = 0; i < CONTROLS.length; i++) {
            testStates[i].clear();
            Arrays.fill(testReleasedAt[i], 0L);
        }
        lastTestFrameMs = 0L;
        invalidate();
    }

    /** Whether {@code control} is currently pressed/active in Live Test Mode, for tests. */
    boolean isTestPressed(PadLayout.Control control) {
        if (control == null) return false;
        PadPainter.State st = testStates[control.ordinal()];
        return st.pressed || st.flags != 0 || st.stickActive;
    }

    /** Current stick test deflection {@code (x, y)} in Live Test Mode, for tests. */
    float[] testStickDeflection(PadLayout.Control control) {
        if (control == null) return new float[] {0f, 0f};
        PadPainter.State st = testStates[control.ordinal()];
        return new float[] {st.stickX, st.stickY};
    }

    @Override
    protected void onSizeChanged(int w, int h, int oldw, int oldh) {
        super.onSizeChanged(w, h, oldw, oldh);
        float step = gridStep * GRID_EVERY;
        int cols = (int) (w / step), rows = (int) (h / step);
        gridPoints = new float[cols * rows * 2];
        int n = 0;
        for (int y = 1; y <= rows; y++) {
            for (int x = 1; x <= cols; x++) {
                gridPoints[n++] = x * step;
                gridPoints[n++] = y * step;
            }
        }
        updateGestureExclusion(w, h);
    }

    @Override
    protected void onLayout(boolean changed, int left, int top, int right, int bottom) {
        super.onLayout(changed, left, top, right, bottom);
        updateGestureExclusion(right - left, bottom - top);
    }

    /**
     * Excludes left and right edge bands (capped at Android's 200 dp per-edge budget) so dragging
     * controls near screen edges does not accidentally trigger system back gestures.
     */
    private void updateGestureExclusion(int w, int h) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q || w <= 0 || h <= 0) return;
        int edgeWidth = Math.min(w / 2, Math.round(32 * density));
        int bandHeight = Math.min(h, Math.round(200 * density));
        int top = Math.max(0, (h - bandHeight) / 2);
        int bottom = top + bandHeight;
        List<Rect> rects = new ArrayList<>(2);
        rects.add(new Rect(0, top, edgeWidth, bottom));
        rects.add(new Rect(Math.max(0, w - edgeWidth), top, w, bottom));
        ViewCompat.setSystemGestureExclusionRects(this, rects);
    }

    @Override
    protected void onDraw(Canvas canvas) {
        float width = getWidth(), height = getHeight();
        if (editor.isTestMode()) {
            drawTestMode(canvas, width, height);
            return;
        }

        canvas.drawRect(0, 0, width, height, scrim);
        if (gridPoints != null) canvas.drawPoints(gridPoints, grid);
        float base = editor.baseOpacity();
        PadLayout.Control selected = editor.selected();
        touchZoneDrawer.draw(getContext(), canvas, draft, width, height, editor.selectedZoneId());
        // The extra touch area sits behind all visible controls in play. Show it there too so
        // players can see what growing the slider does and where a neighbouring button wins.
        if (selected != null && editor.onSurface(selected) && draft.spec(selected).reach > PadLayout.MIN_REACH) {
            draft.bounds(selected, width, height, density, box);
            touchArea(box, draft.spec(selected).reach, rect);
            canvas.drawRect(rect, touchFill);
            canvas.drawRect(rect, touchEdge);
        }

        // Mirror symmetry ghost guide when dragging or resizing a control that has a visible twin.
        if (selected != null && (dragging || resizing >= 0 || pinching)) {
            drawMirrorSymmetryGhost(canvas, selected, width, height);
        }

        for (PadLayout.Control control : CONTROLS) {
            if (!editor.onSurface(control)) continue;
            PadLayout.Spec spec = draft.spec(control);
            draft.bounds(control, width, height, density, box);
            // Show the real opacity, but never so faint that a control cannot be found. The skin fades its own
            // paints, so no control needs a layer.
            painter.setOpacity(Math.max(.35f, base * spec.opacity / 100f));
            painter.draw(canvas, control, box[0], box[1], box[2], box[3], previewState(control));
            painter.setOpacity(1);
            if (control != selected && (base * spec.opacity < 35 || !editor.hasSelection())) outline(canvas, false);
        }
        PadCustomInspector.drawCustomButtons(editor.skin(), canvas, draft, width, height, density, base, box);
        String selectedBtnId = editor.selectedButtonId();
        for (PadCustomButton button : draft.customButtons()) {
            if (button.id.equals(selectedBtnId)) continue;
            button.bounds(width, height, density, box);
            outline(canvas, false);
        }
        // The picked control, button, or zone's outline and handles over every item.
        if (selectedBounds(width, height, box)) {
            outline(canvas, true);
        }

        drawAlignmentGuides(canvas, width, height);

        // Live floating precision badge while actively moving, resizing, or pinching an item.
        if (changing && (dragging || resizing >= 0 || pinching) && selectedBounds(width, height, box)) {
            drawEditPrecisionBadge(canvas, width, height);
        }
    }

    /** Renders the instant multi-touch Live Test / Play Mode right inside Studio. */
    private void drawTestMode(Canvas canvas, float width, float height) {
        long now = SystemClock.uptimeMillis();
        boolean reduced = Motion.reduced(getContext());
        boolean keepAnimating = stepTestAnimations(now, reduced);

        canvas.drawRect(0, 0, width, height, testScrim);
        float base = editor.baseOpacity();

        // Draw live press halos under controls first so ruby spill glows cleanly beneath buttons.
        for (PadLayout.Control control : CONTROLS) {
            if (!editor.onSurface(control)) continue;
            PadLayout.Spec spec = draft.spec(control);
            PadPainter.State st = testStateFor(control, now);
            draft.bounds(control, width, height, density, box);
            float alpha = activeAlpha(base * spec.opacity / 100f, st);
            painter.setOpacity(alpha);
            painter.drawHalo(canvas, control, box[0], box[1], box[2], box[3], st);
        }
        // Draw controls themselves with live stick/button/touchpad states.
        for (PadLayout.Control control : CONTROLS) {
            if (!editor.onSurface(control)) continue;
            PadLayout.Spec spec = draft.spec(control);
            PadPainter.State st = testStateFor(control, now);
            draft.bounds(control, width, height, density, box);
            float alpha = activeAlpha(base * spec.opacity / 100f, st);
            painter.setOpacity(alpha);
            painter.draw(canvas, control, box[0], box[1], box[2], box[3], st);
        }
        painter.setOpacity(1);

        // Draw custom KBM buttons and highlight any currently pressed in Test Mode.
        PadCustomInspector.drawCustomButtons(editor.skin(), canvas, draft, width, height, density, base, box);
        for (PadCustomButton button : draft.customButtons()) {
            if (!isTestCustomPressed(button.id)) continue;
            button.bounds(width, height, density, box);
            float pad = 2 * density;
            rect.set(box[0] - pad, box[1] - pad, box[0] + box[2] + pad, box[1] + box[3] + pad);
            float r = button.shape == PadCustomButton.Shape.ROUND ? Math.min(rect.width(), rect.height()) / 2f
                    : 10 * density;
            canvas.drawRoundRect(rect, r, r, ghostFill);
            picked.setStrokeWidth(2.4f * density);
            canvas.drawRoundRect(rect, r, r, picked);
        }

        drawTestHudPill(canvas, width, height);

        if (keepAnimating) {
            postInvalidateOnAnimation();
        }
    }

    private float activeAlpha(float resting, PadPainter.State st) {
        float vis = Math.max(.35f, resting);
        boolean active = st.pressed || st.flags != 0 || st.stickActive;
        if (active) return Math.max(vis, PadControlView.PRESSED_ALPHA);
        float maxEase = 0f;
        for (int i = 0; i < PadPainter.PARTS; i++) {
            if (st.press[i] > maxEase) maxEase = st.press[i];
        }
        return vis + (Math.max(vis, PadControlView.PRESSED_ALPHA) - vis) * maxEase;
    }

    private PadPainter.State testStateFor(PadLayout.Control control, long now) {
        PadPainter.State st = testStates[control.ordinal()];
        st.now = now;
        st.deadzone = editor.stickDeadzone();
        if (control == PadLayout.Control.POINTER_PAD) {
            st.label = painter.pointerLabel(draft.pointerMode() == PadLayout.PointerMode.CAMERA);
        }
        return st;
    }

    private boolean stepTestAnimations(long now, boolean reduced) {
        float dt = lastTestFrameMs > 0 && now >= lastTestFrameMs
                ? Math.min(0.067f, (now - lastTestFrameMs) / 1000f) : 0f;
        lastTestFrameMs = now;
        boolean running = false;
        float rebound = dt <= 0f ? 1f : 1f - (float) Math.exp(-18f * dt);

        for (int idx = 0; idx < CONTROLS.length; idx++) {
            PadLayout.Control control = CONTROLS[idx];
            PadPainter.State st = testStates[idx];
            long[] released = testReleasedAt[idx];
            for (int p = 0; p < PadPainter.PARTS; p++) {
                if (released[p] == 0L) continue;
                if (reduced) {
                    st.press[p] = 0f;
                    released[p] = 0L;
                } else {
                    float level = PadPainter.easeBack(now - released[p]);
                    st.press[p] = level;
                    if (level <= 0f) {
                        released[p] = 0L;
                    } else {
                        running = true;
                    }
                }
            }
            // Smooth spring-back for released analog sticks in Live Test Mode.
            if (control.shape == PadLayout.Shape.STICK && !st.stickActive
                    && (st.stickX != 0f || st.stickY != 0f)) {
                if (reduced) {
                    st.stickX = 0f;
                    st.stickY = 0f;
                } else {
                    st.stickX *= (1f - rebound);
                    st.stickY *= (1f - rebound);
                    if (Math.hypot(st.stickX, st.stickY) < 0.015f) {
                        st.stickX = 0f;
                        st.stickY = 0f;
                    } else {
                        running = true;
                    }
                }
            }
            if (st.trailShows(now)) {
                running = true;
            }
        }
        return running;
    }

    private void drawTestHudPill(Canvas canvas, float width, float height) {
        hudBuilder.setLength(0);
        for (PadLayout.Control control : CONTROLS) {
            if (!editor.onSurface(control)) continue;
            PadPainter.State st = testStates[control.ordinal()];
            if (control.shape == PadLayout.Shape.STICK && st.stickActive) {
                int pct = Math.min(100, Math.round((float) Math.hypot(st.stickX, st.stickY) * 100f));
                appendHudToken(control == PadLayout.Control.LEFT_STICK ? "L " + pct + "%"
                        : control == PadLayout.Control.RIGHT_STICK ? "R " + pct + "%"
                        : "WASD");
            } else if (st.pressed || st.flags != 0) {
                appendHudToken(PadEditorPanel.name(getContext(), control, draft.glyph()));
            }
        }
        for (int i = 0; i < MAX_TEST_POINTERS; i++) {
            if (testPointerIds[i] != MotionEvent.INVALID_POINTER_ID && testPointerCustomId[i] != null) {
                PadCustomButton btn = draft.customButton(testPointerCustomId[i]);
                if (btn != null) appendHudToken(btn.effectiveLabel());
            }
        }
        boolean hasActive = hudBuilder.length() > 0;
        String text = hasActive ? hudBuilder.toString() : testIdleHint;
        float textW = hudText.measureText(text);
        float pillW = Math.min(width - 24 * density, textW + 24 * density);
        float pillH = 28 * density;
        float cy = Math.min(height - pillH, 24 * density);
        auxRect.set(width / 2f - pillW / 2f, cy - pillH / 2f, width / 2f + pillW / 2f, cy + pillH / 2f);
        canvas.drawRoundRect(auxRect, pillH / 2f, pillH / 2f, hudFill);
        hudRim.setColor(hasActive ? guide.getColor()
                : ColorUtils.setAlphaComponent(0xFFFFFFFF, highContrast ? 220 : 72));
        canvas.drawRoundRect(auxRect, pillH / 2f, pillH / 2f, hudRim);
        hudText.setColor(hasActive ? guide.getColor() : 0xFFE5E9F0);
        float baseline = auxRect.centerY() - (hudText.ascent() + hudText.descent()) * 0.5f;
        canvas.drawText(text, auxRect.centerX(), baseline, hudText);
    }

    private void appendHudToken(String token) {
        if (token == null || token.isEmpty()) return;
        if (hudBuilder.length() > 0) hudBuilder.append(" · ");
        hudBuilder.append(token);
    }

    private void drawMirrorSymmetryGhost(Canvas canvas, PadLayout.Control selected, float width, float height) {
        PadLayout.Control twin = PadSnapGrid.twin(selected);
        if (twin == null || !editor.onSurface(twin)) return;
        float radius = OUTLINE_RADIUS_DP * density;
        if (editor.mirror() && editor.carried() == twin) {
            // Mirror Lock ON: highlight the symmetrically linked twin while gliding in lockstep.
            draft.bounds(twin, width, height, density, other);
            float pad = OUTLINE_DP * density;
            auxRect.set(other[0] - pad, other[1] - pad, other[0] + other[2] + pad, other[1] + other[3] + pad);
            canvas.drawRoundRect(auxRect, radius, radius, ghostFill);
            canvas.drawRoundRect(auxRect, radius, radius, ghostEdge);
            return;
        }
        // Mirror Lock OFF: show a subtle ghost target at the exact mirrored twin position.
        draft.bounds(twin, width, height, density, other);
        float mirrorLeft = width - other[0] - other[2];
        float mirrorTop = other[1];
        auxRect.set(mirrorLeft, mirrorTop, mirrorLeft + other[2], mirrorTop + other[3]);
        boolean lockedMirror = snap.kindX == PadSnapGrid.MIRROR || snap.kindY == PadSnapGrid.MIRROR;
        if (lockedMirror) {
            canvas.drawRoundRect(auxRect, radius, radius, ghostFill);
        }
        canvas.drawRoundRect(auxRect, radius, radius, ghostEdge);
        // Subtle symmetry target crosshair at ghost center.
        float gx = auxRect.centerX(), gy = auxRect.centerY(), arm = 4 * density;
        canvas.drawLine(gx - arm, gy, gx + arm, gy, guide);
        canvas.drawLine(gx, gy - arm, gx, gy + arm, guide);
    }

    private void drawAlignmentGuides(Canvas canvas, float width, float height) {
        float half = guide.getStrokeWidth() / 2;
        float tick = 5 * density;
        if (!Float.isNaN(snap.guideX)) {
            float x = Math.max(half, Math.min(width - half, snap.guideX));
            canvas.drawLine(x, 0, x, height, guideSpill);
            canvas.drawLine(x, 0, x, height, guide);
            if (snap.kindX == PadSnapGrid.CENTRE || snap.kindX == PadSnapGrid.MIRROR) {
                float midY = height / 2f;
                canvas.drawLine(x - tick, midY, x + tick, midY, guide);
            }
        }
        if (!Float.isNaN(snap.guideY)) {
            float y = Math.max(half, Math.min(height - half, snap.guideY));
            canvas.drawLine(0, y, width, y, guideSpill);
            canvas.drawLine(0, y, width, y, guide);
            if (snap.kindY == PadSnapGrid.CENTRE || snap.kindY == PadSnapGrid.MIRROR) {
                float midX = width / 2f;
                canvas.drawLine(midX, y - tick, midX, y + tick, guide);
            }
        }
    }

    private void drawEditPrecisionBadge(Canvas canvas, float width, float height) {
        String label;
        if (resizing >= 0 || pinching) {
            PadLayout.Control sel = editor.selected();
            PadCustomButton btn = editor.selectedButton();
            PadTouchZone zone = editor.selectedZone();
            if (sel != null) {
                label = PadEditorPanel.sizeLabel(draft.spec(sel));
            } else if (btn != null) {
                label = String.format(Locale.getDefault(), "%d %%", Math.round(btn.scale() * 100f));
            } else if (zone != null) {
                label = Math.round((zone.right - zone.left) * 100f) + "% × "
                        + Math.round((zone.bottom - zone.top) * 100f) + "%";
            } else {
                return;
            }
        } else {
            int px = Math.round((box[0] + box[2] / 2f) * 100f / Math.max(1f, width));
            int py = Math.round((box[1] + box[3] / 2f) * 100f / Math.max(1f, height));
            String suffix = (snap.kindX == PadSnapGrid.MIRROR || snap.kindY == PadSnapGrid.MIRROR) ? " ⇄"
                    : (snap.kindX == PadSnapGrid.CENTRE || snap.kindY == PadSnapGrid.CENTRE) ? " ┼" : "";
            label = px + "% · " + py + "%" + suffix;
        }
        float tw = hudText.measureText(label);
        float pillW = tw + 18 * density;
        float pillH = 24 * density;
        float cx = Math.max(pillW / 2f + 8 * density, Math.min(width - pillW / 2f - 8 * density, box[0] + box[2] / 2f));
        float top = box[1] - OUTLINE_DP * density - pillH - 8 * density;
        if (top < 8 * density) {
            top = Math.min(height - pillH - 8 * density, box[1] + box[3] + OUTLINE_DP * density + 8 * density);
        }
        auxRect.set(cx - pillW / 2f, top, cx + pillW / 2f, top + pillH);
        canvas.drawRoundRect(auxRect, pillH / 2f, pillH / 2f, hudFill);
        hudRim.setColor(guide.getColor());
        canvas.drawRoundRect(auxRect, pillH / 2f, pillH / 2f, hudRim);
        hudText.setColor(0xFFFFFFFF);
        float baseline = auxRect.centerY() - (hudText.ascent() + hudText.descent()) * 0.5f;
        canvas.drawText(label, auxRect.centerX(), baseline, hudText);
    }

    /** Match the pixel rounding of ModernController's reach layer, including odd widths and heights. */
    static void touchArea(float[] bounds, float reach, RectF out) {
        int width = Math.round(bounds[2]), height = Math.round(bounds[3]);
        int grownWidth = Math.round(width * reach), grownHeight = Math.round(height * reach);
        int left = Math.round(bounds[0]) - (grownWidth - width) / 2;
        int top = Math.round(bounds[1]) - (grownHeight - height) / 2;
        out.set(left, top, left + grownWidth, top + grownHeight);
    }

    /**
     * The outline around the control in {@link #box}: a faint line, or for the picked one the studio's accent with a
     * handle at each corner, which is the outline's own corner drawn heavy for the length of a handle.
     */
    private void outline(Canvas canvas, boolean selected) {
        float pad = OUTLINE_DP * density, radius = OUTLINE_RADIUS_DP * density;
        rect.set(box[0] - pad, box[1] - pad, box[0] + box[2] + pad, box[1] + box[3] + pad);
        if (!selected) {
            canvas.drawRoundRect(rect, radius, radius, faint);
            return;
        }
        if (dragging || resizing >= 0 || pinching) {
            canvas.drawRoundRect(rect, radius, radius, guideSpill);
        }
        float line = guide.getStrokeWidth(), weight = HANDLE_WEIGHT_DP * density, hair = Math.max(1, density);
        under.setStrokeWidth(line + 2 * hair);
        canvas.drawRoundRect(rect, radius, radius, under);
        picked.setStrokeWidth(line);
        canvas.drawRoundRect(rect, radius, radius, picked);
        // Two handles never meet along a side, however small the control.
        float leg = Math.min(handle, Math.min(rect.width(), rect.height()) / 2 - 2 * density);
        float out = weight + hair;
        for (int corner = 0; corner < 4; corner++) {
            boolean right = (corner & PadEditor.RIGHT_CORNER) != 0, bottom = (corner & PadEditor.BOTTOM_CORNER) != 0;
            float x = right ? rect.right : rect.left, y = bottom ? rect.bottom : rect.top;
            int saved = canvas.save();
            canvas.clipRect(right ? x - leg : x - out, bottom ? y - leg : y - out, right ? x + out : x + leg,
                    bottom ? y + out : y + leg);
            under.setStrokeWidth(weight + 2 * hair);
            canvas.drawRoundRect(rect, radius, radius, under);
            picked.setStrokeWidth(weight);
            canvas.drawRoundRect(rect, radius, radius, picked);
            canvas.restoreToCount(saved);
        }
    }

    /** What a control shows at rest here: the pointer touchpad its mode's word, as it does in play. */
    PadPainter.State previewState(PadLayout.Control control) {
        if (control != PadLayout.Control.POINTER_PAD) return idle;
        pointerIdle.label = painter.pointerLabel(draft.pointerMode() == PadLayout.PointerMode.CAMERA);
        return pointerIdle;
    }

    private PadLayout.Control hit(float x, float y) {
        PadLayout.Control[] controls = PadLayout.Control.values();
        float slop = 8 * density;
        // The last drawn is on top, so it wins.
        for (int i = controls.length - 1; i >= 0; i--) {
            if (!editor.onSurface(controls[i])) continue;
            draft.bounds(controls[i], getWidth(), getHeight(), density, box);
            if (x >= box[0] - slop && x <= box[0] + box[2] + slop && y >= box[1] - slop && y <= box[1] + box[3] + slop) {
                return controls[i];
            }
        }
        return null;
    }

    /**
     * The picked control's corner handle under ({@code x}, {@code y}), as {@link PadEditor#RIGHT_CORNER} and
     * {@link PadEditor#BOTTOM_CORNER} bits, or -1. Each handle takes a 48 dp touch around the corner it is drawn on;
     * inside the control only a corner's quarter counts, so a small control's middle still moves it.
     */
    private boolean selectedBounds(float width, float height, float[] out) {
        PadLayout.Control selected = editor.selected();
        if (selected != null && editor.onSurface(selected)) {
            draft.bounds(selected, width, height, density, out);
            return true;
        }
        PadCustomButton button = editor.selectedButton();
        if (button != null) {
            button.bounds(width, height, density, out);
            return true;
        }
        PadTouchZone zone = editor.selectedZone();
        if (zone != null) {
            zone.pixelBounds(width, height, out);
            return true;
        }
        return false;
    }

    private int corner(float x, float y) {
        if (!selectedBounds(getWidth(), getHeight(), box)) return -1;
        float reach = PadLayout.MIN_TOUCH_DP / 2 * density, outline = OUTLINE_DP * density;
        float insideX = Math.min(reach, box[2] / 4), insideY = Math.min(reach, box[3] / 4);
        boolean inside = x > box[0] && x < box[0] + box[2] && y > box[1] && y < box[1] + box[3];
        int best = -1;
        float bestDistance = Float.MAX_VALUE;
        for (int corner = 0; corner < 4; corner++) {
            boolean right = (corner & PadEditor.RIGHT_CORNER) != 0, bottom = (corner & PadEditor.BOTTOM_CORNER) != 0;
            float cornerX = right ? box[0] + box[2] : box[0], cornerY = bottom ? box[1] + box[3] : box[1];
            float handleX = cornerX + (right ? outline : -outline), handleY = cornerY + (bottom ? outline : -outline);
            if (Math.abs(x - handleX) > reach || Math.abs(y - handleY) > reach) continue;
            if (inside && (Math.abs(x - cornerX) > insideX || Math.abs(y - cornerY) > insideY)) continue;
            float distance = (float) Math.hypot(x - handleX, y - handleY);
            if (distance < bestDistance) {
                best = corner;
                bestDistance = distance;
            }
        }
        return best;
    }

    private boolean isTestCustomPressed(String id) {
        if (id == null) return false;
        for (int i = 0; i < MAX_TEST_POINTERS; i++) {
            if (testPointerIds[i] != MotionEvent.INVALID_POINTER_ID && id.equals(testPointerCustomId[i])) {
                return true;
            }
        }
        return false;
    }

    private boolean onTestTouchEvent(MotionEvent event) {
        float w = getWidth(), h = getHeight();
        long now = SystemClock.uptimeMillis();
        int action = event.getActionMasked();
        switch (action) {
            case MotionEvent.ACTION_DOWN:
            case MotionEvent.ACTION_POINTER_DOWN: {
                int idx = event.getActionIndex();
                int pid = event.getPointerId(idx);
                float x = event.getX(idx), y = event.getY(idx);
                int slot = allocateTestPointer(pid);
                if (slot < 0) break;
                PadCustomButton custom = PadCustomInspector.hitButton(draft, x, y, w, h, density, box);
                if (custom != null) {
                    testPointerCustomId[slot] = custom.id;
                    testPointerControl[slot] = null;
                    Haptics.feedback(this, Haptics.Event.SNAP_GRID);
                } else {
                    PadLayout.Control control = hit(x, y);
                    testPointerControl[slot] = control;
                    testPointerCustomId[slot] = null;
                    if (control != null) {
                        draft.bounds(control, w, h, density, box);
                        testPointerOriginX[slot] = box[0] + box[2] / 2f;
                        testPointerOriginY[slot] = box[1] + box[3] / 2f;
                        Haptics.feedback(this, Haptics.Event.SNAP_GRID);
                    }
                }
                rebuildTestStates(event, -1, w, h, now);
                break;
            }
            case MotionEvent.ACTION_MOVE:
                rebuildTestStates(event, -1, w, h, now);
                break;
            case MotionEvent.ACTION_POINTER_UP: {
                int upIdx = event.getActionIndex();
                int upId = event.getPointerId(upIdx);
                releaseTestPointer(upId);
                rebuildTestStates(event, upId, w, h, now);
                break;
            }
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL:
                Arrays.fill(testPointerIds, MotionEvent.INVALID_POINTER_ID);
                Arrays.fill(testPointerControl, null);
                Arrays.fill(testPointerCustomId, null);
                rebuildTestStates(event, -2, w, h, now);
                break;
            default:
                break;
        }
        invalidate();
        return true;
    }

    private int allocateTestPointer(int pointerId) {
        int free = -1;
        for (int i = 0; i < MAX_TEST_POINTERS; i++) {
            if (testPointerIds[i] == pointerId) return i;
            if (free < 0 && testPointerIds[i] == MotionEvent.INVALID_POINTER_ID) free = i;
        }
        if (free >= 0) testPointerIds[free] = pointerId;
        return free;
    }

    private void releaseTestPointer(int pointerId) {
        for (int i = 0; i < MAX_TEST_POINTERS; i++) {
            if (testPointerIds[i] == pointerId) {
                testPointerIds[i] = MotionEvent.INVALID_POINTER_ID;
                testPointerControl[i] = null;
                testPointerCustomId[i] = null;
            }
        }
    }

    /** Recomputes every control's live test state from all active multi-touch pointers. */
    private void rebuildTestStates(MotionEvent event, int ignorePointerId, float w, float h, long now) {
        boolean reduced = Motion.reduced(getContext());
        // Reset instant inputs; preserve easing press arrays & spring-back stick positions.
        for (int idx = 0; idx < CONTROLS.length; idx++) {
            PadPainter.State st = testStates[idx];
            st.flags = 0;
            st.pressed = false;
            st.stickActive = false;
            st.touchX = Float.NaN;
            st.touchY = Float.NaN;
        }
        if (ignorePointerId != -2) {
            for (int slot = 0; slot < MAX_TEST_POINTERS; slot++) {
                int pid = testPointerIds[slot];
                if (pid == MotionEvent.INVALID_POINTER_ID || pid == ignorePointerId) continue;
                PadLayout.Control control = testPointerControl[slot];
                if (control == null || !editor.onSurface(control)) continue;
                int pIdx = event.findPointerIndex(pid);
                if (pIdx < 0) continue;
                float x = event.getX(pIdx), y = event.getY(pIdx);
                draft.bounds(control, w, h, density, box);
                float localX = x - box[0], localY = y - box[1];
                PadPainter.State st = testStates[control.ordinal()];
                switch (control.shape) {
                    case STICK: {
                        float travel = Math.max(1f, PadPainter.travel(Math.min(box[2], box[3])));
                        float dx = (x - testPointerOriginX[slot]) / travel;
                        float dy = (testPointerOriginY[slot] - y) / travel;
                        float mag = (float) Math.hypot(dx, dy);
                        if (mag > 1f) {
                            dx /= mag;
                            dy /= mag;
                        }
                        st.stickActive = true;
                        st.stickX = dx;
                        st.stickY = dy;
                        if (control == PadLayout.Control.WASD) {
                            float dz = Math.max(0.15f, editor.stickDeadzone());
                            if (mag >= dz) {
                                st.flags |= LayoutStick.directions(dx, dy, LayoutStick.DPAD_DIAGONAL);
                            }
                        }
                        break;
                    }
                    case FACE:
                        st.flags |= PadInput.face(localX, localY, box[2], box[3], draft.facesSwapped());
                        break;
                    case DPAD:
                        st.flags |= PadInput.dpad(localX, localY, box[2], box[3]);
                        break;
                    case PAD:
                    case TOUCHPAD:
                        st.pressed = true;
                        st.touchX = Math.max(0f, Math.min(box[2], localX));
                        st.touchY = Math.max(0f, Math.min(box[3], localY));
                        st.trail(st.touchX, st.touchY, now);
                        break;
                    default:
                        st.pressed = true;
                        st.flags |= PadInput.buttonFlag(control);
                        break;
                }
            }
        }
        // Update per-part press & release ease timestamps.
        for (int idx = 0; idx < CONTROLS.length; idx++) {
            PadLayout.Control control = CONTROLS[idx];
            PadPainter.State st = testStates[idx];
            int held = PadPainter.heldParts(control, st, draft.facesSwapped());
            int prev = testHeldParts[idx];
            if (held != prev) {
                for (int p = 0; p < PadPainter.PARTS; p++) {
                    boolean on = (held & (1 << p)) != 0;
                    boolean was = (prev & (1 << p)) != 0;
                    if (on) {
                        st.press[p] = 1f;
                        testReleasedAt[idx][p] = 0L;
                    } else if (was && !reduced) {
                        testReleasedAt[idx][p] = now;
                    } else if (was) {
                        st.press[p] = 0f;
                        testReleasedAt[idx][p] = 0L;
                    }
                }
                testHeldParts[idx] = held;
            }
        }
    }

    @SuppressLint("ClickableViewAccessibility") // Editing gestures; the dock's buttons are the accessible path.
    @Override
    public boolean onTouchEvent(MotionEvent event) {
        if (editor.isTestMode()) {
            return onTestTouchEvent(event);
        }
        PadLayout.Control selected = editor.selected();
        PadCustomButton selectedBtn = editor.selectedButton();
        PadTouchZone selectedZone = editor.selectedZone();
        float w = getWidth(), h = getHeight();
        switch (event.getActionMasked()) {
            case MotionEvent.ACTION_DOWN: {
                pinching = false;
                changing = false;
                movedX = movedY = false;
                downX = event.getX();
                downY = event.getY();
                snap.release();
                // A corner handle of the picked item wins over whatever lies under it.
                resizing = corner(event.getX(), event.getY());
                if (resizing >= 0 && selectedBounds(w, h, box)) {
                    dragging = false;
                    boolean right = (resizing & PadEditor.RIGHT_CORNER) != 0;
                    boolean bottom = (resizing & PadEditor.BOTTOM_CORNER) != 0;
                    offsetX = (right ? box[0] + box[2] : box[0]) - event.getX();
                    offsetY = (bottom ? box[1] + box[3] : box[1]) - event.getY();
                    anchorX = right ? box[0] : box[0] + box[2];
                    anchorY = bottom ? box[1] : box[1] + box[3];
                    break;
                }
                PadCustomButton hitBtn = PadCustomInspector.hitButton(draft, event.getX(), event.getY(), w, h, density, box);
                if (hitBtn != null) {
                    editor.selectButton(hitBtn.id);
                    dragging = true;
                    hitBtn.bounds(w, h, density, box);
                    offsetX = box[0] + box[2] / 2 - event.getX();
                    offsetY = box[1] + box[3] / 2 - event.getY();
                    break;
                }
                PadLayout.Control control = hit(event.getX(), event.getY());
                if (control != null) {
                    editor.select(control);
                    dragging = true;
                    draft.bounds(control, w, h, density, box);
                    offsetX = box[0] + box[2] / 2 - event.getX();
                    offsetY = box[1] + box[3] / 2 - event.getY();
                    break;
                }
                PadTouchZone hitZone = PadCustomInspector.hitZone(draft, event.getX(), event.getY(), w, h, box);
                if (hitZone != null) {
                    editor.selectZone(hitZone.id);
                    dragging = true;
                    hitZone.pixelBounds(w, h, box);
                    offsetX = box[0] + box[2] / 2 - event.getX();
                    offsetY = box[1] + box[3] / 2 - event.getY();
                    break;
                }
                editor.select(null);
                dragging = false;
                break;
            }
            case MotionEvent.ACTION_POINTER_DOWN:
                if (editor.hasSelection() && event.getPointerCount() == 2) {
                    pinching = true;
                    dragging = false;
                    resizing = -1;
                    snap.release();
                    pinchDistance = distance(event);
                    if (selected != null) {
                        pinchWidth = draft.spec(selected).widthScale;
                        pinchHeight = draft.spec(selected).heightScale;
                    } else if (selectedBtn != null) {
                        pinchWidth = selectedBtn.widthScale;
                        pinchHeight = selectedBtn.heightScale;
                    } else if (selectedZone != null) {
                        pinchWidth = selectedZone.right - selectedZone.left;
                        pinchHeight = selectedZone.bottom - selectedZone.top;
                    }
                }
                break;
            case MotionEvent.ACTION_MOVE:
                if (pinching && event.getPointerCount() >= 2 && pinchDistance > 0) {
                    float factor = distance(event) / pinchDistance;
                    if (selected != null) {
                        change(selected);
                        draft.scaleFrom(selected, pinchWidth, pinchHeight, factor, w, h, density);
                        editor.carryTwin(selected);
                        editor.changed();
                    } else if (selectedBtn != null) {
                        changeCustom();
                        selectedBtn.scaleFrom(pinchWidth, pinchHeight, factor, w, h, density);
                        editor.changed();
                    } else if (selectedZone != null) {
                        changeCustom();
                        float cx = (selectedZone.left + selectedZone.right) / 2f;
                        float cy = (selectedZone.top + selectedZone.bottom) / 2f;
                        float hw = Math.max(PadTouchZone.MIN_SIZE / 2f, Math.min(0.5f, pinchWidth * factor / 2f));
                        float hh = Math.max(PadTouchZone.MIN_SIZE / 2f, Math.min(0.5f, pinchHeight * factor / 2f));
                        float nl = Math.max(0f, Math.min(1f - 2f * hw, cx - hw));
                        float nt = Math.max(0f, Math.min(1f - 2f * hh, cy - hh));
                        selectedZone.setBounds(nl, nt, nl + 2f * hw, nt + 2f * hh);
                        editor.changed();
                    }
                } else if ((resizing >= 0 || dragging) && editor.hasSelection()) {
                    // A tap that trembles moves nothing, and a drag straight along one axis leaves the other alone:
                    // each axis follows once the finger has really set off along it.
                    movedX |= Math.abs(event.getX() - downX) >= slop;
                    movedY |= Math.abs(event.getY() - downY) >= slop;
                    if (!movedX && !movedY) break;
                    float tx = event.getX() + offsetX;
                    float ty = event.getY() + offsetY;
                    if (selected != null) {
                        if (resizing >= 0) resize(selected, tx, ty);
                        else drag(selected, tx, ty);
                    } else if (selectedBtn != null) {
                        if (resizing >= 0) resizeButton(selectedBtn, tx, ty);
                        else dragButton(selectedBtn, tx, ty);
                    } else if (selectedZone != null) {
                        if (resizing >= 0) resizeZone(selectedZone, tx, ty);
                        else dragZone(selectedZone, tx, ty);
                    }
                }
                break;
            case MotionEvent.ACTION_POINTER_UP:
                // The pinch ends; the remaining finger does not jump the control.
                pinching = false;
                break;
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL:
                dragging = false;
                pinching = false;
                changing = false;
                resizing = -1;
                snap.release();
                invalidate();
                editor.stepBack(false);
                editor.keepPanelClear();
                editor.updatePanel();
                break;
            default:
                break;
        }
        return true;
    }

    /**
     * The gesture is about to change {@code control} for the first time: Undo's step, the twin a lock carries, and
     * the dock steps back until the finger lifts, so the control and its guides show through it.
     */
    private void change(PadLayout.Control control) {
        if (changing) return;
        changing = true;
        editor.beginChange(control);
        editor.stepBack(true);
    }

    private void changeCustom() {
        if (changing) return;
        changing = true;
        editor.recordCheckpoint();
        editor.stepBack(true);
    }

    private void linesCustom(String skipButtonId) {
        float width = getWidth(), height = getHeight();
        snap.begin(width, height);
        for (PadLayout.Control control : PadLayout.Control.values()) {
            if (!editor.onSurface(control)) continue;
            draft.bounds(control, width, height, density, other);
            snap.neighbour(other[0], other[1], other[2], other[3]);
        }
        for (PadCustomButton b : draft.customButtons()) {
            if (b.id.equals(skipButtonId)) continue;
            b.bounds(width, height, density, other);
            snap.neighbour(other[0], other[1], other[2], other[3]);
        }
    }

    private void dragButton(PadCustomButton btn, float x, float y) {
        float width = getWidth(), height = getHeight(), heldX = snap.guideX, heldY = snap.guideY;
        changeCustom();
        btn.bounds(width, height, density, box);
        linesCustom(btn.id);
        snap.move(x, y, box[2], box[3]);
        if (!movedX) snap.keepX(box[0] + box[2] / 2);
        if (!movedY) snap.keepY(box[1] + box[3] / 2);
        btn.moveTo(snap.x, snap.y, width, height, density);
        tick(heldX, heldY);
        invalidate();
    }

    private void resizeButton(PadCustomButton btn, float x, float y) {
        float width = getWidth(), height = getHeight(), heldX = snap.guideX, heldY = snap.guideY;
        float minPx = PadCustomButton.MIN_TOUCH_DP * density;
        boolean right = (resizing & PadEditor.RIGHT_CORNER) != 0, bottom = (resizing & PadEditor.BOTTOM_CORNER) != 0;
        changeCustom();
        btn.bounds(width, height, density, box);
        linesCustom(btn.id);
        snap.size(x, y, anchorX, anchorY, right, bottom, minPx, minPx);
        if (!movedX) snap.keepX(right ? box[0] + box[2] : box[0]);
        if (!movedY) snap.keepY(bottom ? box[1] + box[3] : box[1]);
        float left = right ? anchorX : snap.x, top = bottom ? anchorY : snap.y;
        float rw = Math.abs(snap.x - anchorX), rh = Math.abs(snap.y - anchorY);
        if (btn.shape == PadCustomButton.Shape.ROUND) {
            float side = Math.max(rw, rh);
            if (!right) left = anchorX - side;
            if (!bottom) top = anchorY - side;
            rw = rh = side;
        }
        btn.setBounds(left, top, rw, rh, width, height, density);
        tick(heldX, heldY);
        editor.changed();
    }

    private void dragZone(PadTouchZone zone, float x, float y) {
        float width = getWidth(), height = getHeight(), heldX = snap.guideX, heldY = snap.guideY;
        if (width <= 0f || height <= 0f) return;
        changeCustom();
        zone.pixelBounds(width, height, box);
        linesCustom("");
        snap.move(x, y, box[2], box[3]);
        if (!movedX) snap.keepX(box[0] + box[2] / 2);
        if (!movedY) snap.keepY(box[1] + box[3] / 2);
        float nw = box[2] / width, nh = box[3] / height;
        float nl = Math.max(0f, Math.min(1f - nw, (snap.x - box[2] / 2f) / width));
        float nt = Math.max(0f, Math.min(1f - nh, (snap.y - box[3] / 2f) / height));
        zone.setBounds(nl, nt, nl + nw, nt + nh);
        tick(heldX, heldY);
        invalidate();
    }

    private void resizeZone(PadTouchZone zone, float x, float y) {
        float width = getWidth(), height = getHeight(), heldX = snap.guideX, heldY = snap.guideY;
        if (width <= 0f || height <= 0f) return;
        float minW = PadTouchZone.MIN_SIZE * width, minH = PadTouchZone.MIN_SIZE * height;
        boolean right = (resizing & PadEditor.RIGHT_CORNER) != 0, bottom = (resizing & PadEditor.BOTTOM_CORNER) != 0;
        changeCustom();
        zone.pixelBounds(width, height, box);
        linesCustom("");
        snap.size(x, y, anchorX, anchorY, right, bottom, minW, minH);
        if (!movedX) snap.keepX(right ? box[0] + box[2] : box[0]);
        if (!movedY) snap.keepY(bottom ? box[1] + box[3] : box[1]);
        float left = right ? anchorX : snap.x, top = bottom ? anchorY : snap.y;
        float rw = Math.abs(snap.x - anchorX), rh = Math.abs(snap.y - anchorY);
        zone.setBounds(left / width, top / height, (left + rw) / width, (top + rh) / height);
        tick(heldX, heldY);
        editor.changed();
    }

    /**
     * Tells {@link #snap} the lines {@code selected} can share: every other control on the surface and its twin's
     * mirror. A twin the mirror lock carries moves with it, so it offers no line.
     */
    private void lines(PadLayout.Control selected) {
        float width = getWidth(), height = getHeight();
        snap.begin(width, height);
        PadLayout.Control carried = editor.carried(), twin = PadSnapGrid.twin(selected);
        for (PadLayout.Control control : PadLayout.Control.values()) {
            if (control == selected || control == carried || !editor.onSurface(control)) continue;
            draft.bounds(control, width, height, density, other);
            snap.neighbour(other[0], other[1], other[2], other[3]);
            if (control == twin) snap.twin(other[0], other[1], other[2], other[3]);
        }
    }

    /** One light tick as an axis takes hold of a line it did not hold a step ago. */
    private void tick(float heldX, float heldY) {
        boolean taken = (!Float.isNaN(snap.guideX) && snap.guideX != heldX)
                || (!Float.isNaN(snap.guideY) && snap.guideY != heldY);
        if (taken) Haptics.feedback(this, Haptics.Event.SNAP_GRID);
    }

    /** Moves the dragged control's centre to where {@link PadSnapGrid#move} lands ({@code x}, {@code y}). */
    private void drag(PadLayout.Control selected, float x, float y) {
        float width = getWidth(), height = getHeight(), heldX = snap.guideX, heldY = snap.guideY;
        change(selected);
        draft.bounds(selected, width, height, density, box);
        lines(selected);
        snap.move(x, y, box[2], box[3]);
        if (!movedX) snap.keepX(box[0] + box[2] / 2);
        if (!movedY) snap.keepY(box[1] + box[3] / 2);
        draft.moveTo(selected, snap.x, snap.y, width, height, density);
        editor.carryTwin(selected);
        tick(heldX, heldY);
        invalidate();
    }

    /**
     * Puts the dragged corner where {@link PadSnapGrid#size} lands ({@code x}, {@code y}) and sizes the picked
     * control's width and height between it and the opposite corner, which stays: never smaller than a full touch,
     * never past the surface.
     */
    private void resize(PadLayout.Control selected, float x, float y) {
        float width = getWidth(), height = getHeight(), heldX = snap.guideX, heldY = snap.guideY;
        float u = PadLayout.unit(width, height, density);
        float leastWide = PadLayout.width(selected, u, density, PadLayout.MIN_SCALE);
        float leastHigh = PadLayout.height(selected, u, density, PadLayout.MIN_SCALE);
        boolean right = (resizing & PadEditor.RIGHT_CORNER) != 0, bottom = (resizing & PadEditor.BOTTOM_CORNER) != 0;
        change(selected);
        draft.bounds(selected, width, height, density, box);
        lines(selected);
        snap.size(x, y, anchorX, anchorY, right, bottom, leastWide, leastHigh);
        if (!movedX) snap.keepX(right ? box[0] + box[2] : box[0]);
        if (!movedY) snap.keepY(bottom ? box[1] + box[3] : box[1]);
        float left = right ? anchorX : snap.x, top = bottom ? anchorY : snap.y;
        draft.setBounds(selected, left, top, Math.abs(snap.x - anchorX), Math.abs(snap.y - anchorY), width, height,
                density);
        editor.carryTwin(selected);
        tick(heldX, heldY);
        editor.changed();
    }

    private float distance(MotionEvent event) {
        return (float) Math.hypot(event.getX(0) - event.getX(1), event.getY(0) - event.getY(1));
    }
}
