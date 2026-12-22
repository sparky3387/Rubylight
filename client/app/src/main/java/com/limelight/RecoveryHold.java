package com.limelight;

import android.graphics.Bitmap;
import android.os.SystemClock;

import com.limelight.utils.NetworkGrace;

/**
 * The last frame of a stream that dropped, which its automatic reconnect keeps on screen with a
 * small banner instead of the reconnect screen: a blip of a few seconds (the PC switching Windows
 * sessions, a short network drop) then reads as a pause. It lasts until the next stream's first
 * frame, or for the "Network dropout timeout" (its 10 s default when Off), after which the
 * reconnect screen shows as before. Kept here so it survives the hand-off to the next stream
 * screen.
 */
final class RecoveryHold {
    private static Bitmap frame;
    private static long until;

    private RecoveryHold() {}

    /** How long a drop may hold the last frame: the "Network dropout timeout", or 10 s when Off. */
    static long holdMs(int networkGraceSeconds) {
        return 1000L * (networkGraceSeconds > 0 ? networkGraceSeconds : NetworkGrace.DEFAULT_TIMEOUT_SECONDS);
    }

    /** A drop begins a hold of {@code holdMs}; the frame comes when the capture finishes ({@link #setFrame}). */
    static synchronized void begin(long holdMs) {
        frame = null;
        until = SystemClock.elapsedRealtime() + holdMs;
    }

    static synchronized void setFrame(Bitmap captured) {
        if (until != 0) frame = captured;
    }

    static synchronized boolean active() {
        return until != 0 && SystemClock.elapsedRealtime() < until;
    }

    static synchronized Bitmap frame() {
        return active() ? frame : null;
    }

    static synchronized long remainingMs() {
        return Math.max(0, until - SystemClock.elapsedRealtime());
    }

    static synchronized void clear() {
        frame = null;
        until = 0;
    }
}
