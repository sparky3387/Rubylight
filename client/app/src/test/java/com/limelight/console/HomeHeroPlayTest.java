package com.limelight.console;

import static com.limelight.nativeapi.NativeApiFixtures.game;
import static com.limelight.nativeapi.NativeApiFixtures.library;
import static com.limelight.nativeapi.NativeApiFixtures.nativeHost;
import static com.limelight.nativeapi.NativeApiFixtures.ok;
import static com.limelight.nativeapi.NativeApiFixtures.session;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;
import static org.robolectric.Shadows.shadowOf;

import android.app.Application;
import android.content.DialogInterface;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.Looper;

import androidx.appcompat.app.AlertDialog;

import com.limelight.PcViewLifecycleTest;
import com.limelight.R;
import com.limelight.computers.ComputerManagerListener;
import com.limelight.computers.ComputerManagerService;
import com.limelight.nativeapi.ConsoleSnapshot;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.http.NvApp;

import org.junit.After;
import org.junit.Before;
import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowDialog;
import org.robolectric.util.ReflectionHelpers;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/** The hero's Play never closes a game unasked: it goes by what the game's page goes by. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class, shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class HomeHeroPlayTest {
    public static class Home extends ConsoleHomeActivity {
        final List<String> played = new ArrayList<>();
        final List<String> ended = new ArrayList<>();
        ComputerDetails endedOn;
        java.util.function.Consumer<Boolean> closing;

        /** The real check would ask GitHub. */
        @Override protected void checkForUpdates() { }

        @Override protected void play(NvApp app, ComputerDetails computer, String source) {
            played.add(app.getAppName());
        }

        @Override protected void end(NvApp app, ComputerDetails computer, Runnable onComplete) {
            ended.add(app.getAppName());
            endedOn = computer;
        }

        @Override protected void close(NvApp app, ComputerDetails computer, java.util.function.Consumer<Boolean> done) {
            closing = done;
        }

        @Override public boolean bindService(Intent intent, ServiceConnection connection, int flags) {
            return false;
        }
    }

    @Rule public TemporaryFolder temporary = new TemporaryFolder();

    private ConsoleRig rig;
    private Home home;
    /** A PC without HOST_CONFIRMS_REPLACEMENT: nothing but this client would ask. */
    private ComputerDetails tower;

    @Before
    public void setUp() throws Exception {
        rig = new ConsoleRig(temporary.newFolder());
        home = Robolectric.buildActivity(Home.class).setup().get();
        tower = nativeHost("tower", "Tower", true);
        tower.caps = HostCapabilities.UNKNOWN;
        HostFeed feed = ReflectionHelpers.getField(home, "feed");
        ReflectionHelpers.setField(feed, "binder", new ComputerManagerService().new ComputerManagerBinder() {
            @Override public boolean isPersistent() { return false; }
            @Override public void startPolling(ComputerManagerListener listener) { }
            @Override public void stopPolling() { }
            @Override public void invalidateStateForComputer(String uuid) { }
            @Override public String getUniqueId() { return null; }
            @Override public void waitForPollingStopped() { }
        });
        feed.update(tower);
    }

    @After
    public void tearDown() {
        rig.close();
    }

    private void read(String zeldaFields, boolean portalRuns) throws Exception {
        String zelda = game("t-zelda", 12, "Zelda", null, false);
        zelda = zelda.substring(0, zelda.length() - 1) + zeldaFields + "}";
        rig.transport.reply("tower", "library", ok(library("t1", game("t-portal", 11, "Portal", "steam:400", portalRuns), zelda)));
        rig.transport.reply("tower", "session", ok(portalRuns ? session("streaming", "you",
                "{\"install_id\":\"t-portal\",\"app_id\":11,\"title\":\"Portal\"}", "[]") : NativeApiFixtures.IDLE));
        ConsoleSnapshot snapshot = rig.repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
        ReflectionHelpers.setField(home, "shownSnapshot", snapshot);
    }

    private void pressPlayOnZelda() {
        HomeModel.GameCard zelda = new HomeModel.GameCard("k:zelda", "Zelda", "tower", "Tower", 12, HomeModel.Badge.NONE, null, 1,
                false, false, Collections.singletonList("tower"), null);
        ReflectionHelpers.callInstanceMethod(home, "playHero",
                ReflectionHelpers.ClassParameter.from(HomeModel.GameCard.class, zelda));
        shadowOf(Looper.getMainLooper()).idle();
    }

    private static AlertDialog prompt() {
        android.app.Dialog dialog = ShadowDialog.getLatestDialog();
        return dialog instanceof AlertDialog && dialog.isShowing() ? (AlertDialog) dialog : null;
    }

    @Test
    public void withNothingElseRunningPlayStartsAtOnce() throws Exception {
        read("", false);
        pressPlayOnZelda();
        assertEquals(Collections.singletonList("Zelda"), home.played);
        assertNull(prompt());
    }

    @Test
    public void anotherGameRunningAsksFirstAndNamesIt() throws Exception {
        read("", true);
        pressPlayOnZelda();
        assertTrue("nothing starts before the answer", home.played.isEmpty());
        AlertDialog dialog = prompt();
        assertNotNull("the prompt the game's page shows", dialog);
        assertEquals("Close Portal and start Zelda", dialog.getButton(DialogInterface.BUTTON_POSITIVE).getText().toString());
        assertEquals("Resume Portal", dialog.getButton(DialogInterface.BUTTON_NEUTRAL).getText().toString());
    }

    @Test
    public void whatThePcReportsRunningAsksEvenWhenHomesReadIsOlder() throws Exception {
        read("", false);
        tower.runningGameId = 11;
        pressPlayOnZelda();
        assertTrue(home.played.isEmpty());
        assertNotNull(prompt());
    }

    @Test
    public void closeAndStartStartsTheGameOnceTheOldOneIsGone() throws Exception {
        read("", true);
        pressPlayOnZelda();
        tower.runningGameId = 0;
        tower.runningGameUuid = null;
        prompt().getButton(DialogInterface.BUTTON_POSITIVE).performClick();
        shadowOf(Looper.getMainLooper()).idle();
        assertEquals(Collections.singletonList("Zelda"), home.played);
    }

    @Test
    public void quitDoesNotFollowTheHostToAnotherGame() throws Exception {
        read("", true);
        tower.runningGameId = 11;
        ConsoleSnapshot snapshot = ReflectionHelpers.getField(home, "shownSnapshot");
        HomeModel.GameCard card = HomeModel.of(snapshot, Collections.singleton("tower")).continuePlaying.get(0);
        ReflectionHelpers.<HomeGameActions>getField(home, "gameActions").quitHero(card);
        ComputerDetails updated = new ComputerDetails(tower);
        updated.runningGameId = 12;
        ReflectionHelpers.<HostFeed>getField(home, "feed").update(updated);
        prompt().getButton(DialogInterface.BUTTON_POSITIVE).performClick();
        shadowOf(Looper.getMainLooper()).idle();
        assertTrue(home.ended.isEmpty());
    }

    @Test
    public void quitFromAnOpenCardMenuDoesNotFollowAReusedGameNumber() throws Exception {
        read("", true);
        tower.runningGameId = 11;
        tower.runningGameUuid = "first";
        ConsoleSnapshot snapshot = ReflectionHelpers.getField(home, "shownSnapshot");
        HomeModel model = HomeModel.of(snapshot, Collections.singleton("tower"));
        ReflectionHelpers.setField(home, "model", model);
        ReflectionHelpers.setField(home, "repository", rig.repository);
        home.askFavourite(model.continuePlaying.get(0));
        android.widget.ListView actions = prompt().getListView();
        assertEquals(home.getString(R.string.applist_menu_quit), actions.getAdapter().getItem(0).toString());

        tower.runningGameUuid = "second";
        actions.performItemClick(null, 0, 0);
        shadowOf(Looper.getMainLooper()).idle();
        prompt().getButton(DialogInterface.BUTTON_POSITIVE).performClick();
        shadowOf(Looper.getMainLooper()).idle();
        assertTrue(home.ended.isEmpty());
    }

    @Test
    public void aRefreshThatOnlyMovesThePcStillQuitsTheSameGame() throws Exception {
        read("", true);
        tower.runningGameId = 11;
        ConsoleSnapshot snapshot = ReflectionHelpers.getField(home, "shownSnapshot");
        HomeModel.GameCard card = HomeModel.of(snapshot, Collections.singleton("tower")).continuePlaying.get(0);
        ReflectionHelpers.<HomeGameActions>getField(home, "gameActions").quitHero(card);
        ComputerDetails updated = new ComputerDetails(tower);
        updated.activeAddress = new ComputerDetails.AddressTuple("127.0.0.1", 1);
        ReflectionHelpers.<HostFeed>getField(home, "feed").update(updated);
        prompt().getButton(DialogInterface.BUTTON_POSITIVE).performClick();
        shadowOf(Looper.getMainLooper()).idle();
        assertEquals(Collections.singletonList("Portal"), home.ended);
        assertEquals(updated.activeAddress, home.endedOn.activeAddress);
    }

    @Test
    public void resumeInHomePcOptionsCannotRestartTheGameAfterItEnded() throws Exception {
        read("", true);
        tower.runningGameId = 11;
        ConsoleSnapshot snapshot = ReflectionHelpers.getField(home, "shownSnapshot");
        HomeModel model = HomeModel.of(snapshot, Collections.singleton("tower"));
        ReflectionHelpers.setField(home, "model", model);
        ReflectionHelpers.<HostCapsule>getField(home, "capsule").showOptions(model.hosts.get(0));
        android.app.Dialog sheet = ShadowDialog.getLatestDialog();
        ComputerDetails updated = new ComputerDetails(tower);
        updated.runningGameId = 0;
        ReflectionHelpers.<HostFeed>getField(home, "feed").update(updated);
        ArrayList<android.view.View> buttons = new ArrayList<>();
        sheet.findViewById(android.R.id.content).findViewsWithText(buttons,
                home.getString(R.string.pc_menu_resume_game, "Portal"), android.view.View.FIND_VIEWS_WITH_TEXT);
        assertEquals(1, buttons.size());
        assertTrue(buttons.get(0).performClick());
        shadowOf(Looper.getMainLooper()).idle();
        assertNull(shadowOf(home).getNextStartedActivity());
    }

    @Test
    public void replacementRequiresTheOriginalGameAndTheCurrentGrant() throws Exception {
        read("", true);
        tower.runningGameId = 11;
        pressPlayOnZelda();
        tower.permission = ComputerDetails.PERMISSION_VIEW;
        prompt().getButton(DialogInterface.BUTTON_POSITIVE).performClick();
        shadowOf(Looper.getMainLooper()).idle();
        assertTrue(home.played.isEmpty());

        tower.permission = -1;
        pressPlayOnZelda();
        read(",\"launchable\":false", true);
        prompt().getButton(DialogInterface.BUTTON_POSITIVE).performClick();
        shadowOf(Looper.getMainLooper()).idle();
        assertTrue(home.played.isEmpty());
    }

    @Test
    public void anotherGameStartedWhileClosingCannotBeReplaced() throws Exception {
        read("", true);
        tower.caps = com.limelight.nvstream.http.TestHosts.caps("<root status_code=\"200\">"
                + "<PairStatus>1</PairStatus><NativeApiVersion>1</NativeApiVersion></root>");
        tower.runningGameId = 11;
        pressPlayOnZelda();
        prompt().getButton(DialogInterface.BUTTON_POSITIVE).performClick();
        shadowOf(Looper.getMainLooper()).idle();
        assertNotNull(home.closing);
        tower.runningGameId = 99;
        home.closing.accept(true);
        shadowOf(Looper.getMainLooper()).idle();
        assertTrue(home.played.isEmpty());
    }

    @Test
    public void aGameThePcCannotStartOpensItsPageWhichSaysWhy() throws Exception {
        read(",\"launchable\":false", false);
        pressPlayOnZelda();
        assertTrue(home.played.isEmpty());
        assertNull(prompt());
        Intent page = shadowOf(home).getNextStartedActivity();
        assertNotNull("the game's page opens", page);
        assertTrue(page.getComponent().getClassName(),
                GameDetailActivity.class.isAssignableFrom(Class.forName(page.getComponent().getClassName())));
        assertEquals(12, page.getIntExtra(GameDetailActivity.EXTRA_APP_ID, 0));
        assertEquals("tower", page.getStringExtra(GameDetailActivity.EXTRA_HOST_UUID));
    }
}
