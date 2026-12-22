package com.limelight.update;

import android.app.Activity;
import android.content.Context;
import android.content.SharedPreferences;

import com.limelight.LimeLog;
import com.limelight.nativeapi.KnownUpdates;
import com.limelight.nvstream.http.HostCapabilities;

import java.io.IOException;
import java.lang.ref.WeakReference;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.Consumer;
import java.util.function.LongSupplier;

/** Checks for newer Rubylight host releases and exposes cached version availability per PC. */
public final class HostUpdateChecker {
    static final long FAILURE_BACKOFF_INITIAL_MS = 15L * 60 * 1000;
    static final long FAILURE_BACKOFF_MAX_MS = 60L * 60 * 1000;

    private static final String KEY_LAST_CHECK = "last_check";
    private static final String KEY_LATEST_VERSION = "latest_version";
    private static final String KEY_LAST_FAILURE = "last_failure";
    private static final String KEY_FAILURE_COUNT = "failure_count";

    interface Fetcher {
        ReleaseInfo fetchLatestHost() throws IOException;
    }

    static final Fetcher DEFAULT_FETCHER = UpdateChecker::fetchLatestHost;
    static volatile Fetcher fetcher = DEFAULT_FETCHER;
    static volatile LongSupplier clock = System::currentTimeMillis;

    static final AtomicBoolean inFlight = new AtomicBoolean(false);

    private HostUpdateChecker() { }

    private static SharedPreferences state(Context context) {
        return context.getSharedPreferences("host_update_state", Context.MODE_PRIVATE);
    }

    static long failureBackoffMs(int consecutiveFailures) {
        int shift = Math.min(Math.max(consecutiveFailures - 1, 0), 2);
        return Math.min(FAILURE_BACKOFF_MAX_MS, FAILURE_BACKOFF_INITIAL_MS << shift);
    }

    static boolean isInFailureBackoff(SharedPreferences prefs, long nowMs) {
        long lastFailure = prefs.getLong(KEY_LAST_FAILURE, 0);
        if (lastFailure <= 0 || nowMs < lastFailure) {
            return false;
        }
        int failures = Math.max(1, prefs.getInt(KEY_FAILURE_COUNT, 1));
        return nowMs - lastFailure < failureBackoffMs(failures);
    }

    /**
     * Only a build that updates itself asks GitHub, and there Settings can turn the check off. A store build hides that
     * switch, so it never asks: it shows what the host itself reports ({@link KnownUpdates}).
     */
    private static boolean isDue(Context context, HostCapabilities caps) {
        if (context == null || caps == null || !UpdateFlow.isAvailable(context)
                || !caps.isRubylight() || SemVer.parse(caps.hostVersion()) == null) {
            return false;
        }
        SharedPreferences prefs = state(context);
        long now = clock.getAsLong();
        if (isInFailureBackoff(prefs, now)) {
            return false;
        }
        return UpdatePolicy.isCheckDue(new UpdatePrefs(context).isAutoCheck(),
                prefs.getLong(KEY_LAST_CHECK, 0), now);
    }

    /**
     * The newer Rubylight version for this PC, or null. The host's own answer (GET /update, which also knows its
     * update channel) wins; without one, a build that updates itself falls back to the latest GitHub release.
     */
    public static String availableVersion(Context context, String hostUuid, HostCapabilities caps) {
        if (!caps.isRubylight()) return null;
        if (KnownUpdates.answered(hostUuid)) return KnownUpdates.offered(hostUuid);
        if (!UpdateFlow.isAvailable(context)) return null;
        String latest = state(context).getString(KEY_LATEST_VERSION, "");
        return SemVer.isNewer(latest, caps.hostVersion()) ? latest : null;
    }

    public static void check(Activity activity, HostCapabilities caps, Runnable changed) {
        if (activity == null || changed == null) return;
        WeakReference<Runnable> changedRef = new WeakReference<>(changed);
        check(activity, caps, ignored -> {
            Runnable callback = changedRef.get();
            if (callback != null) callback.run();
        });
    }

    /**
     * Triggers at most one background release check when due; {@code onUpdated} must be stateless so
     * the background thread never strongly retains {@code activity}.
     */
    public static <A extends Activity> void check(A activity, HostCapabilities caps, Consumer<A> onUpdated) {
        if (activity == null || onUpdated == null) return;
        Context app = activity.getApplicationContext();
        Context appContext = app != null ? app : activity;
        if (!isDue(appContext, caps)) return;
        if (!inFlight.compareAndSet(false, true)) return;
        WeakReference<A> activityRef = new WeakReference<>(activity);
        Thread worker = new Thread(() -> {
            boolean updated = false;
            try {
                updated = refresh(appContext, caps);
            } finally {
                inFlight.set(false);
            }
            if (!updated) return;
            A target = activityRef.get();
            if (target != null && !target.isFinishing() && !target.isDestroyed()) {
                target.runOnUiThread(() -> {
                    A uiTarget = activityRef.get();
                    if (uiTarget != null && !uiTarget.isFinishing() && !uiTarget.isDestroyed()) {
                        onUpdated.accept(uiTarget);
                    }
                });
            }
        }, "nightjar-host-update-check");
        try {
            worker.start();
        } catch (Throwable t) {
            inFlight.set(false);
            throw t;
        }
    }

    // PC polling and direct stream launches share one cached release, regardless of the number of PCs.
    static synchronized boolean refresh(Context context, HostCapabilities caps) {
        if (!isDue(context, caps)) return false;
        SharedPreferences prefs = state(context);
        try {
            ReleaseInfo release = fetcher.fetchLatestHost();
            prefs.edit()
                    .putLong(KEY_LAST_CHECK, clock.getAsLong())
                    .putString(KEY_LATEST_VERSION, release.isUpdateFor("0.0.0") ? release.version() : "")
                    .remove(KEY_LAST_FAILURE)
                    .remove(KEY_FAILURE_COUNT)
                    .apply();
            return true;
        } catch (UpdateException.RateLimited e) {
            prefs.edit()
                    .putLong(KEY_LAST_CHECK, clock.getAsLong())
                    .remove(KEY_LAST_FAILURE)
                    .remove(KEY_FAILURE_COUNT)
                    .apply();
            LimeLog.info("Host update check rate limited");
            return false;
        } catch (Exception e) {
            int failures = Math.min(prefs.getInt(KEY_FAILURE_COUNT, 0) + 1, 16);
            prefs.edit()
                    .putLong(KEY_LAST_FAILURE, clock.getAsLong())
                    .putInt(KEY_FAILURE_COUNT, failures)
                    .apply();
            LimeLog.info("Host update check failed: " + e);
            return false;
        }
    }
}
