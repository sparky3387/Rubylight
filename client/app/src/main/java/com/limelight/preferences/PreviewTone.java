package com.limelight.preferences;

import android.graphics.Canvas;
import android.graphics.LinearGradient;
import android.graphics.Path;
import android.graphics.RadialGradient;
import android.graphics.RectF;
import android.graphics.Shader;

/**
 * HDR's studio reference visualizer:
 * - Layered alpine sunset & reflective lake calibration plate split by an interactive Before/After
 *   loupe: standard SDR highlight clipping & subtle sky banding (left) vs active output headroom
 *   (right — clipped in SDR, smooth shoulder in Tone Mapped, full radiant bloom in HDR).
 * - Embedded studio luminance tone-curve scope showing the exact {@link #level(int, float)} curve
 *   over the dashed SDR white ceiling, plus a bottom luminance & chroma fidelity strip.
 *
 * Illustrative only.
 */
final class PreviewTone {
    static final int SDR = 0, TONE_MAPPED = 1, HDR = 2;
    /** Where a standard screen's white sits in the picture's range. */
    static final float SDR_WHITE = 0.56f;
    /** Where a tone-mapped picture leaves the straight line for its shoulder. */
    static final float KNEE = 0.34f;
    private static final int STEPS = 28;

    private static final float[] FAR_U = {0f, 0.15f, 0.30f, 0.45f, 0.58f, 0.72f, 0.85f, 1f};
    private static final float[] FAR_V = {0.58f, 0.45f, 0.53f, 0.38f, 0.50f, 0.41f, 0.33f, 0.41f};
    private static final float[] NEAR_U = {0f, 0.14f, 0.27f, 0.41f, 0.55f, 0.70f, 0.83f, 1f};
    private static final float[] NEAR_V = {0.70f, 0.56f, 0.48f, 0.62f, 0.68f, 0.64f, 0.49f, 0.54f};

    private PreviewTone() { }

    /** How bright the screen shows a scene brightness, both 0 to 1 of the HDR range. */
    static float level(int mode, float scene) {
        switch (mode) {
            case HDR:
                return scene;
            case TONE_MAPPED:
                if (scene <= KNEE) return scene;
                float room = SDR_WHITE - KNEE;
                return KNEE + room * (1f - (float) Math.exp(-(scene - KNEE) / room));
            default:
                return Math.min(scene, SDR_WHITE);
        }
    }

    private static float headroom(int mode) {
        if (mode == HDR) return 1f;
        if (mode == TONE_MAPPED) return 0.42f;
        return 0f;
    }

    static void draw(Canvas canvas, RectF box, int from, int to, float t, PreviewInks inks) {
        RectF stage = inks.scratch;
        stage.set(box);
        inks.drawStudioViewport(canvas, stage, 8f);

        float inset = 1.5f * inks.dp;
        float stripH = Math.max(3.5f * inks.dp, stage.height() * 0.08f);
        RectF scene = inks.scratch2;
        scene.set(stage.left + inset, stage.top + inset, stage.right - inset,
                Math.max(stage.top + 16f * inks.dp, stage.bottom - stripH - 3f * inks.dp));
        float splitX = scene.left + Math.max(0.14f, Math.min(0.86f, inks.split)) * scene.width();
        float sunX = scene.left + scene.width() * 0.66f;
        float sunY = scene.top + scene.height() * 0.30f;

        if (inks.linesOnly) {
            drawHighContrast(canvas, scene, splitX, sunX, sunY, from, to, t, inks);
            return;
        }

        float hdrT = PreviewInks.lerp(headroom(from), headroom(to), t);
        float clipR = 6.5f * inks.dp;
        Path clip = inks.path2;
        clip.rewind();
        clip.addRoundRect(scene, clipR, clipR, Path.Direction.CW);

        // Left half: Standard SDR baseline
        canvas.save();
        canvas.clipPath(clip);
        canvas.clipRect(scene.left, scene.top, splitX, scene.bottom);
        drawScene(canvas, scene, sunX, sunY, 0f, inks);
        canvas.restore();

        // Right half: Active dynamic range (SDR / Tone Mapped / HDR)
        canvas.save();
        canvas.clipPath(clip);
        canvas.clipRect(splitX, scene.top, scene.right, scene.bottom);
        drawScene(canvas, scene, sunX, sunY, hdrT, inks);
        canvas.restore();

        // Compact bottom-left precision tone-curve PiP scope so the upper-left SDR sky stays wide open
        float scopeW = Math.max(40f * inks.dp, Math.min(scene.width() * 0.30f, 92f * inks.dp));
        float scopeH = Math.max(22f * inks.dp, scene.height() * 0.56f);
        float sl = scene.left + 6f * inks.dp;
        float st = scene.bottom - scopeH - 3.5f * inks.dp;
        float sr = sl + scopeW;
        float sb = scene.bottom - 3.5f * inks.dp;
        float pad = 3.5f * inks.dp;
        canvas.drawRoundRect(sl, st, sr, sb, 4f * inks.dp, 4f * inks.dp, inks.fill(0xFF07090F, 0.78f));
        canvas.drawRoundRect(sl, st, sr, sb, 4f * inks.dp, 4f * inks.dp, inks.line(0xFFFFFFFF, 0.16f, 0.8f));

        float pl = sl + pad, pr = sr - pad, pt = st + pad, pb = sb - pad;
        float pw = Math.max(8f, pr - pl), ph = Math.max(8f, pb - pt);
        inks.dashes(canvas, pl, pb - SDR_WHITE * ph, pr, inks.line(0xFFEBF0F8, 0.34f, 0.8f));
        inks.dashSegment(canvas, pl, pb, pr, pt, inks.line(0xFFEBF0F8, 0.56f, 1.0f));
        Path curve = inks.path;
        trace(curve, pl, pb, pw, ph, from, to, t);
        curve.lineTo(pr, pb);
        curve.lineTo(pl, pb);
        curve.close();
        canvas.drawPath(curve, inks.fill(inks.accent, 0.24f));
        trace(curve, pl, pb, pw, ph, from, to, t);
        canvas.drawPath(curve, inks.line(inks.accent, 1f, 1.9f));
        float endY = pb - PreviewInks.lerp(level(from, 1f), level(to, 1f), t) * ph;
        canvas.drawCircle(pr, endY, 3.2f * inks.dp, inks.fill(inks.rubyBright(), 0.45f));
        canvas.drawCircle(pr, endY, 1.8f * inks.dp, inks.fill(0xFFFFF8FA, 1f));

        // Bottom luminance & chroma micro-calibration strip
        float stripTop = scene.bottom + 2f * inks.dp;
        float stripBot = stage.bottom - inset - 0.5f * inks.dp;
        float stripL = stage.left + 6f * inks.dp;
        float stripR = stage.right - 6f * inks.dp;
        float chromaW = Math.min(44f * inks.dp, (stripR - stripL) * 0.28f);
        float lumaR = stripR - chromaW - 4f * inks.dp;
        if (lumaR > stripL + 8f * inks.dp) {
            int peak = PreviewInks.mixColor(0xFFB0B2BC, 0xFFFFF4E0, hdrT);
            inks.shader.setShader(new LinearGradient(stripL, stripTop, lumaR, stripTop,
                    0xFF0E1018, peak, Shader.TileMode.CLAMP));
            inks.shader.setAlpha(Math.round(255f * inks.dim));
            canvas.drawRoundRect(stripL, stripTop, lumaR, stripBot, inks.dp, inks.dp, inks.shader);
            inks.shader.setShader(null);
        }
        int[] swatches = {
                PreviewInks.mixColor(0xFF9C4C56, 0xFFEC365C, hdrT),
                PreviewInks.mixColor(0xFFA88056, 0xFFF8A848, hdrT),
                PreviewInks.mixColor(0xFF548E72, 0xFF38D694, hdrT),
                PreviewInks.mixColor(0xFF54809C, 0xFF40C4F8, hdrT),
                PreviewInks.mixColor(0xFF705C94, 0xFFAC6CFA, hdrT),
        };
        float swStep = chromaW / swatches.length;
        float swStart = stripR - chromaW;
        for (int i = 0; i < swatches.length; i++) {
            canvas.drawRoundRect(swStart + i * swStep + 0.5f * inks.dp, stripTop,
                    swStart + (i + 1) * swStep - 0.5f * inks.dp, stripBot,
                    inks.dp, inks.dp, inks.fill(swatches[i], 1f));
        }

        // Interactive Before/After split comparator
        inks.drawSplitHandle(canvas, splitX, scene);
    }

    private static void drawScene(Canvas canvas, RectF scene, float sunX, float sunY, float hdrT, PreviewInks inks) {
        float lakeY = scene.top + scene.height() * 0.72f;
        // Sky gradient (stepped muted bands in SDR, silky deep dynamic range in HDR)
        int c0 = PreviewInks.mixColor(0xFF262234, 0xFF090B18, hdrT);
        int c1 = PreviewInks.mixColor(0xFF5E3C4C, 0xFF7E1B42, hdrT);
        int c2 = PreviewInks.mixColor(0xFFA86F74, 0xFFEC5C66, hdrT);
        int c3 = PreviewInks.mixColor(0xFFCEB2A8, 0xFFFFD6A2, hdrT);
        if (hdrT < 0.2f) {
            int bands = 5;
            float bh = (lakeY - scene.top) / bands;
            int[] sdrBands = {0xFF282336, 0xFF4F3446, 0xFF8A5662, 0xFFBA8884, 0xFFCEB2A8};
            for (int b = 0; b < bands; b++) {
                canvas.drawRect(scene.left, scene.top + b * bh, scene.right, scene.top + (b + 1) * bh + 1f,
                        inks.fill(sdrBands[b], 1f));
            }
        } else {
            inks.shader.setShader(new LinearGradient(0f, scene.top, 0f, lakeY,
                    new int[] {c0, c1, c2, c3}, new float[] {0f, 0.36f, 0.72f, 1f}, Shader.TileMode.CLAMP));
            inks.shader.setAlpha(Math.round(255f * inks.dim));
            canvas.drawRect(scene.left, scene.top, scene.right, lakeY + 1f, inks.shader);
            inks.shader.setShader(null);
        }

        // Specular sun orb: clipped matte disc in SDR vs multi-ring radiant bloom in HDR
        float r = Math.max(5.5f * inks.dp, Math.min(13f * inks.dp, scene.height() * 0.16f));
        if (hdrT > 0.08f) {
            inks.shader.setShader(new RadialGradient(sunX, sunY, r * (2.6f + 1.8f * hdrT),
                    new int[] {
                            PreviewInks.faded(0xFFFFE0B0, 0.88f * hdrT),
                            PreviewInks.faded(0xFFFF6E80, 0.42f * hdrT),
                            0x00FF6E80
                    },
                    new float[] {0f, 0.45f, 1f}, Shader.TileMode.CLAMP));
            inks.shader.setAlpha(Math.round(255f * inks.dim));
            canvas.drawCircle(sunX, sunY, r * (2.6f + 1.8f * hdrT), inks.shader);
            inks.shader.setShader(null);
        }
        int sunFill = PreviewInks.mixColor(0xFFD6C2BC, 0xFFFFFDF6, hdrT);
        canvas.drawCircle(sunX, sunY, r * (1.08f - 0.06f * hdrT), inks.fill(sunFill, 1f));
        if (hdrT > 0.25f) {
            float flW = r * 3.2f * hdrT;
            canvas.drawLine(sunX - flW, sunY, sunX + flW, sunY, inks.line(0xFFFFF0DC, 0.48f * hdrT, 1.3f));
        }

        // Distant & near layered alpine mountain ridges
        fillRidge(canvas, scene, FAR_U, FAR_V, lakeY,
                PreviewInks.mixColor(0xFF5C3E52, inks.rose(), hdrT * 0.65f),
                PreviewInks.mixColor(0xFF38283A, inks.wine(), hdrT), inks);
        fillRidge(canvas, scene, NEAR_U, NEAR_V, lakeY,
                PreviewInks.mixColor(0xFF362A3A, 0xFF2C1024, hdrT),
                PreviewInks.mixColor(0xFF24202C, 0xFF0A0910, hdrT), inks);

        // Reflective lake below ridge
        int lakeTop = PreviewInks.mixColor(0xFF423442, 0xFF3A162C, hdrT);
        int lakeBot = PreviewInks.mixColor(0xFF1C1A24, 0xFF080A11, hdrT);
        inks.shader.setShader(new LinearGradient(0f, lakeY, 0f, scene.bottom, lakeTop, lakeBot, Shader.TileMode.CLAMP));
        inks.shader.setAlpha(Math.round(255f * inks.dim));
        canvas.drawRect(scene.left, lakeY, scene.right, scene.bottom, inks.shader);
        inks.shader.setShader(null);

        // Specular water shimmer streaks beneath the sun
        int shimmer = PreviewInks.mixColor(0xFFC0A8A6, inks.dawn(), hdrT);
        for (int row = 0; row < 4; row++) {
            float ry = lakeY + (row + 0.7f) * ((scene.bottom - lakeY) / 4.5f);
            float hw = r * (1.5f - row * 0.24f);
            float alpha = (1f - row * 0.18f) * (0.28f + 0.62f * hdrT);
            canvas.drawLine(sunX - hw, ry, sunX + hw, ry, inks.line(shimmer, alpha, row == 0 ? 1.4f : 1.0f));
        }
    }

    private static void fillRidge(Canvas canvas, RectF scene, float[] us, float[] vs, float base,
            int topCol, int botCol, PreviewInks inks) {
        Path p = inks.path;
        p.rewind();
        p.moveTo(scene.left, base + 1f);
        for (int i = 0; i < us.length; i++) {
            p.lineTo(scene.left + us[i] * scene.width(), scene.top + vs[i] * scene.height());
        }
        p.lineTo(scene.right, base + 1f);
        p.close();
        inks.shader.setShader(new LinearGradient(0f, scene.top + scene.height() * 0.35f, 0f, base,
                topCol, botCol, Shader.TileMode.CLAMP));
        inks.shader.setAlpha(Math.round(255f * inks.dim));
        canvas.drawPath(p, inks.shader);
        inks.shader.setShader(null);
    }

    private static void drawHighContrast(Canvas canvas, RectF scene, float splitX, float sunX, float sunY,
            int from, int to, float t, PreviewInks inks) {
        Path ridge = inks.path;
        ridge.rewind();
        for (int i = 0; i < NEAR_U.length; i++) {
            float x = scene.left + NEAR_U[i] * scene.width();
            float y = scene.top + NEAR_V[i] * scene.height();
            if (i == 0) ridge.moveTo(x, y); else ridge.lineTo(x, y);
        }
        canvas.drawPath(ridge, inks.line(inks.neutral, 1f, 1f));
        float r = Math.max(4f * inks.dp, scene.height() * 0.12f);
        canvas.drawCircle(sunX, sunY, r, inks.line(inks.neutral, 1f, 1.3f));

        float pad = 6f * inks.dp;
        float pl = scene.left + pad, pr = scene.right - pad, pt = scene.top + pad, pb = scene.bottom - pad;
        float pw = Math.max(8f, pr - pl), ph = Math.max(8f, pb - pt);
        inks.dashes(canvas, pl, pb - SDR_WHITE * ph, pr, inks.line(inks.neutral, 1f, 1f));
        inks.dashSegment(canvas, pl, pb, pr, pt, inks.line(inks.neutral, 1f, 1f));
        trace(inks.path, pl, pb, pw, ph, from, to, t);
        canvas.drawPath(inks.path, inks.line(inks.accent, 1f, 2f));
        inks.drawSplitHandle(canvas, splitX, scene);
    }

    private static void trace(Path path, float left, float bottom, float width, float height, int from, int to, float t) {
        path.rewind();
        path.moveTo(left, bottom);
        for (int step = 1; step <= STEPS; step++) {
            float scene = step / (float) STEPS;
            float level = PreviewInks.lerp(level(from, scene), level(to, scene), t);
            path.lineTo(left + scene * width, bottom - level * height);
        }
    }
}
