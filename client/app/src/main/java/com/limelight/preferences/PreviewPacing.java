package com.limelight.preferences;

import android.graphics.Canvas;
import android.graphics.Path;
import android.graphics.RectF;

/**
 * Frame pacing's studio visualizer:
 * - Upper band: live gliding motion-target runway whose puck and trailing ghosts follow the
 *   choice's frame schedule, contrasting Lowest latency's uneven micro-jitter against Balanced's
 *   refresh lock and Smoothest's even cadence.
 * - Lower band: dark calibrated frame-time oscilloscope showing incoming frames (pearl nodes),
 *   curved latency connectors, display refresh rails, and bevelled ruby cadence pills.
 *
 * Illustrative only: the positions are drawn, never measured.
 */
final class PreviewPacing {
    static final int LATENCY = 0, BALANCED = 1, CAP_FPS = 2, SMOOTHNESS = 3;
    /** The frame_pacing values, in the order of the constants above. */
    static final String[] VALUES = {"latency", "balanced", "cap-fps", "smoothness"};
    static final int FRAMES = 6;
    /** The refresh ticks drawn: enough for the last frame of the choice that waits longest. */
    static final int TICKS = 8;
    /** A capped stream's frame interval, in refreshes: a little under the screen's rate, so no frame ever queues. */
    static final float CAP_INTERVAL = 1.2f;
    private static final float[] JITTER = {0f, 0.28f, -0.14f, 0.3f, 0.02f, 0.22f};
    private static final float EDGE = 0.5f;

    private PreviewPacing() { }

    /** The picture's choice for a stored value; an unknown one draws as Lowest latency, the default. */
    static int choice(String value) {
        for (int i = 0; i < VALUES.length; i++) if (VALUES[i].equals(value)) return i;
        return LATENCY;
    }

    /** When frame {@code index} reaches the device, in refresh intervals. */
    static float arrival(int index) {
        return index + JITTER[index];
    }

    /** When {@code choice} shows frame {@code index}, in refresh intervals; never before it arrived. */
    static float shown(int choice, int index) {
        switch (choice) {
            case BALANCED:
                return index + 1f;
            case CAP_FPS:
                return 1f + index * CAP_INTERVAL;
            case SMOOTHNESS:
                return index + 3f;
            default:
                return arrival(index);
        }
    }

    /** Normalized puck position along the runway at timeline instant {@code time}. */
    private static float sampleMotion(int from, int to, float lerpT, float time) {
        int active = -1;
        float activeStart = 0f;
        float nextStart = TICKS;
        for (int f = 0; f < FRAMES; f++) {
            float s = PreviewInks.lerp(shown(from, f), shown(to, f), lerpT);
            if (s <= time) {
                active = f;
                activeStart = s;
            } else if (active >= 0) {
                nextStart = s;
                break;
            }
        }
        if (active < 0) return 0.06f;
        if (active == FRAMES - 1) nextStart = activeStart + 1.0f;
        float hold = Math.max(0.25f, nextStart - activeStart);
        float local = Math.max(0f, Math.min(1f, (time - activeStart) / hold));
        float u = (active + local * 0.22f) / FRAMES;
        return Math.max(0.06f, Math.min(0.94f, 0.08f + u * 0.84f));
    }

    static void draw(Canvas canvas, RectF box, int from, int to, float t, PreviewInks inks) {
        RectF stage = inks.scratch;
        stage.set(box);
        inks.drawStudioViewport(canvas, stage, 8f);

        float padX = Math.max(6f * inks.dp, Math.min(10f * inks.dp, stage.width() * 0.06f));
        float padY = Math.max(4f * inks.dp, stage.height() * 0.08f);
        float innerL = stage.left + padX;
        float innerR = stage.right - padX;
        float innerW = Math.max(12f, innerR - innerL);
        float splitY = stage.top + stage.height() * 0.37f;

        // Subtle divider between top motion runway and bottom oscilloscope
        canvas.drawLine(stage.left + 5f * inks.dp, splitY, stage.right - 5f * inks.dp, splitY,
                inks.line(inks.stageMuted(), inks.linesOnly ? 1f : 0.24f, 0.8f));

        // Timeline playhead: smoothly glides while hovered/focused, rests at an iconic showcase moment.
        float playT = inks.phase > 0f ? (0.4f + (inks.phase * 2.1f) % (TICKS - 0.6f)) : 5.45f;

        // 1. Top Band: Live Gliding Motion-Target Runway
        float trackH = Math.max(7f * inks.dp, (splitY - stage.top - padY * 1.4f) * 0.68f);
        float trackCy = stage.top + (splitY - stage.top) * 0.52f;
        RectF track = inks.scratch2;
        track.set(innerL, trackCy - trackH * 0.5f, innerR, trackCy + trackH * 0.5f);
        float tr = trackH * 0.45f;
        if (inks.linesOnly) {
            canvas.drawRoundRect(track, tr, tr, inks.line(inks.neutral, 1f, 0.9f));
        } else {
            canvas.drawRoundRect(track, tr, tr, inks.fill(0xFF04060B, 0.82f));
            canvas.drawRoundRect(track, tr, tr, inks.line(0xFFFFFFFF, 0.10f, 0.8f));
        }
        // Ideal network reference marker gliding ahead of displayed puck (gap shows delay)
        float idealU = 0.08f + Math.min(1f, playT / (FRAMES + 0.5f)) * 0.84f;
        float idealX = track.left + idealU * track.width();
        canvas.drawLine(idealX, track.top - 1.2f * inks.dp, idealX, track.bottom + 1.2f * inks.dp,
                inks.line(inks.stageInk(), inks.linesOnly ? 1f : 0.48f, 1.1f));

        float puckU = sampleMotion(from, to, t, playT);
        float puckX = track.left + puckU * track.width();
        float puckR = Math.max(2.4f * inks.dp, Math.min(4.2f * inks.dp, trackH * 0.36f));

        // Cadence trailing ghosts reveal uneven latency jitter vs silk-even smoothness
        for (int g = 4; g >= 1; g--) {
            float pastT = Math.max(0f, playT - g * 0.92f);
            float gx = track.left + sampleMotion(from, to, t, pastT) * track.width();
            float fade = 1f - (g / 5.2f);
            float gr = puckR * (0.58f + 0.34f * fade);
            if (inks.linesOnly) {
                canvas.drawCircle(gx, trackCy, gr, inks.line(inks.accent, 1f, 0.9f));
            } else {
                canvas.drawCircle(gx, trackCy, gr, inks.fill(inks.rubyBright(), fade * 0.46f));
            }
        }
        if (inks.linesOnly) {
            canvas.drawCircle(puckX, trackCy, puckR, inks.fill(inks.accent, 1f));
        } else {
            canvas.drawCircle(puckX, trackCy, puckR * 2.1f, inks.fill(inks.rubyBright(), 0.28f));
            canvas.drawCircle(puckX, trackCy, puckR, inks.fill(inks.rubyBright(), 1f));
            canvas.drawCircle(puckX, trackCy, puckR * 0.46f, inks.fill(0xFFFFF8FA, 0.95f));
            // Subtle tear cue when presenting immediately (Lowest latency)
            if (to == LATENCY && t > 0.5f) {
                canvas.drawLine(puckX - puckR * 1.8f, trackCy, puckX + puckR * 1.8f, trackCy,
                        inks.line(0xFFFFD666, 0.85f, 1.0f));
            }
        }

        // 2. Bottom Band: Calibrated Frame-Time Oscilloscope
        float scopeTop = splitY + 3f * inks.dp;
        float scopeBot = stage.bottom - padY;
        float scopeH = Math.max(12f * inks.dp, scopeBot - scopeTop);
        float unit = innerW / (TICKS + 2f * EDGE);
        float origin = innerL + EDGE * unit;
        float barW = Math.min(unit * 0.62f, 11f * inks.dp);
        float dotY = scopeTop + scopeH * 0.14f;
        float barTop = scopeTop + scopeH * 0.42f;
        float barBot = scopeTop + scopeH * 0.86f;
        float tickTop = scopeTop + scopeH * 0.36f;

        // Refresh tick rails (broken cleanly around hollow pills in High Contrast)
        for (int tick = 0; tick <= TICKS; tick++) {
            float tx = origin + tick * unit;
            if (inks.linesOnly) {
                canvas.drawLine(tx, tickTop, tx, barTop - 1.5f * inks.dp, inks.line(inks.neutral, 1f, 0.9f));
                canvas.drawLine(tx, barBot + 1.5f * inks.dp, tx, scopeBot, inks.line(inks.neutral, 1f, 0.9f));
            } else {
                canvas.drawLine(tx, tickTop, tx, scopeBot,
                        inks.line(inks.stageMuted(), tick % 2 == 0 ? 0.36f : 0.18f, 0.9f));
            }
        }

        float dotR = Math.max(1.8f * inks.dp, 2.2f * inks.dp);
        float pillR = Math.min(3.5f * inks.dp, barW * 0.4f);
        Path curve = inks.path;
        for (int frame = 0; frame < FRAMES; frame++) {
            float arrived = origin + arrival(frame) * unit;
            float shownPos = origin + PreviewInks.lerp(shown(from, frame), shown(to, frame), t) * unit;
            // Smooth S-curve connector from arrival node to displayed frame pill
            float midY = (dotY + barTop) * 0.5f;
            curve.rewind();
            curve.moveTo(arrived, dotY + dotR);
            curve.cubicTo(arrived, midY, shownPos, midY, shownPos, barTop - dpClamp(inks.dp, 1.2f));
            canvas.drawPath(curve, inks.line(inks.stageInk(), inks.linesOnly ? 1f : 0.42f, 0.95f));

            float left = shownPos - barW * 0.5f;
            float right = shownPos + barW * 0.5f;
            if (inks.linesOnly) {
                canvas.drawCircle(arrived, dotY, dotR, inks.fill(inks.neutral, 1f));
                canvas.drawRoundRect(left, barTop, right, barBot, pillR, pillR, inks.line(inks.accent, 1f, 1.5f));
            } else {
                canvas.drawCircle(arrived, dotY, dotR * 1.9f, inks.fill(inks.stageInk(), 0.16f));
                canvas.drawCircle(arrived, dotY, dotR, inks.fill(inks.stageInk(), 0.92f));
                // Ambient ruby pill glow + body + specular top rim
                canvas.drawRoundRect(left - 1.2f * inks.dp, barTop - 1.2f * inks.dp,
                        right + 1.2f * inks.dp, barBot + 1.2f * inks.dp,
                        pillR + inks.dp, pillR + inks.dp, inks.fill(inks.accent, 0.24f));
                canvas.drawRoundRect(left, barTop, right, barBot, pillR, pillR, inks.fill(inks.accent, 0.96f));
                if (right - left > 4f * inks.dp) {
                    canvas.drawLine(left + 1.8f * inks.dp, barTop + 1.3f * inks.dp,
                            right - 1.8f * inks.dp, barTop + 1.3f * inks.dp,
                            inks.line(0xFFFFEBF0, 0.52f, 0.9f));
                }
            }
        }
    }

    private static float dpClamp(float dp, float value) {
        return Math.max(1f, value * dp);
    }
}
