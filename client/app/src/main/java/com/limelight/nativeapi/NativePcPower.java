package com.limelight.nativeapi;

import com.limelight.nvstream.jni.Json;

/**
 * Restart PC, Shut down PC (GET /power) and the host's update (GET /update), read as pc_power.rs reads them:
 * fields a host leaves out decode as false or null, so an older or newer host still parses.
 */
public final class NativePcPower {
    /** The native features that offer them. */
    public static final String FEATURE_RESTART = "power.restart";
    public static final String FEATURE_SHUTDOWN = "power.shutdown";
    public static final String FEATURE_HIBERNATE = "power.hibernate";
    public static final String FEATURE_UPDATE = "update";

    private NativePcPower() {
    }

    /** What the person asks the PC to do, with the JNI code that runs it. */
    public enum Action {
        RESTART(0),
        SHUT_DOWN(1),
        HIBERNATE(2);

        public final int code;

        Action(int code) {
            this.code = code;
        }
    }

    /**
     * GET /update, and the answer of an accepted POST /update/install, with what pc_power.rs's rules make of it
     * (native_api.rs's update_json): Java reads the verdicts and never decides them itself.
     */
    public static final class Update {
        public final String currentVersion;
        /** Null when the host knows of none. */
        public final String latestVersion;
        /** idle, waiting, downloading, ready, installing, or a newer host's phase. */
        public final String phase;
        public final boolean installSupported;
        /** Why the install waits for another device's stream, in the host's words; null when it does not. */
        public final String waitingFor;
        /** The updater's last error, null when it gave none. */
        public final String error;
        /** The version to install, without a leading v, or null. */
        private final String offered;
        /** It installs, or is queued as an Install now already: nothing to offer again. */
        public final boolean installingNow;
        /** An update is queued, downloading or installing. */
        public final boolean inProgress;
        /** The updater failed; {@link #failure} is its words, or null. */
        public final boolean failed;
        public final String failure;
        /** Read while following an install: the PC answers on the version being installed. */
        public final boolean arrived;
        /** Read while following an install: the PC is back on another version with nothing under way. */
        public final boolean gaveUp;

        Update(Json.Obj json) {
            this(json.optString("current_version", ""), text(json, "latest_version"), json.optString("phase", ""),
                    json.optBoolean("install_supported"), text(json, "waiting_for"), text(json, "error"),
                    text(json, "offered"), json.optBoolean("installing_now"), json.optBoolean("in_progress"),
                    json.optBoolean("failed"), text(json, "failure"), json.optBoolean("arrived"),
                    json.optBoolean("gave_up"));
        }

        private Update(String currentVersion, String latestVersion, String phase, boolean installSupported,
                       String waitingFor, String error, String offered, boolean installingNow, boolean inProgress,
                       boolean failed, String failure, boolean arrived, boolean gaveUp) {
            this.currentVersion = currentVersion;
            this.latestVersion = latestVersion;
            this.phase = phase;
            this.installSupported = installSupported;
            this.waitingFor = waitingFor;
            this.error = error;
            this.offered = offered;
            this.installingNow = installingNow;
            this.inProgress = inProgress;
            this.failed = failed;
            this.failure = failure;
            this.arrived = arrived;
            this.gaveUp = gaveUp;
        }

        /** The version to offer, without a leading v, when there is one to install; otherwise null. */
        public String offered() {
            return offered;
        }

        /** As desktop after a tap: under way, so the menu offers no second install until the next read says. */
        Update installing() {
            return new Update(currentVersion, latestVersion, "installing", installSupported, waitingFor, error,
                    offered, true, true, failed, failure, arrived, gaveUp);
        }
    }

    static Update parseUpdate(Json.Obj json) {
        if (json == null) throw new Json.SyntaxException("no update object");
        return new Update(json);
    }

    private static String text(Json.Obj json, String key) {
        if (json == null || json.isNull(key)) {
            return null;
        }
        Object value = json.raw(key);
        return value instanceof String ? (String) value : null;
    }
}
