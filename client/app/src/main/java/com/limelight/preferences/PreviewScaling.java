package com.limelight.preferences;

import android.graphics.Canvas;
import android.graphics.LinearGradient;
import android.graphics.Path;
import android.graphics.RadialGradient;
import android.graphics.RectF;
import android.graphics.Shader;

import com.limelight.ui.VideoScaling;

/**
 * Video size's studio visualizer:
 * - Anodized display hardware bezel with recessed OLED cavity (and subtle cutout pill indicator
 *   when demonstrating Safe fit).
 * - Inside the video frame: widescreen 21:9 twilight horizon landscape, 4 miniature corner game-HUD
 *   brackets, and a precision aspect-ratio targeting reticle (circular in Fit/Fill/1:1/Safe fit,
 *   visibly squashed into an oval in Stretch).
 * - Outside the display bezel in Fill mode: dimmed hatched crop overflow wings showing the cropped
 *   HUD edges.
 *
 * Illustrative only.
 */
final class PreviewScaling {
    static final float SCREEN = 16f / 9f, PICTURE = 21f / 9f;
    /** A stream smaller than the screen, one stream pixel per screen pixel. */
    static final float NATIVE_WIDTH = 0.62f;
    private static final float CIRCLE = 0.3f;
    private static final float[] RIDGE_U = {0f, 0.14f, 0.28f, 0.40f, 0.52f, 0.66f, 0.80f, 0.90f, 1f};
    private static final float[] RIDGE_V = {0.74f, 0.56f, 0.65f, 0.45f, 0.60f, 0.48f, 0.63f, 0.52f, 0.70f};

    private PreviewScaling() { }

    /** The picture's width as a share of the screen's, for a VideoScaling mode. */
    static float width(int mode) {
        switch (mode) {
            case VideoScaling.FILL:
                return PICTURE / SCREEN;
            case VideoScaling.NATIVE:
                return NATIVE_WIDTH;
            case VideoScaling.SAFE_FIT:
                return 0.84f;
            default:
                return 1f;
        }
    }

    /** The picture's height as a share of the screen's. */
    static float height(int mode) {
        switch (mode) {
            case VideoScaling.FILL:
            case VideoScaling.STRETCH:
                return 1f;
            case VideoScaling.NATIVE:
                return NATIVE_WIDTH * SCREEN / PICTURE;
            case VideoScaling.SAFE_FIT:
                return 0.84f * SCREEN / PICTURE;
            default:
                return SCREEN / PICTURE;
        }
    }

    /** How much wider than tall a circle in the picture is drawn: 1 while the picture keeps its shape. */
    static float roundness(int mode) {
        return width(mode) * SCREEN / (height(mode) * PICTURE);
    }

    static void draw(Canvas canvas, RectF box, int from, int to, float t, PreviewInks inks) {
        RectF stage = inks.scratch;
        stage.set(box);
        inks.drawStudioViewport(canvas, stage, 8f);

        float padX = 7f * inks.dp;
        float padY = 6f * inks.dp;
        float availW = Math.max(24f * inks.dp, stage.width() - 2f * padX);
        float availH = Math.max(18f * inks.dp, stage.height() - 2f * padY);
        // Room at the sides for what Fill cuts off.
        float screenH = Math.min(availH * 0.86f, availW / (PICTURE + 0.08f));
        float screenW = screenH * SCREEN;
        float cx = stage.centerX(), cy = stage.centerY();
        float sl = cx - screenW * 0.5f, st = cy - screenH * 0.5f, sr = sl + screenW, sb = st + screenH;
        float vidW = PreviewInks.lerp(width(from), width(to), t) * screenW;
        float vidH = PreviewInks.lerp(height(from), height(to), t) * screenH;
        float vl = cx - vidW * 0.5f, vt = cy - vidH * 0.5f, vr = vl + vidW, vb = vt + vidH;

        float bezelPad = 2.6f * inks.dp;
        float bezelR = 5f * inks.dp;
        float screenR = 2.5f * inks.dp;

        // 1. Hardware bezel shell + recessed OLED display cavity
        if (!inks.linesOnly) {
            canvas.drawRoundRect(sl - bezelPad, st - bezelPad, sr + bezelPad, sb + bezelPad,
                    bezelR, bezelR, inks.fill(0xFF1A202E, 1f));
            canvas.drawRoundRect(sl - bezelPad, st - bezelPad, sr + bezelPad, sb + bezelPad,
                    bezelR, bezelR, inks.line(0xFFD2DCEE, 0.22f, 0.9f));
            canvas.drawRoundRect(sl, st, sr, sb, screenR, screenR, inks.fill(0xFF04060A, 1f));
        }

        // 2. Cropped overflow wings outside the bezel (Fill mode)
        if (vidW > screenW + inks.dp || vidH > screenH + inks.dp) {
            drawCropWing(canvas, vl, vt, sl, vb, true, inks);
            drawCropWing(canvas, sr, vt, vr, vb, false, inks);
        }

        // 3. Atmospheric game viewport clipped cleanly inside the screen aperture
        canvas.save();
        canvas.clipRect(sl, st, sr, sb);
        if (!inks.linesOnly) {
            float horizonY = vt + vidH * 0.64f;
            inks.shader.setShader(new LinearGradient(0f, vt, 0f, Math.max(vt + 1f, horizonY),
                    0xFF0D1224, 0xFF6C1C3E, Shader.TileMode.CLAMP));
            inks.shader.setAlpha(Math.round(255f * inks.dim));
            canvas.drawRect(vl, vt, vr, Math.min(vb, horizonY), inks.shader);
            inks.shader.setShader(null);

            float drift = inks.phase > 0f ? (float) Math.sin(inks.phase * 1.4f) * 2.0f * inks.dp : 0f;
            float orbR = Math.max(4f * inks.dp, vidH * 0.25f);
            inks.shader.setShader(new RadialGradient(cx + drift, horizonY - vidH * 0.14f, orbR * 2f,
                    new int[] {0xD8FFE4C6, 0x80F87C78, 0x00F87C78},
                    new float[] {0f, 0.45f, 1f}, Shader.TileMode.CLAMP));
            inks.shader.setAlpha(Math.round(255f * inks.dim));
            canvas.drawCircle(cx + drift, horizonY - vidH * 0.14f, orbR * 2f, inks.shader);
            inks.shader.setShader(null);

            // Layered mountain silhouette inside the video frame
            Path ridge = inks.path;
            ridge.rewind();
            ridge.moveTo(vl, vb);
            for (int i = 0; i < RIDGE_U.length; i++) {
                ridge.lineTo(vl + RIDGE_U[i] * vidW, vt + RIDGE_V[i] * vidH);
            }
            ridge.lineTo(vr, vb);
            ridge.close();
            inks.shader.setShader(new LinearGradient(0f, vt + vidH * 0.42f, 0f, vb,
                    0xFF32132A, 0xFF0A0C16, Shader.TileMode.CLAMP));
            inks.shader.setAlpha(Math.round(255f * inks.dim));
            canvas.drawPath(ridge, inks.shader);
            inks.shader.setShader(null);

            // Miniature corner game-HUD bars anchored to the video corners
            float hp = 3.2f * inks.dp;
            float bw = Math.max(5f * inks.dp, Math.min(12f * inks.dp, vidW * 0.13f));
            canvas.drawRoundRect(vl + hp, vt + hp, vl + hp + bw, vt + hp + 1.8f * inks.dp,
                    inks.dp, inks.dp, inks.fill(inks.rubyBright(), 0.85f));
            canvas.drawRoundRect(vl + hp, vt + hp + 2.8f * inks.dp, vl + hp + bw * 0.65f, vt + hp + 4.2f * inks.dp,
                    inks.dp, inks.dp, inks.fill(0xFFEBF0F8, 0.68f));
            float radarR = 2.6f * inks.dp;
            canvas.drawCircle(vr - hp - radarR, vt + hp + radarR, radarR, inks.line(0xFFEBF0F8, 0.65f, 0.8f));
            canvas.drawCircle(vr - hp - radarR + 0.6f * inks.dp, vt + hp + radarR - 0.6f * inks.dp,
                    0.9f * inks.dp, inks.fill(inks.cyan(), 0.95f));
        }

        // Precision aspect-ratio targeting reticle (true circle unless Stretch squeezes it!)
        float rx = CIRCLE * vidW / PICTURE;
        float ry = CIRCLE * vidH;
        boolean stretched = Math.abs(rx - ry) > 1.2f * inks.dp;
        int reticleCol = inks.linesOnly ? inks.accent : (stretched ? 0xFFFFC670 : 0xFFF8FAFF);
        if (!inks.linesOnly) {
            canvas.drawOval(cx - rx, cy - ry, cx + rx, cy + ry, inks.fill(inks.accent, 0.14f));
        }
        canvas.drawOval(cx - rx, cy - ry, cx + rx, cy + ry, inks.line(reticleCol, 0.95f, 1.3f));
        canvas.drawOval(cx - rx * 0.45f, cy - ry * 0.45f, cx + rx * 0.45f, cy + ry * 0.45f,
                inks.line(inks.stageInk(), 0.48f, 0.8f));
        float tk = 2.4f * inks.dp;
        canvas.drawLine(cx - rx - tk, cy, cx - rx + inks.dp, cy, inks.line(reticleCol, 0.9f, 1f));
        canvas.drawLine(cx + rx - inks.dp, cy, cx + rx + tk, cy, inks.line(reticleCol, 0.9f, 1f));
        canvas.drawLine(cx, cy - ry - tk, cx, cy - ry + inks.dp, inks.line(reticleCol, 0.9f, 1f));
        canvas.drawLine(cx, cy + ry - inks.dp, cx, cy + ry + tk, inks.line(reticleCol, 0.9f, 1f));
        canvas.drawCircle(cx, cy, 1.3f * inks.dp, inks.fill(inks.rubyBright(), 1f));

        // Visible video frame border
        canvas.drawRect(vl, vt, vr, vb, inks.line(inks.accent, 1f, 1.5f));
        canvas.restore();

        // Safe-fit camera cutout pill & safe-area margin guide on the left bezel edge
        if (to == VideoScaling.SAFE_FIT || from == VideoScaling.SAFE_FIT) {
            float safeAlpha = to == VideoScaling.SAFE_FIT ? t : (1f - t);
            if (safeAlpha > 0.05f) {
                float pillH = screenH * 0.34f;
                float pillW = 2.6f * inks.dp;
                float px = sl + 2.2f * inks.dp;
                canvas.drawRoundRect(px, cy - pillH * 0.5f, px + pillW, cy + pillH * 0.5f,
                        pillW * 0.5f, pillW * 0.5f,
                        inks.linesOnly ? inks.line(inks.neutral, 1f, 1.1f) : inks.fill(inks.cyan(), 0.72f * safeAlpha));
            }
        }

        // Crisp outer display aperture bezel outline
        canvas.drawRoundRect(sl, st, sr, sb, screenR, screenR,
                inks.line(inks.linesOnly ? inks.neutral : 0xFFB0BACD, 0.92f, 1.4f));
    }

    private static void drawCropWing(Canvas canvas, float l, float t, float r, float b, boolean leftSide, PreviewInks inks) {
        if (r <= l + 0.5f) return;
        if (!inks.linesOnly) {
            canvas.drawRect(l, t, r, b, inks.fill(inks.accent, 0.18f));
            // Subtle ghosted cropped mini-HUD pip so players immediately see what gets cut off
            float hw = Math.min(r - l - 2f * inks.dp, 6f * inks.dp);
            if (hw > 2f * inks.dp) {
                float hx = leftSide ? l + 1.5f * inks.dp : r - 1.5f * inks.dp - hw;
                canvas.drawRect(hx, t + 3f * inks.dp, hx + hw, t + 4.8f * inks.dp, inks.fill(0xFFEBF0F8, 0.42f));
            }
        }
        int col = inks.linesOnly ? inks.accent : inks.rubyBright();
        float alpha = inks.linesOnly ? 1f : 0.72f;
        inks.dashSegment(canvas, leftSide ? r : l, t, leftSide ? l : r, t, inks.line(col, alpha, 1.1f));
        inks.dashSegment(canvas, leftSide ? l : r, t, leftSide ? l : r, b, inks.line(col, alpha, 1.1f));
        inks.dashSegment(canvas, leftSide ? l : r, b, leftSide ? r : l, b, inks.line(col, alpha, 1.1f));
    }
}
