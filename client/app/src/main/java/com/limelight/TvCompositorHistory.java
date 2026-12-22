/** Remembers two ordinary display callback recoveries for one local TV configuration. */
package com.limelight;

import android.content.SharedPreferences;

import java.util.concurrent.TimeUnit;

final class TvCompositorHistory {
    private static final String CONFIG = "TvCompositorConfig";
    private static final String RECOVERED_AT = "TvCompositorRecoveredAt";
    private static final String PROVEN = "TvCompositorProven";
    private static final long WEEK_MS = TimeUnit.DAYS.toMillis(7);

    private TvCompositorHistory() {}

    private static boolean recent(long lastMs, long nowMs) {
        return lastMs >= 0 && nowMs >= lastMs && nowMs - lastMs < WEEK_MS;
    }

    static synchronized boolean proven(SharedPreferences prefs, String key, long nowMs) {
        if (!key.equals(prefs.getString(CONFIG, null))) return false;
        if (!recent(prefs.getLong(RECOVERED_AT, -1), nowMs)) {
            forget(prefs, key);
            return false;
        }
        return prefs.getBoolean(PROVEN, false);
    }

    /** Call once per session on ordinary recovery. Early trials never extend the second recovery's deadline. */
    static synchronized void recordRecovery(SharedPreferences prefs, String key, long nowMs) {
        long lastMs = prefs.getLong(RECOVERED_AT, -1);
        boolean repeat = key.equals(prefs.getString(CONFIG, null)) && recent(lastMs, nowMs);
        if (repeat && (lastMs == nowMs || prefs.getBoolean(PROVEN, false))) return;
        prefs.edit().putString(CONFIG, key).putLong(RECOVERED_AT, nowMs).putBoolean(PROVEN, repeat).apply();
    }

    static synchronized void forget(SharedPreferences prefs, String key) {
        if (key.equals(prefs.getString(CONFIG, null))) {
            prefs.edit().remove(CONFIG).remove(RECOVERED_AT).remove(PROVEN).apply();
        }
    }
}
