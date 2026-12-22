package com.limelight.update;

import android.app.Activity;
import android.app.Application;
import android.content.Context;

import com.limelight.nvstream.http.HostCapabilities;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowLooper;
import org.robolectric.util.ReflectionHelpers;

import java.io.IOException;
import java.lang.ref.WeakReference;
import java.util.Collections;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

import static org.junit.Assert.*;

/**
 * Regression tests for {@link HostUpdateChecker} concurrency, failure backoff, and Activity lifecycle safety.
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class HostUpdateCheckerTest {
    private static final long BASE_TIME_MS = 1_700_000_000_000L;

    private AtomicLong fakeNow;

    private static HostCapabilities host(String version) {
        return ReflectionHelpers.callStaticMethod(HostCapabilities.class, "fromServerInfo",
                ReflectionHelpers.ClassParameter.from(String.class,
                        "<root><RustHostVersion>" + version + "</RustHostVersion></root>"));
    }

    private static ReleaseInfo release(String version) {
        return new ReleaseInfo(version, "", false, false, Collections.emptyList());
    }

    private static void awaitIdle() throws InterruptedException {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
        while (HostUpdateChecker.inFlight.get() && System.nanoTime() < deadline) {
            Thread.sleep(5);
        }
        assertFalse("HostUpdateChecker.inFlight remained true", HostUpdateChecker.inFlight.get());
        ShadowLooper.idleMainLooper();
    }

    @Before
    public void setUp() {
        fakeNow = new AtomicLong(BASE_TIME_MS);
        HostUpdateChecker.clock = fakeNow::get;
        HostUpdateChecker.inFlight.set(false);
        Context app = RuntimeEnvironment.getApplication();
        app.getSharedPreferences("update_state", Context.MODE_PRIVATE).edit().clear().commit();
        app.getSharedPreferences("host_update_state", Context.MODE_PRIVATE).edit().clear().commit();
    }

    @After
    public void tearDown() {
        HostUpdateChecker.fetcher = HostUpdateChecker.DEFAULT_FETCHER;
        HostUpdateChecker.clock = System::currentTimeMillis;
        HostUpdateChecker.inFlight.set(false);
        Context app = RuntimeEnvironment.getApplication();
        app.getSharedPreferences("update_state", Context.MODE_PRIVATE).edit().clear().commit();
        app.getSharedPreferences("host_update_state", Context.MODE_PRIVATE).edit().clear().commit();
    }

    @Test
    public void concurrentChecksGuardInFlightToSingleBackgroundFetch() throws Exception {
        CountDownLatch fetchStarted = new CountDownLatch(1);
        CountDownLatch releaseFetch = new CountDownLatch(1);
        AtomicInteger fetchCalls = new AtomicInteger();
        AtomicInteger uiCallbacks = new AtomicInteger();

        HostUpdateChecker.fetcher = () -> {
            fetchCalls.incrementAndGet();
            fetchStarted.countDown();
            try {
                assertTrue(releaseFetch.await(5, TimeUnit.SECONDS));
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            return release("7.2.0");
        };

        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create().resume()) {
            Activity activity = controller.get();
            HostCapabilities caps = host("7.1.0");
            for (int i = 0; i < 20; i++) {
                HostUpdateChecker.check(activity, caps, a -> uiCallbacks.incrementAndGet());
            }
            assertTrue("first check must enter fetcher", fetchStarted.await(5, TimeUnit.SECONDS));
            assertTrue("inFlight must stay true while fetch is blocked", HostUpdateChecker.inFlight.get());
            assertEquals("only one background fetch may run at a time", 1, fetchCalls.get());

            releaseFetch.countDown();
            awaitIdle();
            // Allow the UI runnable posted immediately after inFlight clears to run.
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(2);
            while (uiCallbacks.get() == 0 && System.nanoTime() < deadline) {
                ShadowLooper.idleMainLooper();
                Thread.sleep(5);
            }
            assertEquals(1, fetchCalls.get());
            assertEquals(1, uiCallbacks.get());
            assertEquals("7.2.0", HostUpdateChecker.availableVersion(activity, null, caps));
        }
    }

    @Test
    public void failureBackoffPreventsRepeatedPollingRetriesAndResetsOnSuccess() throws Exception {
        AtomicInteger fetchCalls = new AtomicInteger();
        AtomicInteger uiCallbacks = new AtomicInteger();
        CountDownLatch failDone = new CountDownLatch(1);

        HostUpdateChecker.fetcher = () -> {
            fetchCalls.incrementAndGet();
            try {
                throw new IOException("offline LAN");
            } finally {
                failDone.countDown();
            }
        };

        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create().resume()) {
            Activity activity = controller.get();
            HostCapabilities caps = host("7.1.0");

            HostUpdateChecker.check(activity, caps, a -> uiCallbacks.incrementAndGet());
            assertTrue(failDone.await(5, TimeUnit.SECONDS));
            awaitIdle();
            assertEquals(1, fetchCalls.get());
            assertEquals("failed check must not fire UI refresh", 0, uiCallbacks.get());

            // Simulate repeated ~1.5 s PC polls across the 15-minute initial backoff window.
            for (long offsetMs : new long[] {1_500L, 10_000L, 60_000L, 14L * 60_000L + 59_000L}) {
                fakeNow.set(BASE_TIME_MS + offsetMs);
                HostUpdateChecker.check(activity, caps, a -> uiCallbacks.incrementAndGet());
                assertFalse("backed-off poll must not start a thread", HostUpdateChecker.inFlight.get());
            }
            assertEquals(1, fetchCalls.get());

            // After 15 minutes, a second failed attempt backs off for 30 minutes.
            long secondFailureAt = BASE_TIME_MS + HostUpdateChecker.FAILURE_BACKOFF_INITIAL_MS;
            fakeNow.set(secondFailureAt);
            assertFalse(HostUpdateChecker.refresh(activity.getApplicationContext(), caps));
            assertEquals(2, fetchCalls.get());

            fakeNow.set(secondFailureAt + 29L * 60_000L);
            HostUpdateChecker.check(activity, caps, a -> uiCallbacks.incrementAndGet());
            assertEquals(2, fetchCalls.get());

            // After 30 minutes, a third failed attempt backs off for the 60-minute cap.
            long thirdFailureAt = secondFailureAt + 30L * 60_000L;
            fakeNow.set(thirdFailureAt);
            assertFalse(HostUpdateChecker.refresh(activity.getApplicationContext(), caps));
            assertEquals(3, fetchCalls.get());

            fakeNow.set(thirdFailureAt + 59L * 60_000L);
            HostUpdateChecker.check(activity, caps, a -> uiCallbacks.incrementAndGet());
            assertEquals(3, fetchCalls.get());

            // After 60 minutes, once online again, the check succeeds and clears failure backoff state.
            long recoveryAt = thirdFailureAt + HostUpdateChecker.FAILURE_BACKOFF_MAX_MS;
            fakeNow.set(recoveryAt);
            HostUpdateChecker.fetcher = () -> {
                fetchCalls.incrementAndGet();
                return release("7.3.0");
            };
            assertTrue(HostUpdateChecker.refresh(activity.getApplicationContext(), caps));
            assertEquals(4, fetchCalls.get());
            assertEquals("7.3.0", HostUpdateChecker.availableVersion(activity, null, caps));
            assertEquals(0L, activity.getSharedPreferences("host_update_state", Context.MODE_PRIVATE)
                    .getLong("last_failure", 0L));
            assertEquals(0, activity.getSharedPreferences("host_update_state", Context.MODE_PRIVATE)
                    .getInt("failure_count", 0));
        }
    }

    @Test
    public void clockRollbackExpiresFailureBackoff() {
        Context app = RuntimeEnvironment.getApplication();
        HostCapabilities caps = host("7.1.0");
        AtomicInteger fetchCalls = new AtomicInteger();
        HostUpdateChecker.fetcher = () -> {
            if (fetchCalls.incrementAndGet() == 1) {
                throw new IOException("offline");
            }
            return release("7.4.0");
        };

        assertFalse(HostUpdateChecker.refresh(app, caps));
        assertEquals(1, fetchCalls.get());

        // Clock moves backwards before last_failure: backoff must not trap checks indefinitely.
        fakeNow.set(BASE_TIME_MS - 60_000L);
        assertTrue(HostUpdateChecker.refresh(app, caps));
        assertEquals(2, fetchCalls.get());
        assertEquals("7.4.0", HostUpdateChecker.availableVersion(app, null, caps));
    }

    @Test
    public void destroyedActivitySkipsCallbackAndBackgroundThreadDoesNotPinActivity() throws Exception {
        CountDownLatch fetchStarted = new CountDownLatch(1);
        CountDownLatch releaseFetch = new CountDownLatch(1);
        AtomicInteger uiCallbacks = new AtomicInteger();

        HostUpdateChecker.fetcher = () -> {
            fetchStarted.countDown();
            try {
                assertTrue(releaseFetch.await(5, TimeUnit.SECONDS));
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            return release("7.5.0");
        };

        // 1. Destroyed Activity never receives the UI callback.
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).create().resume()) {
            Activity activity = controller.get();
            HostUpdateChecker.check(activity, host("7.1.0"), a -> uiCallbacks.incrementAndGet());
            assertTrue(fetchStarted.await(5, TimeUnit.SECONDS));
            controller.pause().stop().destroy();
            releaseFetch.countDown();
            awaitIdle();
            assertEquals("destroyed Activity must not receive UI callback", 0, uiCallbacks.get());
        }

        // 2. Active background thread holds only a WeakReference to the Activity (GC-eligible while blocked).
        Context app = RuntimeEnvironment.getApplication();
        app.getSharedPreferences("host_update_state", Context.MODE_PRIVATE).edit().clear().commit();
        CountDownLatch gcFetchStarted = new CountDownLatch(1);
        CountDownLatch gcReleaseFetch = new CountDownLatch(1);
        HostUpdateChecker.fetcher = () -> {
            gcFetchStarted.countDown();
            try {
                assertTrue(gcReleaseFetch.await(5, TimeUnit.SECONDS));
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            return release("7.6.0");
        };

        WeakReference<Activity> activityRef = startCheckWithUnpinnedActivity(app, host("7.1.0"));
        assertTrue(gcFetchStarted.await(5, TimeUnit.SECONDS));
        try {
            for (int i = 0; i < 20 && activityRef.get() != null; i++) {
                System.gc();
                Thread.sleep(25);
            }
            assertNull("background host update check thread must not strongly retain Activity",
                    activityRef.get());
        } finally {
            gcReleaseFetch.countDown();
            awaitIdle();
        }
    }

    @Test
    public void releaseInfoParsesAndroidRuntimeJsonNullBodyAndAssets() throws Exception {
        ReleaseInfo parsed = ReleaseInfo.parse(
                "{\"tag_name\":\"v8.0.0\",\"body\":null,\"draft\":false,\"prerelease\":false,"
                        + "\"assets\":[{\"name\":\"nightjar-8.0.0.apk\",\"size\":1234,"
                        + "\"browser_download_url\":\"https://github.com/RamazanKara/nightjar/releases/download/v8.0.0/nightjar-8.0.0.apk\"}]}");
        assertEquals("v8.0.0", parsed.tag);
        assertEquals("", parsed.body);
        assertEquals(1, parsed.assets.size());
        assertEquals("nightjar-8.0.0.apk", parsed.apkAsset(false).name);
    }

    private static WeakReference<Activity> startCheckWithUnpinnedActivity(Context app, HostCapabilities caps) {
        Activity transientActivity = new Activity() {
            @Override
            public Context getApplicationContext() {
                return app;
            }
        };
        WeakReference<Activity> ref = new WeakReference<>(transientActivity);
        HostUpdateChecker.check(transientActivity, caps, a -> { });
        return ref;
    }
}
