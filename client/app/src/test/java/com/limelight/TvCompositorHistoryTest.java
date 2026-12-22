/** Exercises TV startup history in the same preference store as decoder crash accounting. */
package com.limelight;

import android.app.Application;
import android.content.Context;
import android.content.SharedPreferences;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.util.concurrent.TimeUnit;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class TvCompositorHistoryTest {
    private static final long DAY = TimeUnit.DAYS.toMillis(1);
    private final SharedPreferences prefs = RuntimeEnvironment.getApplication()
            .getSharedPreferences("DecoderTombstone", Context.MODE_PRIVATE);

    @Test
    public void twoRecoveriesStartOneWeekThatTrialsCannotExtend() {
        assertFalse(TvCompositorHistory.proven(prefs, "tv", DAY));
        TvCompositorHistory.recordRecovery(prefs, "tv", DAY);
        TvCompositorHistory.recordRecovery(prefs, "tv", DAY);
        assertFalse(TvCompositorHistory.proven(prefs, "tv", 2 * DAY));
        TvCompositorHistory.recordRecovery(prefs, "tv", 7 * DAY);
        assertTrue(TvCompositorHistory.proven(prefs, "tv", 7 * DAY));
        TvCompositorHistory.recordRecovery(prefs, "tv", 8 * DAY);
        assertTrue(TvCompositorHistory.proven(prefs, "tv", 14 * DAY - 1));
        assertFalse(TvCompositorHistory.proven(prefs, "tv", 14 * DAY));
    }

    @Test
    public void oldOrFutureRecoveriesCannotConfirmAnotherSession() {
        TvCompositorHistory.recordRecovery(prefs, "tv", DAY);
        TvCompositorHistory.recordRecovery(prefs, "tv", 8 * DAY);
        assertFalse(TvCompositorHistory.proven(prefs, "tv", 8 * DAY));
        TvCompositorHistory.recordRecovery(prefs, "tv", 6 * DAY);
        assertFalse(TvCompositorHistory.proven(prefs, "tv", 6 * DAY));
        TvCompositorHistory.recordRecovery(prefs, "tv", 7 * DAY);
        assertTrue(TvCompositorHistory.proven(prefs, "tv", 7 * DAY));
        assertFalse(TvCompositorHistory.proven(prefs, "tv", 6 * DAY));
        assertFalse(TvCompositorHistory.proven(prefs, "tv", 8 * DAY));
    }

    @Test
    public void onlyTheLastConfigurationCanQualify() {
        TvCompositorHistory.recordRecovery(prefs, "tv", DAY);
        TvCompositorHistory.recordRecovery(prefs, "tv", 2 * DAY);
        assertFalse(TvCompositorHistory.proven(prefs, "TV", 2 * DAY));
        TvCompositorHistory.recordRecovery(prefs, "TV", 3 * DAY);
        assertFalse(TvCompositorHistory.proven(prefs, "TV", 3 * DAY));
        assertFalse(TvCompositorHistory.proven(prefs, "tv", 3 * DAY));
    }

    @Test
    public void failedTrialForgetsOnlyItsOwnHistoryAndPreservesCrashMarkers() {
        prefs.edit().putInt("CrashCount", 2).putBoolean("StreamActive", true).apply();
        TvCompositorHistory.recordRecovery(prefs, "tv", DAY);
        TvCompositorHistory.recordRecovery(prefs, "tv", 2 * DAY);
        TvCompositorHistory.forget(prefs, "other");
        assertTrue(TvCompositorHistory.proven(prefs, "tv", 2 * DAY));
        TvCompositorHistory.forget(prefs, "tv");
        assertEquals(2, prefs.getInt("CrashCount", 0));
        assertTrue(prefs.getBoolean("StreamActive", false));
        TvCompositorHistory.recordRecovery(prefs, "tv", 3 * DAY);
        assertFalse(TvCompositorHistory.proven(prefs, "tv", 3 * DAY));
    }
}
