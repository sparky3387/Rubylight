/**
 * Regression tests for AAU-31 ({@link HeroArtLoader}, {@link CoverLoaders}),
 * AAU-34 ({@link HomeViewSheet}, {@link HostCapsule}, {@link GameDetailView}),
 * AAU-39 ({@link HostSheet}), and AAU-40 ({@link GameDetailActivity}, {@link GameDetailView}).
 */
package com.limelight.console;

import android.app.Application;
import android.content.ComponentCallbacks2;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.os.Bundle;
import android.os.Looper;
import android.util.LruCache;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.view.View;
import android.widget.FrameLayout;

import androidx.appcompat.app.AppCompatActivity;

import com.limelight.PcViewLifecycleTest;
import com.limelight.R;
import com.limelight.computers.ComputerManagerService;
import com.limelight.computers.HostActions;
import com.limelight.grid.assets.CachedAppAssetLoader;
import com.limelight.grid.assets.MemoryAssetLoader;
import com.limelight.nativeapi.ConsoleSnapshot;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.ui.ActionSheet;
import com.limelight.ui.GlassHost;
import com.limelight.ui.InputSource;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.Shadows;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.util.Collections;
import java.util.List;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.atomic.AtomicInteger;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class,
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class ConsoleMediumFixesTest {
    public static final class RecreateTrackingActivity extends AppCompatActivity {
        int recreateCalls;

        @Override
        protected void onCreate(Bundle savedInstanceState) {
            setTheme(R.style.AppTheme);
            super.onCreate(savedInstanceState);
        }

        @Override
        public void recreate() {
            recreateCalls++;
        }
    }

    @After
    public void cleanupCaches() {
        HeroArtLoader.clearMemoryCache();
        CoverLoaders.clearMemoryCache();
        MemoryAssetLoader.trimMemory(true);
    }

    @Test
    public void heroArtAndCoverLoadersTrimAndEvictOnMemoryTrimAndReleasePools() {
        Context app = RuntimeEnvironment.getApplication();
        CoverLoaders loaders = new CoverLoaders(app, "u", 160);
        ComputerDetails pc = new ComputerDetails();
        pc.uuid = "hero-pc";
        NvApp nvApp = new NvApp("Game", 7, false);

        LruCache<String, Bitmap> heroMem = ReflectionHelpers.getStaticField(HeroArtLoader.class, "MEMORY");
        LruCache<String, Bitmap> infoMem = ReflectionHelpers.getStaticField(CoverLoaders.class, "INFO_COVER_CACHE");
        heroMem.put("hero-key", Bitmap.createBitmap(16, 16, Bitmap.Config.ARGB_8888));
        infoMem.put("info-key", Bitmap.createBitmap(16, 16, Bitmap.Config.ARGB_8888));
        assertTrue(HeroArtLoader.memoryCacheSizeForTest() > 0);
        assertTrue(infoMem.size() > 0);

        HeroArtLoader.handleTrimMemory(ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN);
        assertEquals(0, HeroArtLoader.memoryCacheSizeForTest());
        assertEquals(0, infoMem.size());

        // Populate loader and verify release() shuts down its per-host CachedAppAssetLoader pools.
        CachedAppAssetLoader pool = ReflectionHelpers.callInstanceMethod(loaders, "loader",
                ReflectionHelpers.ClassParameter.from(ComputerDetails.class, pc));
        ThreadPoolExecutor fg = ReflectionHelpers.getField(pool, "foregroundExecutor");
        loaders.release();
        assertTrue(fg.isShutdown());
    }

    @Test
    public void hostSheetCloseBeforePendingAnimateInRemainsClosed() {
        try (ActivityController<HostSheetTest.Screen> controller =
                     Robolectric.buildActivity(HostSheetTest.Screen.class).setup().visible()) {
            HostSheetTest.Screen screen = controller.get();
            FrameLayout root = new FrameLayout(screen);
            GlassHost host = new GlassHost(screen);
            root.addView(host);
            View anchor = new View(screen);
            root.addView(anchor);
            screen.setContentView(root);
            HostSheet sheet = HostSheet.attach(screen, host, anchor);
            ReflectionHelpers.setField(sheet, "form", com.limelight.ui.GlassForm.PHONE);

            ComputerDetails details = new ComputerDetails();
            details.state = ComputerDetails.State.ONLINE;
            HomeModel.HostCard card = new HomeModel.HostCard("u1", "PC", HomeModel.HostLine.GAMES, 1, true);
            List<HostSheet.Row> rows = Collections.singletonList(HostSheet.rowOf(screen, card, details, null, true));

            sheet.show(rows, picked -> {});
            // Close immediately before the posted slide-in runnable runs on the main looper.
            sheet.close();
            Shadows.shadowOf(Looper.getMainLooper()).idle();

            assertFalse("HostSheet closed before post(animateIn) must not re-open", sheet.isOpen());
            assertNull("Pending slide-in runnable must be cancelled on close()",
                    ReflectionHelpers.getField(sheet, "pendingSlideIn"));
            assertEquals(View.GONE, sheet.getVisibility());
        }
    }

    @Test
    public void homeViewSheetAndHostCapsuleDismissCleanlyWithoutRecreatingActivity() {
        try (ActivityController<RecreateTrackingActivity> controller =
                     Robolectric.buildActivity(RecreateTrackingActivity.class).setup().visible()) {
            RecreateTrackingActivity activity = controller.get();
            HomeViewSheet sheet = new HomeViewSheet(activity);
            final HomeView[] current = {new HomeView(HomeView.Layout.GRID, HomeView.Group.NONE, HomeView.Size.MEDIUM)};
            HomeModel model = HomeModel.empty();
            sheet.show(() -> current[0], v -> current[0] = v, model, false);
            assertNotNull(ReflectionHelpers.getField(sheet, "viewSheet"));

            sheet.dismiss();
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertNull(ReflectionHelpers.getField(sheet, "viewSheet"));
            assertEquals("Dismissing HomeViewSheet during teardown must not call recreate()", 0, activity.recreateCalls);

            FrameLayout hostRoot = new FrameLayout(activity);
            View capsule = new View(activity);
            hostRoot.addView(capsule);
            activity.setContentView(hostRoot);
            HostCapsule hc = new HostCapsule(activity, hostRoot, capsule, new HostCapsule.Screen() {
                @Override public HomeModel model() { return model; }
                @Override public ComputerDetails host(String uuid) { return null; }
                @Override public ComputerManagerService.ComputerManagerBinder binder() { return null; }
                @Override public HostActions actions() { return null; }
                @Override public void setHostFilter(String uuid) { }
            });
            ActionSheet dummy = new ActionSheet(activity, "PC");
            ReflectionHelpers.setField(hc, "menu", dummy);
            dummy.show();
            hc.dismiss();
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertNull(ReflectionHelpers.getField(hc, "menu"));
            assertFalse(dummy.isShowing());
        }
    }

    @Test
    public void gameDetailViewDismissesProfileSheetAndDedupsRepeatedInput() {
        Intent intent = new Intent(RuntimeEnvironment.getApplication(), GameDetailShellTest.Detail.class)
                .putExtra(GameDetailActivity.EXTRA_HOST_UUID, "tower")
                .putExtra(GameDetailActivity.EXTRA_APP_ID, 11)
                .putExtra(GameDetailActivity.EXTRA_TITLE, "Portal")
                .putExtra(GameDetailActivity.EXTRA_HOST_NAME, "Tower");
        try (ActivityController<GameDetailShellTest.Detail> controller =
                     Robolectric.buildActivity(GameDetailShellTest.Detail.class, intent).setup().visible()) {
            GameDetailShellTest.Detail activity = controller.get();
            GameDetailView detailView = ReflectionHelpers.getField(activity, "views");
            assertNotNull(detailView);

            ActionSheet profile = new ActionSheet(activity, "Profile");
            ReflectionHelpers.setField(detailView, "profileSheet", profile);
            profile.show();

            // Repeated identical input/vendor calls should hit early return after first update.
            detailView.onInput(InputSource.PAD, 0x054c);
            detailView.onInput(InputSource.PAD, 0x054c);
            detailView.updateBackBadge(true, 0x054c);
            assertEquals(InputSource.PAD, ReflectionHelpers.getField(detailView, "lastInputSource"));
            assertEquals(Integer.valueOf(0x054c), ReflectionHelpers.getField(detailView, "lastPadVendor"));

            // Non-pad pointer motion switches input badge to NONE without getDevice() lookup; repeat stays idempotent.
            MotionEvent mouseMove = MotionEvent.obtain(0, 0, MotionEvent.ACTION_HOVER_MOVE, 10f, 10f, 0);
            mouseMove.setSource(InputDevice.SOURCE_MOUSE);
            activity.dispatchGenericMotionEvent(mouseMove);
            assertEquals(InputSource.NONE, ReflectionHelpers.getField(detailView, "lastInputSource"));
            assertEquals(Integer.valueOf(0), ReflectionHelpers.getField(detailView, "lastPadVendor"));
            activity.dispatchGenericMotionEvent(mouseMove);
            mouseMove.recycle();
            assertEquals(InputSource.NONE, ReflectionHelpers.getField(detailView, "lastInputSource"));

            controller.pause().stop().destroy();
            assertNull("onDestroy must clear GameDetailView profileSheet",
                    ReflectionHelpers.getField(detailView, "profileSheet"));
            assertFalse(profile.isShowing());
        }
    }
}
