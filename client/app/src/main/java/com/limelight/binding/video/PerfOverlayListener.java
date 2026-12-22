package com.limelight.binding.video;

/**
 * Listener receiving formatted performance-overlay strings and structured HUD telemetry snapshots
 * from the video decoder renderer.
 */
public interface PerfOverlayListener {
    void onPerfUpdate(String video, String network, String decode, CharSequence statisticsText,
                      CharSequence compactText, CharSequence microText);

    /** Delivers structured telemetry for 4-style and per-metric filtered HUD rendering. */
    default void onPerfSnapshot(PerformanceHudConfig.Snapshot snapshot) {
    }
}
