package com.limelight.console;

import static com.limelight.nativeapi.NativeApiFixtures.game;
import static com.limelight.nativeapi.NativeApiFixtures.library;
import static com.limelight.nativeapi.NativeApiFixtures.nativeHost;
import static com.limelight.nativeapi.NativeApiFixtures.ok;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;
import static org.robolectric.Shadows.shadowOf;

import android.app.Application;
import android.app.Dialog;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.view.KeyEvent;
import android.widget.TextView;

import androidx.appcompat.app.AlertDialog;

import com.limelight.Game;
import com.limelight.PcViewLifecycleTest;
import com.limelight.R;
import com.limelight.nativeapi.ConsoleRepository;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.utils.LaunchSource;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowDialog;
import org.robolectric.shadows.ShadowSystemClock;
import org.robolectric.util.ReflectionHelpers;

import java.time.Duration;
import java.util.Arrays;
import java.util.Collections;

/** The automatic start on a game's page: the countdown, its ways out, and what each ending leaves the guard as. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 28, application = Application.class, shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class GameDetailOpenPlayTest extends GameDetailOpenPlayCase {

    @Test
    public void theCountdownNamesTheGameAndThePcWithCancelFocused() throws Exception {
        open(true, null, null);
        AlertDialog dialog = shown();
        assertEquals("Starting on Tower in 3", ((TextView) dialog.findViewById(android.R.id.message)).getText().toString());
        assertTrue("Cancel takes the first press", dialog.getButton(AlertDialog.BUTTON_NEGATIVE).isFocused());
        assertTrue("also straight after a touch", dialog.getButton(AlertDialog.BUTTON_NEGATIVE).isFocusableInTouchMode());
        loaded();
        pass(ReflectionHelpers.<Long>getField(screen, "countdownEnd") - SystemClock.elapsedRealtime() - 1500);
        assertEquals("Starting on Tower in 2", ((TextView) dialog.findViewById(android.R.id.message)).getText().toString());
    }

    @Test
    public void cancelClosesThePageAndStartsNothingWithTheGuardUntouched() throws Exception {
        open(true, null, null);
        shown().getButton(AlertDialog.BUTTON_NEGATIVE).performClick();
        pass(100);
        assertTrue(screen.isFinishing());
        pass(5000);
        assertTrue(GameDetailWakeTest.Detail.played.isEmpty());
        assertFalse(OpenPlay.armed(context));
    }

    @Test
    public void backAndBAndEscapeCancelToo() throws Exception {
        for (int key : new int[] {KeyEvent.KEYCODE_BACK, KeyEvent.KEYCODE_BUTTON_B, KeyEvent.KEYCODE_ESCAPE}) {
            ShadowDialog.reset();
            open(true, null, null);
            AlertDialog dialog = shown();
            dialog.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, key));
            dialog.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, key));
            pass(100);
            assertTrue("key " + key, screen.isFinishing());
            assertFalse("key " + key, dialog.isShowing());
        }
        pass(5000);
        assertTrue(GameDetailWakeTest.Detail.played.isEmpty());
    }

    @Test
    public void anOnlinePcStartsTheGameWithTheGuardArmedUntilTheStreamClearsIt() throws Exception {
        open(true, null, null);
        assertEquals("Starting on Tower in 3", ((TextView) shown().findViewById(android.R.id.message)).getText().toString());
        loaded();
        long end = ReflectionHelpers.<Long>getField(screen, "countdownEnd");
        pass(end - SystemClock.elapsedRealtime() - 1);
        // This page's own starts: the shared list also takes a late start of a page an earlier test left.
        assertTrue("not before the countdown ends", screen.plays.isEmpty());
        assertFalse(OpenPlay.armed(context));
        pass(101);
        assertTrue(OpenPlay.armed(context));
        await(() -> !screen.plays.isEmpty());
        assertEquals("Portal", screen.plays.get(0));
        assertEquals("once", 1, screen.plays.size());
        assertTrue(OpenPlay.armed(context));
    }

    @Test
    public void aBusyMainThreadDoesNotPushTheCountdownsEndPastItsTime() throws Exception {
        open(true, null, null);
        loaded();
        long end = ReflectionHelpers.<Long>getField(screen, "countdownEnd");
        // The main thread busy for a while, as a slow frame or a pause of the collector: every tick after it runs later.
        // The span is chosen so that ticks re-posted 100 ms after a late one would pass the end by 50 ms, whatever the
        // phase of the ticks is by now.
        final long busy = 100 + Math.floorMod(end - SystemClock.elapsedRealtime() - 50, 100);
        new Handler(Looper.getMainLooper()).post(() -> ShadowSystemClock.advanceBy(Duration.ofMillis(busy)));
        pass(end - SystemClock.elapsedRealtime() - 1);
        assertFalse("not before the end", OpenPlay.armed(context));
        pass(1);
        assertTrue("at the end, not a tick after it", OpenPlay.armed(context));
    }

    /** The page as it ships: {@code play} itself runs, up to the stream's intent. */
    public static class RealPlay extends GameDetailActivity {
        @Override public boolean bindService(Intent intent, ServiceConnection connection, int flags) {
            return false;
        }

        @Override protected ConsoleRepository createRepository(String uniqueId) {
            return GameDetailWakeTest.Detail.repository;
        }
    }

    @Test
    public void theCountdownsEndStartsTheStreamAsAnAutomaticStartAndLeavesThePage() throws Exception {
        rig = new ConsoleRig(temporary.newFolder());
        rig.transport.reply("tower", "library", ok(library("r", game("t-portal", 11, "Portal", "steam:400", false))));
        rig.transport.reply("tower", "session", ok(NativeApiFixtures.IDLE));
        rig.repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
        GameDetailWakeTest.Detail.repository = rig.repository;
        Intent intent = new Intent(context, RealPlay.class)
                .putExtra(GameDetailActivity.EXTRA_HOST_UUID, "tower")
                .putExtra(GameDetailActivity.EXTRA_APP_ID, 11)
                .putExtra(GameDetailActivity.EXTRA_TITLE, "Portal")
                .putExtra(GameDetailActivity.EXTRA_HOST_NAME, "Tower")
                .putExtra(GameDetailActivity.EXTRA_OPEN_PLAY, true);
        RealPlay page = Robolectric.buildActivity(RealPlay.class, intent).setup().visible().get();
        HostFeed pageFeed = ReflectionHelpers.getField(page, "feed");
        ReflectionHelpers.setField(pageFeed, "binder", binder());
        pageFeed.update(nativeHost("tower", "Tower", true));
        pass(3100);
        await(() -> shadowOf(page).peekNextStartedActivity() != null);
        Intent stream = shadowOf(page).getNextStartedActivity();
        assertEquals(LaunchSource.OPEN_PLAY, LaunchSource.of(stream));
        assertTrue(OpenPlay.isAutoStart(stream));
        assertEquals("Portal", stream.getStringExtra(Game.EXTRA_APP_NAME));
        assertTrue("the stream's end lands on Home", page.isFinishing());
        assertEquals("the automatic part is over", "OFF", ReflectionHelpers.getField(page, "auto").toString());
        assertTrue("armed until the stream clears it", OpenPlay.armed(context));
        pass(5000);
        assertEquals("once", null, shadowOf(page).getNextStartedActivity());
    }

    @Test
    public void onlyAStreamThatLastedClearsTheGuard() {
        Handler handler = new Handler(Looper.getMainLooper());
        OpenPlay.arm(context);
        OpenPlay.settleAfter(context, handler);
        pass(9999);
        assertTrue("not yet", OpenPlay.armed(context));
        pass(2);
        assertFalse("it lasted", OpenPlay.armed(context));
        OpenPlay.arm(context);
        handler.removeCallbacks(OpenPlay.settleAfter(context, handler));
        pass(11000);
        assertTrue("it stopped first", OpenPlay.armed(context));
    }

    /** The countdown over with a game reported running on Tower, a host that does not ask itself, whose list fails. */
    private AlertDialog promptOverRunningGame(int runningId, String runningUuid) throws Exception {
        open(true, null, null);
        ComputerDetails tower = NativeApiFixtures.classicHost("tower", "Tower");
        tower.runningGameId = runningId;
        tower.runningGameUuid = runningUuid;
        feed.update(tower);
        Dialog countdown = shown();
        pass(3100);
        await(() -> ShadowDialog.getLatestDialog() != countdown && ShadowDialog.getLatestDialog().isShowing());
        return shown();
    }

    @Test
    public void anAutomaticStartNeverReplacesAGameTheModelMissed() throws Exception {
        AlertDialog prompt = promptOverRunningGame(99, null);
        assertEquals(context.getString(R.string.library_replace_message, "Portal"),
                ((TextView) prompt.findViewById(android.R.id.message)).getText().toString());
        pass(5000);
        readsDone();
        pass(1000);
        assertTrue("nothing starts without the player", GameDetailWakeTest.Detail.played.isEmpty());
        assertFalse("the player decides now", OpenPlay.armed(context));
        assertFalse(screen.isFinishing());
    }

    @Test
    public void thePlayersYesInThatPromptStartsTheGame() throws Exception {
        promptOverRunningGame(99, null).getButton(AlertDialog.BUTTON_POSITIVE).performClick();
        await(() -> !GameDetailWakeTest.Detail.played.isEmpty());
        assertEquals("Portal", GameDetailWakeTest.Detail.played.get(0));
    }

    @Test
    public void aGameOnlyItsUuidTellsApartIsAskedAboutToo() throws Exception {
        promptOverRunningGame(0, "uuid-of-another-game").getButton(AlertDialog.BUTTON_POSITIVE).performClick();
        await(() -> !GameDetailWakeTest.Detail.played.isEmpty());
        assertEquals("the game named is still what runs, so the start goes on", "Portal", GameDetailWakeTest.Detail.played.get(0));
    }

    @Test
    public void thisGameRunningThereIsNoReplacementSoItStartsWithoutAPrompt() throws Exception {
        open(true, null, null);
        rig.classicApps.put("tower", Collections.singletonList(new NvApp("Portal", 11, false)));
        ComputerDetails tower = NativeApiFixtures.classicHost("tower", "Tower");
        tower.runningGameId = 11;
        feed.update(tower);
        pass(3100);
        await(() -> !GameDetailWakeTest.Detail.played.isEmpty());
    }

    @Test
    public void aPromptOfTheModelsOwnNamesTheGame() throws Exception {
        open(true, null, null);
        rig.classicApps.put("tower", Arrays.asList(new NvApp("Portal", 11, false), new NvApp("Zelda", 22, false)));
        ComputerDetails tower = NativeApiFixtures.classicHost("tower", "Tower");
        tower.runningGameId = 22;
        feed.update(tower);
        Dialog countdown = shown();
        pass(3100);
        await(() -> ShadowDialog.getLatestDialog() != countdown && ShadowDialog.getLatestDialog().isShowing());
        assertEquals(context.getString(R.string.library_replace_message_running, "Zelda", "Portal"),
                ((TextView) shown().findViewById(android.R.id.message)).getText().toString());
        assertTrue(GameDetailWakeTest.Detail.played.isEmpty());
    }

    @Test
    public void aPollsRedrawOfWhatThePageHasIsNotEnoughToAct() throws Exception {
        open(true, null, null);
        loaded();
        // What a poll's reload does: the saved page again, without a read of the PC.
        ReflectionHelpers.setField(screen, "modelLive", false);
        int reads = rig.transport.calls.size();
        pass(3100);
        assertTrue("the countdown's end", OpenPlay.armed(context));
        await(() -> !GameDetailWakeTest.Detail.played.isEmpty());
        assertTrue("it read the PC before it started anything", rig.transport.calls.size() > reads);
    }

    @Test
    public void anOfflinePcIsWokenBeforeTheGame() throws Exception {
        open(false, "00:11:22:33:44:55", null);
        pass(3100);
        await(() -> !GameDetailWakeTest.Detail.woken.isEmpty());
        assertEquals("tower", GameDetailWakeTest.Detail.woken.get(0));
        assertTrue(GameDetailWakeTest.Detail.played.isEmpty());
    }

    @Test
    public void leavingThePageDuringTheWakeIsThePlayersChoice() throws Exception {
        open(false, "00:11:22:33:44:55", null);
        pass(3100);
        await(() -> !GameDetailWakeTest.Detail.woken.isEmpty());
        assertTrue(OpenPlay.armed(context));
        controller.pause();
        assertFalse(OpenPlay.armed(context));
    }

    @Test
    public void aFailedStartSaysSoLandsOnHomeAndKeepsTheGuardArmed() throws Exception {
        open(false, null, null);
        Dialog countdown = shown();
        pass(3100);
        assertTrue(OpenPlay.armed(context));
        await(() -> ShadowDialog.getLatestDialog() != countdown && ShadowDialog.getLatestDialog().isShowing());
        assertFalse("the page stays until the message is read", screen.isFinishing());
        shown().getButton(AlertDialog.BUTTON_POSITIVE).performClick();
        pass(100);
        assertTrue(screen.isFinishing());
        assertTrue(OpenPlay.armed(context));
        assertTrue(GameDetailWakeTest.Detail.played.isEmpty());
    }

    /** What Tower's fresh answer has the automatic start say, with Tower online: {@code library} replaces its list. */
    private String failureWith(String library) throws Exception {
        open(true, null, null);
        rig.transport.reply("tower", "library", ok(library));
        Dialog countdown = shown();
        pass(3100);
        assertTrue(OpenPlay.armed(context));
        await(() -> ShadowDialog.getLatestDialog() != countdown && ShadowDialog.getLatestDialog().isShowing());
        assertFalse(screen.isFinishing());
        String said = ((TextView) shown().findViewById(android.R.id.message)).getText().toString();
        shown().getButton(AlertDialog.BUTTON_POSITIVE).performClick();
        pass(100);
        assertTrue("on to Home", screen.isFinishing());
        assertTrue("a real failure: the guard stays", OpenPlay.armed(context));
        assertTrue(GameDetailWakeTest.Detail.played.isEmpty());
        return said;
    }

    @Test
    public void aGameThePcCannotStartSaysWhyAndNotThatThePcIsOffline() throws Exception {
        assertEquals("Not installed on Tower", failureWith(library("r2", portalWith("\"installed\":false"))));
    }

    @Test
    public void aGameThePcCannotLaunchSaysThat() throws Exception {
        assertEquals("Tower can’t start this game", failureWith(library("r2", portalWith("\"launchable\":false"))));
    }

    /** Portal as the library lists it, with this field where it says it is installed. */
    private static String portalWith(String field) {
        return game("t-portal", 11, "Portal", "steam:400", false).replace("\"installed\":true", field);
    }

    @Test
    public void aGameGoneFromTheLibraryFailsCleanlyInsteadOfLaunchingAStaleId() throws Exception {
        assertEquals(context.getString(R.string.open_play_not_listed, "Tower"),
                failureWith(library("r2", game("t-zelda", 22, "Zelda", "steam:500", false))));
    }

    @Test
    public void aTileOnlyTheClassicListHasStillStarts() throws Exception {
        open(true, null, null);
        rig.classicApps.put("tower", Collections.singletonList(new NvApp("Desktop", 11, false)));
        rig.transport.reply("tower", "library", ok(library("r2", game("t-zelda", 22, "Zelda", "steam:500", false))));
        pass(3100);
        await(() -> !GameDetailWakeTest.Detail.played.isEmpty());
    }

    @Test
    public void aListThatCouldNotBeReadSaysSoAndStartsNoSavedId() throws Exception {
        open(true, null, null);
        feed.update(NativeApiFixtures.classicHost("tower", "Tower"));
        Dialog countdown = shown();
        pass(3100);
        await(() -> ShadowDialog.getLatestDialog() != countdown && ShadowDialog.getLatestDialog().isShowing());
        assertEquals(context.getString(R.string.open_play_no_list, "Tower"),
                ((TextView) shown().findViewById(android.R.id.message)).getText().toString());
        assertTrue(GameDetailWakeTest.Detail.played.isEmpty());
    }

    /** The countdown over with this session on Tower: the one line the page lands on. */
    private String startWithSession(String sessionJson) throws Exception {
        sessionThere = sessionJson;
        open(true, null, null);
        Dialog countdown = shown();
        pass(3100);
        await(() -> !GameDetailWakeTest.Detail.played.isEmpty()
                || (ShadowDialog.getLatestDialog() != countdown && ShadowDialog.getLatestDialog().isShowing()));
        return GameDetailWakeTest.Detail.played.isEmpty()
                ? ((TextView) shown().findViewById(android.R.id.message)).getText().toString() : null;
    }

    @Test
    public void aGamePlayingOnAnotherDeviceStopsTheStartAndLandsOnHome() throws Exception {
        for (String app : new String[] {PORTAL_APP, ZELDA_APP}) {
            ShadowDialog.reset();
            assertEquals(app, context.getString(R.string.open_play_other_device, "Tower"),
                    startWithSession(NativeApiFixtures.session("streaming", "other_device", app, "[]")));
            assertTrue("never moved", GameDetailWakeTest.Detail.played.isEmpty());
            assertFalse("nothing failed, so the next start is not skipped", OpenPlay.armed(context));
            shown().dismiss();
            pass(100);
            assertTrue(app, screen.isFinishing());
        }
    }

    @Test
    public void aSessionThatEndedOrIsThisDevicesDoesNotStopTheStart() throws Exception {
        assertEquals(null, startWithSession(NativeApiFixtures.session("streaming", "you", PORTAL_APP, "[]")));
        GameDetailWakeTest.Detail.played.clear();
        ShadowDialog.reset();
        assertEquals(null, startWithSession(NativeApiFixtures.session("stopped", "other_device", PORTAL_APP, "[]")));
    }
}
