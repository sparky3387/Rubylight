package com.limelight.preferences;

import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.LinearGradient;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.RectF;
import android.graphics.Shader;

/**
 * Shared studio-calibration palette and reusable drawing scratchpad for settings preview cards
 * (PreviewPacing, PreviewTone, PreviewScaling). One set per card, reused across frames.
 *
 * In High Contrast ({@link #linesOnly}), every stroke is drawn opaque with zero gradients or
 * translucent washes.
 */
final class PreviewInks {
    private final Paint fill = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint line = new Paint(Paint.ANTI_ALIAS_FLAG);
    final Paint shader = new Paint(Paint.ANTI_ALIAS_FLAG);
    /** Scratch paths and rects reused by picture drawers without per-frame allocation. */
    final Path path = new Path();
    final Path path2 = new Path();
    final RectF scratch = new RectF();
    final RectF scratch2 = new RectF();

    /** What the choice gives (Rubylight Ruby / HC accent). */
    int accent;
    /** The reference ink: screen bezel, refresh rail, true ramp. */
    int neutral;
    boolean linesOnly;
    boolean dayTheme;
    boolean chosen;
    /** Continuous motion phase in seconds (0 at rest or under Reduced Motion). */
    float phase;
    /** Normalized horizontal Before/After split position in [0.1, 0.9]. */
    float split = 0.48f;
    /** True while pointer/touch/focus is actively interacting with the preview. */
    boolean interactive;
    /** Pixels per dp of the card's own (interface-scaled) resources. */
    float dp = 1f;
    /** Below 1 on a row that is switched off. */
    float dim = 1f;

    // Cached studio viewport gradient so onDraw avoids recreating Shader objects every frame.
    private float cachedTop = Float.NaN, cachedBottom = Float.NaN;
    private boolean cachedDay;
    private LinearGradient stageBackdrop;

    PreviewInks() {
        fill.setStyle(Paint.Style.FILL);
        shader.setStyle(Paint.Style.FILL);
        line.setStyle(Paint.Style.STROKE);
        line.setStrokeCap(Paint.Cap.ROUND);
        line.setStrokeJoin(Paint.Join.ROUND);
    }

    int studioBg() {
        if (linesOnly) return Color.BLACK;
        return dayTheme ? 0xFF10141E : 0xFF07090F;
    }

    int studioBgTop() {
        if (linesOnly) return Color.BLACK;
        return dayTheme ? 0xFF192030 : 0xFF0F141F;
    }

    int stageInk() {
        return linesOnly ? neutral : 0xFFEBF0F8;
    }

    int stageMuted() {
        return linesOnly ? neutral : 0xFF8E9AB0;
    }

    int rubyBright() {
        return linesOnly ? accent : 0xFFFF567E;
    }

    int cyan() {
        return linesOnly ? neutral : 0xFF56CCF2;
    }

    int dawn() {
        return linesOnly ? neutral : 0xFFFCE2C4;
    }

    int peach() {
        return linesOnly ? accent : 0xFFF89876;
    }

    int rose() {
        return linesOnly ? accent : 0xFFD63A62;
    }

    int wine() {
        return linesOnly ? Color.BLACK : 0xFF381226;
    }

    Paint fill(int color, float alpha) {
        fill.setColor(faded(color, alpha * dim));
        return fill;
    }

    /** A line {@code width} dp wide; high contrast draws every line at full strength. */
    Paint line(int color, float alpha, float width) {
        line.setColor(faded(color, (linesOnly ? 1f : alpha) * dim));
        line.setStrokeWidth(width * dp);
        return line;
    }

    /** Draws the calibrated recessed studio viewport container inside {@code box}. */
    void drawStudioViewport(Canvas canvas, RectF box, float radiusDp) {
        float r = radiusDp * dp;
        if (linesOnly) {
            canvas.drawRoundRect(box, r, r, line(neutral, 1f, 1.2f));
            return;
        }
        if (stageBackdrop == null || cachedTop != box.top || cachedBottom != box.bottom || cachedDay != dayTheme) {
            cachedTop = box.top;
            cachedBottom = box.bottom;
            cachedDay = dayTheme;
            stageBackdrop = new LinearGradient(0f, box.top, 0f, box.bottom,
                    studioBgTop(), studioBg(), Shader.TileMode.CLAMP);
        }
        shader.setShader(stageBackdrop);
        shader.setAlpha(Math.round(255f * dim));
        canvas.drawRoundRect(box, r, r, shader);
        shader.setShader(null);
        // Subtle specular top catchlight rim
        canvas.drawLine(box.left + r, box.top + 0.75f * dp, box.right - r, box.top + 0.75f * dp,
                line(0xFFFFFFFF, 0.14f, 0.9f));
        int rimCol = interactive ? rubyBright() : (dayTheme ? 0xFFA4AEBE : 0xFFFFFFFF);
        float rimAlpha = interactive ? 0.55f : (dayTheme ? 0.45f : 0.12f);
        canvas.drawRoundRect(box, r, r, line(rimCol, rimAlpha, 1f));
    }

    /** Draws an interactive vertical Before/After split divider with a tactile circular loupe knob. */
    void drawSplitHandle(Canvas canvas, float x, RectF area) {
        float cx = Math.max(area.left + 8f * dp, Math.min(area.right - 8f * dp, x));
        float cy = area.centerY();
        float r = (interactive ? 7.2f : 6.2f) * dp;
        if (linesOnly) {
            canvas.drawLine(cx, area.top + dp, cx, cy - r - dp, line(neutral, 1f, 1.6f));
            canvas.drawLine(cx, cy + r + dp, cx, area.bottom - dp, line(neutral, 1f, 1.6f));
            canvas.drawCircle(cx, cy, r, fill(Color.BLACK, 1f));
            canvas.drawCircle(cx, cy, r, line(accent, 1f, 1.5f));
            drawSplitChevrons(canvas, cx, cy, neutral);
            return;
        }
        canvas.drawLine(cx, area.top + dp, cx, area.bottom - dp, line(0xFF05070C, 0.72f, 2.8f));
        canvas.drawLine(cx, area.top + dp, cx, area.bottom - dp, line(0xFFF5F7FA, interactive ? 0.98f : 0.82f, 1.15f));
        canvas.drawCircle(cx, cy, r + 2.2f * dp, fill(rubyBright(), interactive ? 0.34f : 0.14f));
        canvas.drawCircle(cx, cy, r, fill(0xFF121620, 0.96f));
        canvas.drawCircle(cx, cy, r, line(interactive ? rubyBright() : 0xFFE8ECF5, interactive ? 1f : 0.85f, 1.3f));
        drawSplitChevrons(canvas, cx, cy, 0xFFF5F7FA);
    }

    private void drawSplitChevrons(Canvas canvas, float cx, float cy, int color) {
        float b = 1.6f * dp, tip = 3.5f * dp, h = 2.0f * dp;
        Paint p = line(color, 1f, 1.2f);
        canvas.drawLine(cx - b, cy - h, cx - tip, cy, p);
        canvas.drawLine(cx - tip, cy, cx - b, cy + h, p);
        canvas.drawLine(cx + b, cy - h, cx + tip, cy, p);
        canvas.drawLine(cx + tip, cy, cx + b, cy + h, p);
    }

    /** A dashed horizontal line, drawn as its dashes: a path effect is not honoured for lines on every device. */
    void dashes(Canvas canvas, float left, float y, float right, Paint paint) {
        float dash = 4f * dp, gap = 3f * dp;
        for (float x = left; x < right; x += dash + gap) canvas.drawLine(x, y, Math.min(right, x + dash), y, paint);
    }

    /** A dashed segment between any two points. */
    void dashSegment(Canvas canvas, float x0, float y0, float x1, float y1, Paint paint) {
        float dx = x1 - x0, dy = y1 - y0;
        float len = (float) Math.hypot(dx, dy);
        if (len < 0.5f) return;
        float dash = 3.5f * dp, gap = 2.5f * dp;
        float step = dash + gap;
        for (float d = 0f; d < len; d += step) {
            float end = Math.min(len, d + dash);
            float t0 = d / len, t1 = end / len;
            canvas.drawLine(x0 + dx * t0, y0 + dy * t0, x0 + dx * t1, y0 + dy * t1, paint);
        }
    }

    static int faded(int color, float alpha) {
        int value = Math.round((color >>> 24) * Math.max(0f, Math.min(1f, alpha)));
        return (value << 24) | (color & 0x00FFFFFF);
    }

    static int mixColor(int a, int b, float t) {
        float clamped = Math.max(0f, Math.min(1f, t));
        float inv = 1f - clamped;
        int aa = Math.round(((a >>> 24) & 0xFF) * inv + ((b >>> 24) & 0xFF) * clamped);
        int rr = Math.round(((a >>> 16) & 0xFF) * inv + ((b >>> 16) & 0xFF) * clamped);
        int gg = Math.round(((a >>> 8) & 0xFF) * inv + ((b >>> 8) & 0xFF) * clamped);
        int bb = Math.round((a & 0xFF) * inv + (b & 0xFF) * clamped);
        return (aa << 24) | (rr << 16) | (gg << 8) | bb;
    }

    static float lerp(float from, float to, float t) {
        return from + (to - from) * t;
    }
}
