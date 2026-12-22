package com.limelight.console;

import static com.limelight.nativeapi.NativeApiFixtures.game;
import static com.limelight.nativeapi.NativeApiFixtures.library;
import static com.limelight.nativeapi.NativeApiFixtures.nativeHost;
import static com.limelight.nativeapi.NativeApiFixtures.ok;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;
import static org.robolectric.Shadows.shadowOf;

import android.app.Application;
import android.content.Intent;
import android.content.ServiceConnection;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.LinearGradient;
import android.graphics.Paint;
import android.graphics.Shader;
import android.os.Looper;
import android.preference.PreferenceManager;
import android.view.View;
import android.view.ViewGroup;
import android.widget.ImageView;
import android.widget.TextView;

import androidx.recyclerview.widget.RecyclerView;

import com.limelight.PcViewLifecycleTest;
import com.limelight.R;
import com.limelight.computers.ComputerManagerListener;
import com.limelight.computers.ComputerManagerService;
import com.limelight.computers.HostMenuFixture;
import com.limelight.grid.assets.CachedAppAssetLoader;
import com.limelight.grid.assets.MemoryAssetLoader;
import com.limelight.grid.assets.ScaledBitmap;
import com.limelight.nativeapi.ConsoleSnapshot;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.http.NvApp;
import com.limelight.ui.BackdropView;
import com.limelight.ui.HeroStageView;
import com.limelight.ui.ScreenShots;

import org.junit.After;
import org.junit.Before;
import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.GraphicsMode;
import org.robolectric.util.ReflectionHelpers;

import java.io.File;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashSet;
import java.util.concurrent.Executor;

/**
 * Home uses a full-width phone page, a split handheld row and a TV backdrop that follows focus.
 * Set NIGHTJAR_PREVIEW_OUTPUT to render these screens. NIGHTJAR_PREVIEW_FEATURE_ART optionally
 * supplies a local test-only picture for the active session.
 */
@RunWith(RobolectricTestRunner.class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = 34, application = Application.class, shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni", qualifiers = "w412dp-h915dp-port-night-xhdpi")
public class HomeHeroStageTest {
    private static final String[] TITLES = {"Hollow Knight", "Outer Wilds", "Celeste", "Hades", "Disco Elysium", "Tunic",
            "Return of the Obra Dinn", "Stardew Valley", "Slay the Spire", "Dead Cells", "Inside", "Journey"};
    /** A host's cover as the loaders keep it in memory. */
    private static final int COVER_W = 300;
    private static final int COVER_H = 450;

    /** Home without the computer manager service. */
    public static class Home extends ConsoleHomeActivity {
        final java.util.List<String> polls = new java.util.concurrent.CopyOnWriteArrayList<>();
        final java.util.List<String> launches = new ArrayList<>();

        /** The real check would ask GitHub. */
        @Override protected void checkForUpdates() { }

        @Override protected void play(NvApp app, ComputerDetails computer, String source) { launches.add(computer.uuid); }

        @Override public boolean bindService(Intent intent, ServiceConnection connection, int flags) {
            return false;
        }
    }

    @Rule public TemporaryFolder temporary = new TemporaryFolder();

    private ConsoleRig rig;
    private CoverLoaders covers;

    @Before
    public void setUp() throws Exception {
        PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication()).edit().clear().commit();
        rig = new ConsoleRig(temporary.newFolder());
    }

    @After
    public void tearDown() {
        com.limelight.nativeapi.KnownCapabilities.clear();
        if (covers != null) covers.release();
        HeroArtLoader.clearMemoryCache();
        GameInfo.keyPrefs(RuntimeEnvironment.getApplication()).edit().clear().commit();
        // The covers in memory are every screen's: the next test starts without this one's.
        new MemoryAssetLoader().clearCache();
        rig.close();
        PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication()).edit().clear().commit();
    }

    private static void layOut(Home home) {
        View root = home.getWindow().getDecorView();
        int w = home.getResources().getDisplayMetrics().widthPixels;
        int h = home.getResources().getDisplayMetrics().heightPixels;
        root.measure(View.MeasureSpec.makeMeasureSpec(w, View.MeasureSpec.EXACTLY), View.MeasureSpec.makeMeasureSpec(h, View.MeasureSpec.EXACTLY));
        root.layout(0, 0, w, h);
        root.getViewTreeObserver().dispatchOnGlobalLayout();
    }

    /** Lays the screen out until what one pass asks of the next has been done. */
    private static void settle(Home home) {
        for (int i = 0; i < 3; i++) {
            layOut(home);
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(300));
        }
        layOut(home);
    }

    /** One PC with these games in its library, nothing running. */
    private RecyclerView show(Home home) throws Exception {
        return show(home, false);
    }

    private RecyclerView show(Home home, boolean wideArt) throws Exception {
        return show(home, wideArt, false);
    }

    private RecyclerView show(Home home, boolean wideArt, boolean running) throws Exception {
        return show(home, wideArt, running, false);
    }

    private RecyclerView show(Home home, boolean wideArt, boolean running, boolean noArt) throws Exception {
        // The art is baked in the test's thread, so what a step asks for is there when the step is over.
        if (stage(home) != null) stage(home).setWorker(Runnable::run);
        ComputerDetails tower = nativeHost("tower", running ? "Studio PC" : "Tower", true);
        if (!running) tower.caps = HostCapabilities.UNKNOWN;
        HostFeed feed = ReflectionHelpers.getField(home, "feed");
        ReflectionHelpers.setField(feed, "binder", new ComputerManagerService().new ComputerManagerBinder() {
            @Override public boolean isPersistent() { return false; }
            @Override public void startPolling(ComputerManagerListener listener) { }
            @Override public void stopPolling() { }
            @Override public void invalidateStateForComputer(String uuid) { }
            @Override public ComputerDetails pollComputerNow(String uuid) {
                home.polls.add(uuid);
                return nativeHost(uuid, "Tower", false);
            }
            @Override public String getUniqueId() { return null; }
            @Override public void waitForPollingStopped() { }
        });
        feed.update(tower);
        String artPath = System.getenv("NIGHTJAR_PREVIEW_FEATURE_ART");
        boolean pairedPreview = running && artPath != null && !artPath.isBlank();
        String[] titles = pairedPreview ? new String[] {"Redline", "Ashfall", "Bright Water", "Cinder Road",
                "Deep Field", "Ember Keep", "Frost Line", "Glass Harbor", "Hollow Peak", "Iron Tide", "Jade Circuit", "Kite Season"}
                : TITLES;
        String[] listed = new String[titles.length];
        for (int i = 0; i < listed.length; i++) listed[i] = game("tower-g" + i, i + 1, titles[i], null, false);
        // A neighbour has a banner. The first card (Celeste) still only has its portrait cover.
        if (wideArt) listed[3] = listed[3].replace("\"artwork\":{", "\"artwork\":{\"hero\":\"/hero/4\",");
        if (running) listed[0] = game("tower-g0", 1, "Redline", null, true);
        if (noArt) {
            for (int i = 0; i < listed.length; i++) {
                org.json.JSONObject game = new org.json.JSONObject(listed[i]);
                game.remove("artwork");
                listed[i] = game.toString();
            }
        }
        rig.transport.reply("tower", "library", ok(library("r", listed)));
        rig.transport.reply("tower", "session", ok(running ? NativeApiFixtures.session("streaming", "you",
                "{\"install_id\":\"tower-g0\",\"app_id\":1,\"title\":\"Redline\"}", "[]") : NativeApiFixtures.IDLE));
        ConsoleSnapshot snapshot = rig.repository.refresh(Collections.singletonList(nativeHost("tower", tower.name, true)));
        ReflectionHelpers.setField(home, "shownSnapshot", snapshot);
        HomeModel model = HomeModel.of(snapshot, new HashSet<>(Collections.singletonList("tower")));
        // Every game's cover is in memory, as after a load: the hero's cover, the shelves' covers, the backdrop and the art on
        // the stage are then what the screen itself makes of them, and one game's are one picture.
        ReflectionHelpers.setField(home, "model", model);
        HostCapsule capsule = ReflectionHelpers.getField(home, "capsule");
        capsule.show(model);
        if (running) {
            HomeDestinationsTest.capabilities(tower, true, true);
            HomeDestinations destinations = ReflectionHelpers.getField(home, "destinations");
            destinations.refresh();
        }
        Bitmap feature = null;
        if (pairedPreview) {
            feature = android.graphics.BitmapFactory.decodeFile(artPath);
            assertNotNull("NIGHTJAR_PREVIEW_FEATURE_ART must point to a readable image", feature);
        }
        MemoryAssetLoader memory = new MemoryAssetLoader();
        for (java.util.List<HomeModel.GameCard> cards : Arrays.asList(model.allGames, model.library, model.continuePlaying, model.favourites)) {
            for (HomeModel.GameCard card : cards) {
                if (noArt) continue;
                Bitmap picture;
                if (feature == null) picture = cover(card.title);
                else if (card.appId == 1) picture = feature;
                else {
                    // Original poster fixtures live exclusively in the debug APK.
                    try (java.io.InputStream input = home.getAssets().open("demo/art/" + (card.appId + 9) + ".jpg")) {
                        picture = android.graphics.BitmapFactory.decodeStream(input);
                    }
                }
                memory.populateCache(new CachedAppAssetLoader.LoaderTuple(tower, CoverLoaders.appOf(card.title, card.appId, card.source)),
                        new ScaledBitmap(picture.getWidth(), picture.getHeight(), picture));
            }
        }
        covers = new CoverLoaders(home, "unique", 120);
        ReflectionHelpers.setField(home, "covers", covers);
        // The backdrop's blur runs in the test's thread too.
        View backdrop = home.findViewById(R.id.home_backdrop);
        ReflectionHelpers.setField(backdrop, "executor", (Executor) Runnable::run);
        ConsoleHomeAdapter shelves = ReflectionHelpers.getField(home, "shelves");
        shelves.setCovers(covers);
        shelves.submit(model);
        home.findViewById(R.id.console_loading).setVisibility(View.GONE);
        settle(home);
        return home.findViewById(R.id.console_list);
    }

    private static HeroStageView stage(Home home) {
        BackdropView backdrop = home.findViewById(R.id.home_backdrop);
        View last = backdrop.getChildAt(backdrop.getChildCount() - 1);
        return last instanceof HeroStageView ? (HeroStageView) last : null;
    }

    /** Where the tab bar starts in the window: nothing of the page may be needed under it. */
    private static int dockTop(Home home, RecyclerView list) {
        View bar = home.findViewById(R.id.shell_bar);
        if (bar != null && bar.isShown() && bar.getHeight() > 0) return topOf(bar);
        return topOf(list) + list.getHeight() - list.getPaddingBottom();
    }

    /** The phone's banner, quick-play cards and the start of the next shelf fit above the dock. */
    private static void assertTheHeroAndHalfAShelfFit(Home home, RecyclerView list, boolean halfACover) {
        View item = list.getLayoutManager().findViewByPosition(0);
        View head = item.findViewById(R.id.shelf_head);
        View cards = item.findViewById(R.id.shelf_cards);
        int dock = dockTop(home, list);
        assertEquals("no wallpaper under the list", null, stage(home));
        assertFalse("a second heading would separate the artwork from the tabs", head.isShown());
        assertEquals("the first game starts just below the top controls", topOf(item), topOf(cards));
        assertTrue("Recently Played covers stand above the tab bar: " + (topOf(cards) + cards.getHeight()) + " of " + dock,
                topOf(cards) + cards.getHeight() <= dock);
        View shelf = list.getLayoutManager().findViewByPosition(1);
        assertNotNull("the first shelf is on screen", shelf);
        View heading = shelf.findViewById(R.id.shelf_title);
        View covers = shelf.findViewById(R.id.shelf_cards);
        assertNotNull(heading);
        assertNotNull(covers);
        assertTrue("its heading is above the tab bar: " + (topOf(heading) + heading.getHeight()) + " of " + dock,
                topOf(heading) + heading.getHeight() <= dock);
        if (!halfACover) return;
        View art = ((android.view.ViewGroup) covers).getChildAt(0).findViewById(R.id.console_cover_frame);
        assertNotNull("the shelf shows covers", art);
        int half = topOf(art) + art.getHeight() / 2;
        assertTrue("and so is the upper half of its covers: " + half + " of " + dock + " (art " + topOf(art) + "+" + art.getHeight() + ")",
                half <= dock);
    }

    private static int topOf(View view) {
        int[] at = new int[2];
        view.getLocationInWindow(at);
        return at[1];
    }

    /**
     * A game's cover, the size a host's cover is kept in memory: a picture in its upper part, so a preview shows what the
     * crop and the mask keep of it, in hues of the game's own.
     */
    private static Bitmap cover(String title) {
        // Celeste, which the previews' hero is about, keeps the hues the picture was drawn in.
        int game = Math.max(0, Arrays.asList(TITLES).indexOf(title));
        float turn = (game + TITLES.length - 2) % TITLES.length * (360f / TITLES.length);
        Bitmap cover = Bitmap.createBitmap(COVER_W, COVER_H, Bitmap.Config.ARGB_8888);
        Canvas canvas = new Canvas(cover);
        canvas.scale(COVER_W / 400f, COVER_H / 600f);
        Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
        paint.setShader(new LinearGradient(0, 0, 400, 600,
                new int[] {turned(0xFFF2A65A, turn), turned(0xFFB5446E, turn), turned(0xFF2B2D6E, turn)}, null, Shader.TileMode.CLAMP));
        canvas.drawRect(0, 0, 400, 600, paint);
        paint.setShader(null);
        paint.setColor(turned(0xFFFFF3D6, turn));
        canvas.drawCircle(250 - game % 3 * 50, 190, 70, paint);
        paint.setColor(turned(0xFF1B1B3A, turn));
        for (int i = 0; i < 6; i++) canvas.drawRect(i * 80 - 20, 330 - i * 14, i * 80 + 40, 600, paint);
        return cover;
    }

    private static int turned(int color, float degrees) {
        float[] hsv = new float[3];
        Color.colorToHSV(color, hsv);
        hsv[0] = (hsv[0] + degrees) % 360f;
        return Color.HSVToColor(hsv);
    }

    /** The game the hero of a phone or a handheld is about. */
    private static HomeModel.GameCard heroGame(RecyclerView list) {
        return (HomeModel.GameCard) list.getLayoutManager().findViewByPosition(0).getTag(HomeHeroStage.GAME);
    }

    /**
     * The fixture's covers are portraits (300x450), too narrow for the sharp stage: by the
     * screen's own path the stage stays empty and the backdrop's wash carries the game.
     */
    private static void assertNoSharpStageForPortraitCover(Home home, String title) {
        HeroStageView wallpaper = stage(home);
        assertFalse("a portrait cover takes no sharp stage for " + title, wallpaper != null && wallpaper.hasArt());
    }

    private static void capture(Home home, String name) throws Exception {
        if (System.getenv("NIGHTJAR_PREVIEW_OUTPUT") == null) return;
        File directory = ScreenShots.directory("hero");
        if (directory == null) return;
        ScreenShots.capture(home, home.getResources().getDisplayMetrics().widthPixels,
                home.getResources().getDisplayMetrics().heightPixels, new File(directory, name + ".png"));
    }

    @Test public void runningGameOnPhoneKeepsTheActionVisibleAndTheWorkspaceSeparate() throws Exception {
        try (ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible()) {
            Home home = controller.get();
            RecyclerView list = show(home, false, true);
            View page = list.getLayoutManager().findViewByPosition(0);
            assertTrue(home.findViewById(R.id.home_games).isSelected());
            assertTrue(home.findViewById(R.id.home_work).isShown());
            assertEquals("Studio PC", ((TextView) home.findViewById(R.id.home_pc_name)).getText().toString());
            assertTrue(page.findViewById(R.id.continue_bookmark).isShown());
            TextView resume = page.findViewById(R.id.hero_card_play);
            assertTrue(resume.isShown() && resume.isClickable());
            assertEquals(home.getString(R.string.applist_menu_resume), resume.getText().toString());
            assertTrue(topOf(resume) + resume.getHeight() < dockTop(home, list));
            capture(home, "home-phone-running");
            home.findViewById(R.id.home_work).performClick();
            settle(home);
            assertTrue(home.findViewById(R.id.home_work_status).isShown());
            assertFalse(resume.isShown());
            capture(home, "home-phone-work");
            home.findViewById(R.id.home_games).performClick();
            settle(home);
            assertTrue(resume.isShown());
        }
    }

    @Test @Config(qualifiers = "w891dp-h411dp-land-night-xxhdpi")
    public void runningGameOnHandheldKeepsThePrimaryActionBesideTheArt() throws Exception {
        try (ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible()) {
            Home home = controller.get();
            RecyclerView list = show(home, false, true);
            View row = list.getLayoutManager().findViewByPosition(0);
            assertTrue(row.findViewById(R.id.continue_bookmark).isShown());
            TextView resume = row.findViewById(R.id.hero_play);
            assertEquals(home.getString(R.string.applist_menu_resume), resume.getText().toString());
            assertTrue(topOf(resume) + resume.getHeight() <= home.getWindow().getDecorView().getHeight());
            capture(home, "home-handheld-running");
        }
    }

    @Test public void theSoleConnectedPcHasItsCompleteMenuInTheFooter() throws Exception {
        try (ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible()) {
            Home home = controller.get();
            RecyclerView list = show(home, false, true);
            ConsoleHomeAdapter shelves = (ConsoleHomeAdapter) list.getAdapter();
            assertEquals(null, shelves.positionOfKey("host:tower"));
            View pc = home.findViewById(R.id.home_pc);
            assertTrue(pc.isShown() && pc.isFocusable());
            assertTrue(pc.performClick());
            com.limelight.ui.ActionSheet menu = HomeShellCase.openSheet();
            assertNotNull(menu);
            java.util.List<String> labels = HostMenuFixture.titles(HomeShellCase.labels(menu));
            assertFalse(labels.contains(home.getString(R.string.console_filter_only_pc)));
            assertFalse(labels.contains(home.getString(R.string.console_filter_all_pcs)));
            for (int id : new int[] {R.string.library_open, R.string.files_menu,
                    R.string.pc_menu_settings, R.string.host_menu_manage}) {
                assertTrue(home.getString(id) + " in " + labels, labels.contains(home.getString(id)));
            }
            HostMenuFixture.open(menu, R.string.files_menu);
            assertNotNull(HostMenuFixture.button(menu, R.string.folders_title));
            menu.findViewById(R.id.action_sheet_back).performClick();
            assertEquals(labels, HostMenuFixture.titles(HomeShellCase.labels(menu)));
            HostMenuFixture.open(menu, R.string.host_menu_manage);
            for (int id : new int[] {R.string.host_menu_rename, R.string.host_administration_menu,
                    R.string.pcview_menu_unpair_pc, R.string.pcview_menu_delete_pc}) {
                assertNotNull(home.getString(id), HostMenuFixture.button(menu, id));
            }
            HomeShellCase.closeSheet(menu);
        }
    }

    @Test public void aPcFilterCanBeClearedEvenAfterTheOtherPcDisappears() throws Exception {
        try (ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible()) {
            Home home = controller.get();
            show(home, false, true);
            ConsoleSnapshot snapshot = ReflectionHelpers.getField(home, "shownSnapshot");
            HomeModel filtered = HomeModel.of(snapshot, Collections.singleton("tower"),
                    Collections.emptySet(), "tower");
            ReflectionHelpers.setField(home, "model", filtered);
            HomeHostFilter.set(home, "tower");
            HostCapsule capsule = ReflectionHelpers.getField(home, "capsule");
            capsule.show(filtered);
            assertTrue(home.findViewById(R.id.home_pc).performClick());
            com.limelight.ui.ActionSheet menu = HomeShellCase.openSheet();
            assertNotNull(menu);
            assertTrue(HostMenuFixture.button(menu, R.string.console_filter_all_pcs).performClick());
            assertNull(HomeHostFilter.chosen(home));
        }
    }

    @Test public void aMissingPictureKeepsOneTitleAndTheLiveControlsOnThePhone() throws Exception {
        try (ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible()) {
            Home home = controller.get();
            RecyclerView list = show(home, false, false, true);
            View page = list.getLayoutManager().findViewByPosition(0);
            assertFalse(page.findViewById(R.id.console_cover_frame).isShown());
            assertTrue(page.findViewById(R.id.hero_card_title).isShown());
            assertFalse(page.findViewById(R.id.continue_bookmark).isShown());
            TextView play = page.findViewById(R.id.hero_card_play);
            assertTrue(play.isShown() && play.isClickable());
            assertEquals(home.getString(R.string.library_play), play.getText().toString());
            capture(home, "home-phone-no-art");
            // A late cover replaces the fallback and restores the artwork without losing the action.
            page.findViewById(R.id.console_cover_text).setVisibility(View.GONE);
            settle(home);
            assertTrue(page.findViewById(R.id.console_cover_frame).isShown());
            assertTrue(play.isShown());
        }
    }

    @Test @Config(qualifiers = "w891dp-h411dp-land-night-xxhdpi")
    public void withoutArtTheTitleOccupiesTheLeftColumnOnHandheld() throws Exception {
        try (ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible()) {
            Home home = controller.get();
            RecyclerView list = show(home, false, false, true);
            View page = list.getLayoutManager().findViewByPosition(0);
            TextView text = page.findViewById(R.id.hero_cover_text);
            assertTrue(text.isShown());
            assertEquals(heroGame(list).title, text.getText().toString());
            assertFalse(page.findViewById(R.id.hero_title).isShown());
            assertTrue(page.findViewById(R.id.hero_play).isShown());
            capture(home, "home-handheld-no-art");
        }
    }

    @Test
    public void landscapeCropPreservesAspectAndBiasesOnlyTallArtTowardItsLowerHalf() {
        assertEquals("the art is already wide", 0f, ResumeImageView.cropShift(320, 140, 800, 300), 0f);
        assertEquals("63 percent of the overflow, relative to center crop", -52f,
                ResumeImageView.cropShift(360, 140, 300, 450), 0f);
        assertEquals(0f, ResumeImageView.cropShift(300, 140, 0, 0), 0f);
        assertEquals("matching aspect", 0f, ResumeImageView.cropShift(320, 180, 640, 360), 0f);
    }

    @Test
    public void aBannerOnAnotherCardLeavesTheCurrentCoverAndItsControlsTogether() throws Exception {
        ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible();
        try {
            Home home = controller.get();
            RecyclerView list = show(home, true);
            View item = list.getLayoutManager().findViewByPosition(0);
            View cover = item.findViewById(R.id.console_cover);
            assertTrue(cover.isShown());
            assertTrue(cover.getHeight() > 0 && cover.getHeight() < cover.getWidth());
            int start = topOf(cover);
            assertTrue(start + cover.getHeight() <= topOf(item.findViewById(R.id.hero_card_play)));
            // The compact layout may fit on the screen. Give this test a shorter viewport for scrolling.
            list.measure(View.MeasureSpec.makeMeasureSpec(list.getWidth(), View.MeasureSpec.EXACTLY),
                    View.MeasureSpec.makeMeasureSpec(list.getHeight() / 2, View.MeasureSpec.EXACTLY));
            list.layout(list.getLeft(), list.getTop(), list.getRight(), list.getTop() + list.getMeasuredHeight());
            start = topOf(cover);
            int action = topOf(item.findViewById(R.id.hero_card_play));
            list.scrollBy(0, 120);
            assertEquals(start - 120, topOf(cover));
            assertEquals(action - 120, topOf(item.findViewById(R.id.hero_card_play)));
        } finally {
            controller.pause().stop().destroy();
        }
    }

    @Test
    public void aPhoneWithOnlyPortraitCoversStartsWithTheGames() throws Exception {
        ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible();
        try {
            Home home = controller.get();
            RecyclerView list = show(home);
            View item = list.getLayoutManager().findViewByPosition(0);
            assertNotNull("the hero is the list's first item", item);
            Object game = item.getTag(HomeHeroStage.GAME);
            assertTrue("it says whose art the stage shows", game instanceof HomeModel.GameCard);
            assertTheHeroAndHalfAShelfFit(home, list, true);

            RecyclerView cards = item.findViewById(R.id.shelf_cards);
            View firstCard = cards.getChildAt(0);
            assertTrue(firstCard.findViewById(R.id.console_cover_frame).isActivated());
            assertEquals(((HomeModel.GameCard) game).title,
                    ((TextView) firstCard.findViewById(R.id.hero_card_title)).getText().toString());
            assertTrue(((TextView) firstCard.findViewById(R.id.console_subtitle)).length() > 0);
            int minimum = Math.round(48 * home.getResources().getDisplayMetrics().density);
            for (int id : new int[]{R.id.hero_card_play, R.id.hero_card_more}) {
                View action = firstCard.findViewById(id);
                assertTrue(action.isShown() && action.isClickable());
                assertTrue(action.getWidth() >= minimum && action.getHeight() >= minimum);
            }

            assertEquals("phone binds artwork in the card", null, stage(home));
            assertEquals(0, topOf(home.findViewById(R.id.home_backdrop)));
            ImageView image = firstCard.findViewById(R.id.console_cover);
            assertTrue(image.isShown());
            assertNotNull(image.getDrawable());
            assertTrue(image.getWidth() > image.getHeight());
            list.setVisibility(View.INVISIBLE);
            settle(home);
            assertFalse(image.isShown());
            list.setVisibility(View.VISIBLE);
            list.scrollToPosition(0);
            settle(home);
            assertTrue(image.isShown());

            assertNoSharpStageForPortraitCover(home, ((HomeModel.GameCard) game).title);
            capture(home, "home-phone-night");
        } finally {
            controller.pause().stop().destroy();
        }
    }

    @Test
    public void savedHeroChecksOnlyItsPcAndKeepsDetailsInTheMenuAndThePcInTheFooter() throws Exception {
        try (ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible()) {
            Home home = controller.get();
            RecyclerView list = show(home);
            HostFeed feed = ReflectionHelpers.getField(home, "feed");
            ComputerDetails pc = nativeHost("tower", "Tower", false);
            pc.macAddress = "aa:bb:cc:dd:ee:ff";
            feed.update(pc);
            ConsoleSnapshot snapshot = ReflectionHelpers.getField(home, "shownSnapshot");
            HomeModel offline = HomeModel.of(snapshot, Collections.emptySet());
            ReflectionHelpers.setField(home, "model", offline);
            ReflectionHelpers.setField(home, "repository", rig.repository);
            HostCapsule capsule = ReflectionHelpers.getField(home, "capsule");
            capsule.show(offline);
            ConsoleHomeAdapter shelves = ReflectionHelpers.getField(home, "shelves");
            shelves.submit(offline);
            settle(home);
            assertNull(shelves.positionOfKey("host:tower"));
            assertTrue(home.findViewById(R.id.home_pc).isShown());
            assertTrue(home.findViewById(R.id.home_pc).isClickable());
            RecyclerView cards = list.getLayoutManager().findViewByPosition(0).findViewById(R.id.shelf_cards);
            ShelfAdapter.CardHolder card = (ShelfAdapter.CardHolder) cards.findViewHolderForAdapterPosition(0);
            assertEquals(home.getString(R.string.files_refresh), card.heroPlay.getText().toString());
            card.heroPlay.performClick();
            card.heroPlay.performClick();
            HomeShellCase.await(() -> !feed.rechecking());
            assertEquals(Collections.singletonList("tower"), home.polls);
            assertTrue(home.launches.isEmpty());
            assertNull(shadowOf(home).getNextStartedActivity());
            card.heroMore.performClick();
            androidx.appcompat.app.AlertDialog menu =
                    (androidx.appcompat.app.AlertDialog) org.robolectric.shadows.ShadowDialog.getLatestDialog();
            android.widget.ListView actions = menu.getListView();
            assertEquals(home.getString(R.string.title_details), actions.getItemAtPosition(0).toString());
            actions.performItemClick(null, 0, actions.getItemIdAtPosition(0));
            Intent details = shadowOf(home).getNextStartedActivity();
            assertEquals("tower", details.getStringExtra(GameDetailActivity.EXTRA_HOST_UUID));
            assertFalse(details.getBooleanExtra(GameDetailActivity.EXTRA_OPEN_PLAY, false));
        }
    }

    @Test
    public void anOfflinePcReplacesStaleResumeWithACheckAndRebindingRestoresPlay() throws Exception {
        ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible();
        try {
            Home home = controller.get();
            RecyclerView list = show(home);
            HomeModel.GameCard game = heroGame(list);
            RecyclerView cards = list.getLayoutManager().findViewByPosition(0).findViewById(R.id.shelf_cards);
            ShelfAdapter.CardHolder card = (ShelfAdapter.CardHolder) cards.findViewHolderForAdapterPosition(0);
            HomeModel.GameCard recent = new HomeModel.GameCard(game.key, game.title, game.hostUuid, game.hostName, game.appId,
                    HomeModel.Badge.SUSPENDED, game.source, 1, false, false, game.hostUuids, System.currentTimeMillis() / 1000);
            ShelfAdapter.Item suspended = new ShelfAdapter.Item(recent.key, recent, null);
            card.bindGame(HomeHero.SHELF, suspended);
            assertEquals(home.getString(R.string.applist_menu_resume), card.heroPlay.getText().toString());
            assertTrue(card.subtitle.getText().toString().contains(game.hostName));
            assertFalse("a suspended game is not running", card.itemView.findViewById(R.id.continue_bookmark).isShown());
            HostFeed feed = ReflectionHelpers.getField(home, "feed");
            ComputerDetails host = feed.host(game.hostUuid);
            host.state = ComputerDetails.State.OFFLINE;
            card.bindGame(HomeHero.SHELF, suspended);
            assertEquals(home.getString(R.string.files_refresh), card.heroPlay.getText().toString());
            assertEquals(1f, card.itemView.getAlpha(), 0f);
            String where = home.getString(R.string.console_card_on_host, game.hostName);
            assertEquals(where + " · " + home.getString(R.string.console_host_offline), card.subtitle.getText().toString());
            assertEquals(View.GONE, card.badge.getVisibility());
            // A poll can finish while the user is pressing Check again.
            host.state = ComputerDetails.State.ONLINE;
            assertTrue(card.heroPlay.performClick());
            assertNull(shadowOf(home).getNextStartedActivity());
            assertTrue(home.launches.isEmpty());
            assertTrue(home.polls.isEmpty());
            assertTrue(card.itemView.performClick());
            Intent details = shadowOf(home).getNextStartedActivity();
            assertNotNull(details);
            assertEquals(GameDetailActivity.class.getName(), details.getComponent().getClassName());
            assertEquals(game.appId, details.getIntExtra(GameDetailActivity.EXTRA_APP_ID, -1));
            assertFalse(details.getBooleanExtra(GameDetailActivity.EXTRA_OPEN_PLAY, false));
            card.bindGame(HomeHero.SHELF, new ShelfAdapter.Item(game.key, game, null));
            assertEquals(home.getString(R.string.library_play), card.heroPlay.getText().toString());
            assertEquals(1f, card.itemView.getAlpha(), 0f);
        } finally {
            controller.pause().stop().destroy();
        }
    }

    @Test
    @Config(qualifiers = "de-w320dp-h640dp-port-night-xhdpi")
    public void aNarrowPhoneWithLargeTextKeepsBothActionsInsideTheCard() throws Exception {
        RuntimeEnvironment.setFontScale(1.5f);
        ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible();
        try {
            Home home = controller.get();
            RecyclerView list = show(home);
            RecyclerView cards = list.getLayoutManager().findViewByPosition(0).findViewById(R.id.shelf_cards);
            View first = cards.getChildAt(0);
            TextView play = first.findViewById(R.id.hero_card_play);
            View more = first.findViewById(R.id.hero_card_more);
            assertTrue(first.getRight() <= cards.getWidth());
            assertTrue(play.getRight() <= more.getLeft());
            assertTrue(topOf(play) + play.getHeight() <= topOf(first) + first.getHeight());
            assertTrue(topOf(more) + more.getHeight() <= topOf(first) + first.getHeight());
            assertTrue(play.getContentDescription().toString().contains(heroGame(list).title));
            assertEquals(0, play.getLayout().getEllipsisCount(0));
            ViewGroup tabs = home.findViewById(R.id.shell_bar_items);
            for (int i = 0; i < tabs.getChildCount(); i++) {
                View child = tabs.getChildAt(i);
                if (child instanceof TextView) assertTrue(((TextView) child).getLineCount() <= 1);
                if (child.isShown()) assertTrue(child.getWidth() > 0 && child.getRight() <= tabs.getWidth());
            }
            capture(home, "home-phone-large-text");
        } finally {
            controller.pause().stop().destroy();
            RuntimeEnvironment.setFontScale(1f);
        }
    }

    @Test
    @Config(qualifiers = "w412dp-h915dp-port-xhdpi")
    public void aPhoneByDay() throws Exception {
        ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible();
        try {
            Home home = controller.get();
            RecyclerView list = show(home);
            assertEquals(com.limelight.ui.AppTheme.Look.DAY, com.limelight.ui.AppTheme.look(home));
            assertEquals(null, stage(home));
            assertTrue(list.findViewById(R.id.console_cover).isShown());
            assertNoSharpStageForPortraitCover(home, heroGame(list).title);
            capture(home, "home-phone-day");
        } finally {
            controller.pause().stop().destroy();
        }
    }

    @Test
    @Config(qualifiers = "w360dp-h800dp-port-night-xhdpi")
    public void onAUsualPhoneTheHeroAndTheFirstShelfsUpperHalfStandAboveTheTabBar() throws Exception {
        ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible();
        try {
            Home home = controller.get();
            RecyclerView list = show(home);
            assertTheHeroAndHalfAShelfFit(home, list, true);
            View item = list.getLayoutManager().findViewByPosition(0);
            RecyclerView cards = item.findViewById(R.id.shelf_cards);
            assertEquals("one primary action at a time", cards.getWidth(), cards.getChildAt(0).getWidth());
            assertTrue("first game fits", cards.getChildAt(0).getRight() <= cards.getWidth());
            assertNoSharpStageForPortraitCover(home, heroGame(list).title);
            capture(home, "home-phone-360x800-night");
            cards.scrollBy(cards.getWidth(), 0);
            settle(home);
            View next = cards.getLayoutManager().findViewByPosition(1);
            assertNotNull(next);
            next.performClick();
            settle(home);
            assertTrue("tapping the next cover reveals its actions", next.getRight() <= cards.getWidth());
            assertTrue(next.findViewById(R.id.console_cover_frame).isActivated());
        } finally {
            controller.pause().stop().destroy();
        }
    }

    @Test
    @Config(qualifiers = "w360dp-h640dp-port-night-xhdpi")
    public void aSmallPhoneKeepsItsHeroInTheList() throws Exception {
        ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible();
        try {
            Home home = controller.get();
            RecyclerView list = show(home);
            View item = list.getLayoutManager().findViewByPosition(0);
            int room = list.getHeight() - list.getPaddingTop() - list.getPaddingBottom();
            assertTrue("hero fits cleanly within the list", item.getHeight() <= room);
            assertTheHeroAndHalfAShelfFit(home, list, false);
            assertNoSharpStageForPortraitCover(home, heroGame(list).title);
            capture(home, "home-small-phone-night");
        } finally {
            controller.pause().stop().destroy();
        }
    }

    @Test
    @Config(qualifiers = "w891dp-h411dp-land-night-xxhdpi")
    public void onAHandheldLandscapeArtAndThePrimaryActionShareOneRow() throws Exception {
        ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible();
        try {
            Home home = controller.get();
            RecyclerView list = show(home);
            View item = list.getLayoutManager().findViewByPosition(0);
            assertNotNull(item);
            assertTrue(item.getTag(HomeHeroStage.GAME) instanceof HomeModel.GameCard);
            assertNotNull("the handheld's hero has the line too", item.findViewById(R.id.hero_line));
            assertEquals(null, stage(home));
            View play = item.findViewById(R.id.hero_play);
            ImageView art = item.findViewById(R.id.hero_cover_image);
            assertTrue(art.getWidth() > art.getHeight());
            int[] artAt = new int[2], playAt = new int[2];
            art.getLocationInWindow(artAt);
            play.getLocationInWindow(playAt);
            assertTrue(artAt[0] + art.getWidth() <= playAt[0]);
            assertTrue(artAt[1] < playAt[1] + play.getHeight() && playAt[1] < artAt[1] + art.getHeight());
            assertEquals(View.VISIBLE, art.getVisibility());
            assertNotNull("the hero's cover shows the game's art", art.getDrawable());
            assertEquals("and no tile of a game without art", View.GONE, item.findViewById(R.id.hero_cover_text).getVisibility());
            ViewGroup shelf = list.getLayoutManager().findViewByPosition(1).findViewById(R.id.shelf_cards);
            ImageView shelfArt = shelf.getChildAt(0).findViewById(R.id.console_cover);
            assertNotNull("a shelf's cover shows its game's art too", shelfArt.getDrawable());
            assertNoSharpStageForPortraitCover(home, heroGame(list).title);
            capture(home, "home-handheld-night");
        } finally {
            controller.pause().stop().destroy();
        }
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television-night-xhdpi")
    public void tvHomeUsesTheGamesSteamGridHeroAndIgnoresLateArtAfterFocusMoves() throws Exception {
        ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible();
        GameInfo previous = ReflectionHelpers.getStaticField(GameInfo.class, "instance");
        try {
            Home home = controller.get();
            show(home);
            ConsoleSnapshot snapshot = ReflectionHelpers.getField(home, "shownSnapshot");
            HomeModel model = HomeModel.of(snapshot, Collections.singleton("tower"));
            HomeModel.GameCard first = model.library.get(0);
            HomeModel.GameCard other = model.library.get(1);
            // Give the first game a separate SteamGridDB hero, as if its game page had just opened.
            GameInfo.Game game = GameInfo.Game.of(CoverLoaders.appOf(first.title, first.appId, first.source));
            String key = GameInfoModel.clean(game.name, game.gameId, game.storeSource, game.storeId).key;
            String url = "https://example.invalid/hero.png";
            File dir = temporary.newFolder();
            GameInfo info = new GameInfo(dir, request -> {
                throw new AssertionError("a cached hero needs no network");
            }, () -> GameInfo.keys(home), true);
            ReflectionHelpers.setStaticField(GameInfo.class, "instance", info);
            File image = new File(new File(dir, "img"), GameInfoModel.files(key + "-hero", url)[1]);
            Files.createDirectories(image.getParentFile().toPath());
            try (FileOutputStream stream = new FileOutputStream(image)) {
                assertTrue(Bitmap.createBitmap(640, 300, Bitmap.Config.ARGB_8888).compress(Bitmap.CompressFormat.PNG, 100, stream));
            }
            Files.write(new File(dir, GameInfoModel.files(key, null)[0]).toPath(),
                    new org.json.JSONObject().put("hero", url).toString().getBytes(StandardCharsets.UTF_8));
            GameInfo.keyPrefs(home).edit().putString(GameInfo.KEY_STEAMGRIDDB, "test").commit();
            assertEquals(image, GameInfo.get(home).cachedHero(game));
            ArrayList<Runnable> queued = new ArrayList<>();
            covers.heroArt().setTestHooks(queued::add, null);
            HomeAmbience ambience = ReflectionHelpers.getField(home, "ambience");
            ShelfAdapter.Item item = new ShelfAdapter.Item(first.key, first, null);
            ambience.refresh(item);
            assertTrue("focus must settle before fetching", queued.isEmpty());
            settle(home);
            assertEquals("Home requests wide art even with a portrait cover", 1, queued.size());
            assertEquals(first.key, ambience.current());
            ambience.refresh(new ShelfAdapter.Item(other.key, other, null));
            queued.remove(0).run();
            HostFeed feed = ReflectionHelpers.getField(home, "feed");
            assertNotNull("wide hero decoded", covers.heroArt().peek(feed.host(first.hostUuid),
                    CoverLoaders.appOf(first.title, first.appId, first.source), first.source));
            assertFalse("a late arrival cannot paint the next game", stage(home).hasArt());
            ambience.refresh(item);
            settle(home);
            assertTrue("returning to the same cover picks up the cached wide hero", stage(home).hasArt());
            ambience.clear();
            assertFalse("empty shelves clear the hero", stage(home).hasArt());
        } finally {
            ReflectionHelpers.setStaticField(GameInfo.class, "instance", previous);
            controller.pause().stop().destroy();
        }
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television-night-xhdpi")
    public void onATvTheArtIsTheFocusedCardsAndTheNightsWhateverTheTheme() throws Exception {
        ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible();
        try {
            Home home = controller.get();
            RecyclerView list = show(home);
            HeroStageView stage = stage(home);
            assertEquals("a TV's art is the focused card's, wherever the list is", View.VISIBLE, stage.getVisibility());

            // A key was used: the first card takes focus, and the hero says its name.
            Object root = ReflectionHelpers.callInstanceMethod(home.getWindow().getDecorView(), "getViewRootImpl");
            ReflectionHelpers.callInstanceMethod(root, "ensureTouchMode", ReflectionHelpers.ClassParameter.from(boolean.class, false));
            ViewGroup row = (ViewGroup) list.getChildAt(0);
            RecyclerView cards = row.findViewById(R.id.shelf_cards);
            assertNotNull("a shelf of cards", cards);
            assertTrue(cards.getChildAt(0).requestFocus());
            settle(home);
            TextView title = home.findViewById(R.id.home_hero_title);
            assertTrue("the hero names the card", title.getText().length() > 0);
            assertFalse("the TV's hero is written in the light label colours: its art is the night's", stage.isDay());

            // The row's first cover lifts symmetrically about its middle (#267) so its focus ring clears both its
            // neighbor and the screen's overscan edge.
            View first = cards.getChildAt(0);
            View second = cards.getChildAt(1);
            assertEquals("card lifts from middle (#267)", first.getWidth() / 2f, first.getPivotX(), 0.5f);
            if (first.getScaleX() > 1f && second != null) {
                View frame0 = first.findViewById(R.id.console_cover_frame);
                View frame1 = second.findViewById(R.id.console_cover_frame);
                float outset = home.getResources().getDimension(R.dimen.glass_ring_gap)
                        + home.getResources().getDimension(R.dimen.glass_ring_width);
                float ringRight = first.getLeft() + first.getPivotX()
                        + (frame0.getRight() + outset - first.getPivotX()) * first.getScaleX();
                assertTrue("focused cover ring (" + ringRight + ") clears card 1 (" + (second.getLeft() + frame1.getLeft()) + ")",
                        ringRight < second.getLeft() + frame1.getLeft());
            }

            assertNoSharpStageForPortraitCover(home, title.getText().toString());
            capture(home, "home-tv-night");
        } finally {
            controller.pause().stop().destroy();
        }
    }

    @Test
    public void disablingHomeArtworkHidesPhoneHeroBannerAndKeepsTileCoversAndGamePageStage() throws Exception {
        PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication())
                .edit().putBoolean(com.limelight.ui.AppTheme.HOME_ARTWORK, false).commit();
        ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible();
        try {
            Home home = controller.get();
            assertFalse("overall contrast is unchanged", com.limelight.ui.AppTheme.isHighContrast(home));
            RecyclerView list = show(home, true);
            View item = list.getLayoutManager().findViewByPosition(0);
            assertEquals("artwork off uses a compact cover", null, item.findViewById(R.id.continue_wide_art));
            assertEquals(null, stage(home));
            ImageView cover = item.findViewById(R.id.console_cover);
            assertTrue(cover.isShown() && cover.getWidth() < cover.getHeight());
            assertNotNull(cover.getDrawable());

            ViewGroup shelf = list.getLayoutManager().findViewByPosition(1).findViewById(R.id.shelf_cards);
            ImageView shelfArt = shelf.getChildAt(0).findViewById(R.id.console_cover);
            assertNotNull("tile covers on shelves stay visible", shelfArt.getDrawable());

            // A standalone HeroStageView (as on Game Detail) is unaffected by Home artwork being off.
            HeroStageView gamePageStage = new HeroStageView(home);
            gamePageStage.setWorker(Runnable::run);
            Bitmap wide = Bitmap.createBitmap(640, 360, Bitmap.Config.ARGB_8888);
            gamePageStage.show(wide, false);
            assertTrue("Game Detail stage keeps showing hero art", gamePageStage.hasArt());
        } finally {
            controller.pause().stop().destroy();
        }
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television-night-xhdpi")
    public void disablingHomeArtworkHidesTvWallpaperWithoutHidingHeroTextOrCovers() throws Exception {
        PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication())
                .edit().putBoolean(com.limelight.ui.AppTheme.HOME_ARTWORK, false).commit();
        ActivityController<Home> controller = Robolectric.buildActivity(Home.class).setup().visible();
        try {
            Home home = controller.get();
            assertFalse("overall contrast is unchanged", com.limelight.ui.AppTheme.isHighContrast(home));
            RecyclerView list = show(home, true);
            ArrayList<Runnable> queued = new ArrayList<>();
            covers.heroArt().setTestHooks(queued::add, null);

            Object root = ReflectionHelpers.callInstanceMethod(home.getWindow().getDecorView(), "getViewRootImpl");
            ReflectionHelpers.callInstanceMethod(root, "ensureTouchMode", ReflectionHelpers.ClassParameter.from(boolean.class, false));
            ViewGroup row = (ViewGroup) list.getChildAt(0);
            RecyclerView cards = row.findViewById(R.id.shelf_cards);
            assertTrue(cards.getChildAt(0).requestFocus());
            settle(home);

            HeroStageView homeStage = stage(home);
            assertEquals(View.INVISIBLE, homeStage.getVisibility());
            assertFalse("TV Home suppresses hero stage art", homeStage.hasArt());
            assertTrue("TV Home skips hero artwork fetches when disabled", queued.isEmpty());
            TextView title = home.findViewById(R.id.home_hero_title);
            assertTrue("TV hero text still names the focused game", title.getText().length() > 0);
            ImageView tileCover = cards.getChildAt(0).findViewById(R.id.console_cover);
            assertNotNull("TV tile covers stay visible", tileCover.getDrawable());
        } finally {
            controller.pause().stop().destroy();
        }
    }
}
