/** Robolectric tests for the Nightjar Android Work destination actions, PC switching, focus, phone scaling and lifecycle. */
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
import static org.robolectric.util.ReflectionHelpers.ClassParameter.from;

import android.app.Activity;
import android.app.Application;
import android.content.Context;
import android.content.Intent;
import android.graphics.Rect;
import android.os.Looper;
import android.os.SystemClock;
import android.preference.PreferenceManager;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.widget.TextView;

import androidx.core.view.ViewCompat;

import com.limelight.AppView;
import com.limelight.AppViewLifecycleTest.Library;
import com.limelight.Game;
import com.limelight.PcView;
import com.limelight.PcViewLifecycleTest;
import com.limelight.R;
import com.limelight.computers.ComputerManagerListener;
import com.limelight.computers.ComputerManagerService;
import com.limelight.nativeapi.ConsoleSnapshot;
import com.limelight.nativeapi.KnownCapabilities;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.ui.ActionSheet;
import com.limelight.ui.ScreenShots;
import com.limelight.workstation.WorkspaceBindings;
import com.limelight.workstation.WorkspacePanel;

import org.json.JSONObject;
import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.io.File;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.concurrent.atomic.AtomicReference;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 28, application = Application.class, shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class WorkDestinationTest extends HomeShellCase {
    private static final String READY_SNAPSHOT = "{\"version\":\"1\",\"state\":\"ready\","
            + "\"can_save\":false,\"can_update\":false,\"can_restore\":false,\"entries\":[]}";
    static final String SAVED_WORKSPACE = "{\"version\":\"2\",\"state\":\"ready\","
            + "\"can_save\":true,\"can_update\":true,\"can_restore\":true,\"entries\":["
            + "{\"key\":\"desk\",\"name\":\"Editing suite\",\"template\":\"creative\",\"apps\":3,\"displays\":2}]}";
    static final String INTERRUPTED = "{\"version\":\"3\",\"state\":\"retry\",\"entries\":[]}";

    @After
    public void clearWorkState() {
        KnownCapabilities.clear();
        RuntimeEnvironment.setFontScale(1.0f);
        if (context != null) {
            context.getSharedPreferences("home_destinations", Context.MODE_PRIVATE).edit().clear().commit();
        }
    }

    static ComputerManagerService.ComputerManagerBinder trackingBinder(List<String> invalidated,
                                                                       ComputerDetails... paired) {
        return new ComputerManagerService().new ComputerManagerBinder() {
            // Home prunes PCs removed from the manager when the activity resumes.
            @Override public ComputerDetails getComputer(String uuid) {
                for (ComputerDetails pc : paired) if (pc.uuid.equals(uuid)) return pc;
                return null;
            }
            @Override public boolean isPersistent() { return false; }
            @Override public void startPolling(ComputerManagerListener listener) { }
            @Override public void stopPolling() { }
            @Override public void invalidateStateForComputer(String uuid) { invalidated.add(uuid); }
            @Override public String getUniqueId() { return null; }
            @Override public void waitForPollingStopped() { }
        };
    }

    private HostFeed showHostsOnHome(HomeShellTest.Home screen, List<String> invalidated,
                                     ComputerDetails... pcs) throws Exception {
        return showHostsOnHome(screen, temporary.newFolder(), invalidated, pcs);
    }

    static HostFeed showHostsOnHome(HomeShellTest.Home screen, File directory, List<String> invalidated,
                                    ComputerDetails... pcs) throws Exception {
        HostFeed feed = ReflectionHelpers.getField(screen, "feed");
        ReflectionHelpers.setField(feed, "binder", trackingBinder(invalidated, pcs));
        Set<String> online = new HashSet<>();
        ConsoleRig rig = new ConsoleRig(directory);
        try {
            for (ComputerDetails pc : pcs) {
                feed.update(pc);
                if (pc.state == ComputerDetails.State.ONLINE) online.add(pc.uuid);
                boolean running = pc.hasRunningGame();
                rig.transport.reply(pc.uuid, "library", ok(library("r",
                        game(pc.uuid + "-g1", running ? pc.runningGameId : 1,
                                running ? "Redline" : "Orbit", null, running))));
                rig.transport.reply(pc.uuid, "session", ok(running
                        ? NativeApiFixtures.session("streaming", "you",
                                "{\"install_id\":\"" + pc.uuid + "-g1\",\"app_id\":" + pc.runningGameId
                                        + ",\"title\":\"Redline\"}", "[]")
                        : NativeApiFixtures.IDLE));
            }
            ConsoleSnapshot snapshot = rig.repository.refresh(Arrays.asList(pcs));
            HomeModel model = HomeModel.of(snapshot, online);
            int generation = ReflectionHelpers.getField(screen, "generation");
            ReflectionHelpers.callInstanceMethod(screen, "show", from(int.class, generation),
                    from(ConsoleSnapshot.class, snapshot), from(HomeModel.class, model),
                    from(boolean.class, false), from(boolean.class, true));
        } finally {
            rig.close();
        }
        return feed;
    }

    static HomeDestinations destinationsOf(Object owner) {
        return ReflectionHelpers.getField(owner, "destinations");
    }

    static void press(Activity screen, int key) {
        assertTrue(screen.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, key)));
        screen.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, key));
        shadowOf(Looper.getMainLooper()).idle();
    }

    static View panelButton(WorkDestinationView work, int label) {
        ArrayList<View> matches = new ArrayList<>();
        String text = work.contentSlot().getContext().getString(label);
        work.contentSlot().findViewsWithText(matches, text, View.FIND_VIEWS_WITH_TEXT);
        for (View candidate : matches) {
            if (candidate.isShown() && candidate.isClickable() && candidate instanceof TextView
                    && text.contentEquals(((TextView) candidate).getText())) return candidate;
        }
        throw new AssertionError("Missing workspace action " + text);
    }

    @Test
    public void unboundWorkShowsTruthfulGuidanceAndActionsWithoutAutostart() throws Exception {
        ComputerDetails pc = nativeHost("studio", "Studio PC", true);
        HomeDestinationsTest.capabilities(pc, true, true);
        List<String> invalidated = new ArrayList<>();
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            showHostsOnHome(screen, invalidated, pc);
            screen.findViewById(R.id.home_work).performClick();

            WorkDestinationView workView = destinationsOf(screen).workView();
            assertTrue(screen.findViewById(R.id.home_work_area).isShown());
            assertTrue(screen.findViewById(R.id.home_work_status).isShown());
            assertEquals("Studio PC", workView.titleView().getText().toString());
            assertEquals(screen.getString(R.string.pc_status_online), workView.onlineView().getText().toString());
            assertEquals(screen.getString(R.string.ws_no_active_session),
                    workView.sessionStatusView().getText().toString());
            assertEquals(screen.getString(R.string.home_workspaces),
                    workView.workspacesTitleView().getText().toString());
            assertEquals(screen.getString(R.string.ws_cannot_start),
                    workView.limitationView().getText().toString());
            assertEquals(screen.getString(R.string.ws_check_device, "Studio PC"),
                    workView.hostStepView().getText().toString());

            assertTrue(ViewCompat.isAccessibilityHeading(workView.titleView()));
            assertTrue(ViewCompat.isAccessibilityHeading(workView.workspacesTitleView()));
            assertEquals(ViewCompat.ACCESSIBILITY_LIVE_REGION_POLITE,
                    ViewCompat.getAccessibilityLiveRegion(workView.sessionStatusView()));
            assertFalse(workView.detailsButton().isSaveEnabled());
            assertFalse(workView.refreshButton().isSaveEnabled());
            assertTrue(workView.detailsButton().isShown());
            assertTrue(workView.refreshButton().isShown());
            assertTrue(workView.gamesButton().isShown());
            assertTrue(workView.pcsButton().isShown());
            assertEquals(screen.getString(R.string.console_empty_open_hosts),
                    workView.pcsButton().getText().toString());
            assertNull(nextStarted(screen));
            assertTrue(screen.woken.isEmpty());

            // Refresh triggers a live recheck without faking a connected Work session.
            workView.refreshButton().performClick();
            assertEquals(Arrays.asList("studio"), invalidated);
            assertEquals(screen.getString(R.string.ws_no_active_session),
                    workView.sessionStatusView().getText().toString());
            assertNull(nextStarted(screen));
            assertTrue(screen.woken.isEmpty());

            // Details opens the PC's existing options sheet without starting a game.
            workView.detailsButton().performClick();
            ActionSheet detailsSheet = openSheet();
            assertNotNull("Details should open the PC options sheet", detailsSheet);
            List<String> sheetLabels = labels(detailsSheet);
            assertTrue(sheetLabels.contains(screen.getString(R.string.library_open)));
            assertTrue(sheetLabels.contains(screen.getString(R.string.pc_menu_settings)));
            closeSheet(detailsSheet);
            assertNull(nextStarted(screen));

            // Single-PC Open PCs navigates to the PCs list.
            workView.pcsButton().performClick();
            Intent pcsIntent = nextStarted(screen);
            assertNotNull(pcsIntent);
            assertEquals(PcView.class.getName(), pcsIntent.getComponent().getClassName());

            // Games returns directly to Games and remembers the choice.
            workView.gamesButton().performClick();
            assertFalse(screen.findViewById(R.id.home_work_area).isShown());
            assertTrue(screen.findViewById(R.id.home_content).isShown());
            assertTrue(screen.findViewById(R.id.home_games).isSelected());
            assertFalse(context.getSharedPreferences("home_destinations", Context.MODE_PRIVATE)
                    .getBoolean("studio", true));
        }
    }

    @Test
    public void renamingActiveHostUpdatesWorkHeaderAndHostStepInPlace() throws Exception {
        ComputerDetails pc = nativeHost("studio", "Studio PC", true);
        HomeDestinationsTest.capabilities(pc, true, true);
        List<String> invalidated = new ArrayList<>();
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            HostFeed feed = showHostsOnHome(screen, invalidated, pc);
            screen.findViewById(R.id.home_work).performClick();

            WorkDestinationView workView = destinationsOf(screen).workView();
            assertEquals("Studio PC", workView.titleView().getText().toString());
            assertEquals(screen.getString(R.string.ws_check_device, "Studio PC"),
                    workView.hostStepView().getText().toString());

            pc.name = "Desk Workstation";
            feed.update(pc);
            assertEquals("Desk Workstation", workView.titleView().getText().toString());
            assertEquals(screen.getString(R.string.ws_check_device, "Desk Workstation"),
                    workView.hostStepView().getText().toString());
        }
    }

    @Test
    public void selectingDifferentPcWithRunningGameFromWorkSwitcherNeverAutoresumesAndOpensItsDestination()
            throws Exception {
        // Enable quick resume so any accidental auto-resume path would fire.
        PreferenceManager.getDefaultSharedPreferences(context).edit()
                .putBoolean("checkbox_quick_resume", true).commit();

        ComputerDetails studio = nativeHost("studio", "Studio PC", true);
        ComputerDetails gaming = nativeHost("gaming", "Gaming PC", true);
        gaming.runningGameId = 7;
        gaming.runningGameUuid = "g7";
        HomeDestinationsTest.capabilities(studio, true, true);
        HomeDestinationsTest.capabilities(gaming, true, true);

        // Remember Work on both PCs first so we verify Gaming PC opens on its remembered Work destination.
        context.getSharedPreferences("home_destinations", Context.MODE_PRIVATE).edit()
                .putBoolean("studio", true)
                .putBoolean("gaming", true)
                .commit();

        List<String> invalidated = new ArrayList<>();
        Intent switched;
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            showHostsOnHome(screen, invalidated, studio, gaming);
            WorkDestinationView workView = destinationsOf(screen).workView();
            assertTrue(screen.findViewById(R.id.home_work_area).isShown());
            assertEquals(screen.getString(R.string.console_section_hosts),
                    workView.pcsButton().getText().toString());

            // Open Work's PC switcher and choose Gaming PC (which has a running game).
            workView.pcsButton().performClick();
            shadowOf(Looper.getMainLooper()).idle();
            HostSheet sheet = screen.findViewById(R.id.host_sheet);
            assertNotNull("PC switcher sheet should be attached", sheet);
            assertTrue("PC switcher sheet should be open", sheet.isOpen());
            ViewGroup rows = sheet.findViewById(R.id.host_sheet_rows);
            assertEquals(2, rows.getChildCount());

            View gamingRow = null;
            for (int i = 0; i < rows.getChildCount(); i++) {
                View row = rows.getChildAt(i);
                TextView name = row.findViewById(R.id.host_row_name);
                if ("Gaming PC".equals(name.getText().toString())) {
                    gamingRow = row;
                    break;
                }
            }
            assertNotNull("Gaming PC should be listed in Work's PC switcher", gamingRow);
            assertEquals("Redline",
                    ((TextView) gamingRow.findViewById(R.id.host_row_status)).getText().toString());
            gamingRow.performClick();
            shadowOf(Looper.getMainLooper()).idle();

            assertFalse(sheet.isOpen());
            switched = nextStarted(screen);
            assertNotNull("Selecting Gaming PC should open its destination", switched);
            assertEquals(AppView.class.getName(), switched.getComponent().getClassName());
            assertFalse("Must never auto-resume a running game from Work's PC switcher",
                    Game.class.getName().equals(switched.getComponent().getClassName()));
            assertEquals("gaming", switched.getStringExtra(AppView.UUID_EXTRA));
            assertEquals("Gaming PC", switched.getStringExtra(AppView.NAME_EXTRA));
            assertTrue(screen.woken.isEmpty());
        }

        // Opening that PC's destination honors Gaming PC's remembered Work choice without launching the game.
        Intent libraryIntent = new Intent(context, Library.class)
                .putExtra(AppView.UUID_EXTRA, switched.getStringExtra(AppView.UUID_EXTRA))
                .putExtra(AppView.NAME_EXTRA, switched.getStringExtra(AppView.NAME_EXTRA));
        try (ActivityController<Library> controller =
                     Robolectric.buildActivity(Library.class, libraryIntent).setup().visible()) {
            Library library = controller.get();
            ReflectionHelpers.setField(library, "computer", gaming);
            ReflectionHelpers.setField(library, "managerBinder", trackingBinder(invalidated));
            Object chrome = ReflectionHelpers.getField(library, "viewChrome");
            ReflectionHelpers.callInstanceMethod(chrome, "updateDestinations");

            assertTrue(library.findViewById(R.id.home_work_area).isShown());
            assertFalse(library.findViewById(R.id.library_games_header).isShown());
            WorkDestinationView libraryWork = destinationsOf(chrome).workView();
            assertEquals("Gaming PC", libraryWork.titleView().getText().toString());
            assertNull("Must never auto-resume on opening the target PC's destination", nextStarted(library));
        }

        // When Gaming PC instead remembers Games, opening it shows Games with zero auto-resume.
        context.getSharedPreferences("home_destinations", Context.MODE_PRIVATE).edit()
                .putBoolean("gaming", false).commit();
        try (ActivityController<Library> controller =
                     Robolectric.buildActivity(Library.class, libraryIntent).setup().visible()) {
            Library library = controller.get();
            ReflectionHelpers.setField(library, "computer", gaming);
            ReflectionHelpers.setField(library, "managerBinder", trackingBinder(invalidated));
            Object chrome = ReflectionHelpers.getField(library, "viewChrome");
            ReflectionHelpers.callInstanceMethod(chrome, "updateDestinations");

            assertFalse(library.findViewById(R.id.home_work_area).isShown());
            assertTrue(library.findViewById(R.id.library_games_header).isShown());
            assertTrue(library.findViewById(R.id.home_games).isSelected());
            assertNull("Must never auto-resume when target PC remembers Games", nextStarted(library));
        }
    }

    @Test
    public void liveBindingLifecycleUpdatesHeaderAndCleansUpOnMalformedPauseAndRevocation() throws Exception {
        ComputerDetails pc = nativeHost("studio", "Studio PC", true);
        HomeDestinationsTest.capabilities(pc, true, true);
        List<String> invalidated = new ArrayList<>();
        AtomicReference<String> projection = new AtomicReference<>(READY_SNAPSHOT);

        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            showHostsOnHome(screen, invalidated, pc);
            HomeDestinations destinations = destinationsOf(screen);
            destinations.setBindingFactory((activity, handle) ->
                    WorkspaceBindings.fake(activity, handle, action -> projection.get()));

            screen.findViewById(R.id.home_work).performClick();
            WorkDestinationView workView = destinations.workView();

            // Wrong host or zero handle stays unbound.
            destinations.workspaceChanged("other", 42);
            destinations.workspaceChanged("studio", 0);
            assertTrue(screen.findViewById(R.id.home_work_status).isShown());
            assertEquals(screen.getString(R.string.ws_no_active_session),
                    workView.sessionStatusView().getText().toString());

            // Valid handle binds panel, hides unbound status, and updates header continuity pill.
            destinations.workspaceChanged("studio", 42);
            assertFalse(screen.findViewById(R.id.home_work_status).isShown());
            assertEquals(screen.getString(R.string.ws_session_connected),
                    workView.sessionStatusView().getText().toString());
            assertTrue(workView.detailsButton().isShown());
            boolean panelVisible = false;
            for (int i = 0; i < workView.contentSlot().getChildCount(); i++) {
                View child = workView.contentSlot().getChildAt(i);
                if (child instanceof WorkspacePanel && child.isShown()) panelVisible = true;
            }
            assertTrue("Live WorkspacePanel should be mounted and visible", panelVisible);

            // Retired/malformed projection detaches panel and restores truthful unbound state.
            projection.set("{");
            destinations.workspaceChanged("studio", 42);
            assertTrue(screen.findViewById(R.id.home_work_status).isShown());
            assertEquals(screen.getString(R.string.ws_no_active_session),
                    workView.sessionStatusView().getText().toString());

            // Pause tears down a live binding and ignores queued action clicks while paused.
            projection.set(READY_SNAPSHOT);
            destinations.workspaceChanged("studio", 43);
            assertEquals(screen.getString(R.string.ws_session_connected),
                    workView.sessionStatusView().getText().toString());
            controller.pause();
            assertEquals(screen.getString(R.string.ws_no_active_session),
                    workView.sessionStatusView().getText().toString());
            int beforePauseClicks = invalidated.size();
            workView.refreshButton().performClick();
            assertEquals(beforePauseClicks, invalidated.size());

            // Resume + rebind + revocation tears down Work completely.
            controller.resume();
            assertTrue(destinations.showingWork());
            assertEquals(screen.getString(R.string.ws_no_active_session),
                    workView.sessionStatusView().getText().toString());
            destinations.workspaceChanged("studio", 44);
            assertEquals(screen.getString(R.string.ws_session_connected),
                    workView.sessionStatusView().getText().toString());
            HomeDestinationsTest.capabilities(pc, false, true);
            assertFalse(screen.findViewById(R.id.home_destinations).isShown());
            assertFalse(screen.findViewById(R.id.home_work_area).isShown());
            assertTrue(screen.findViewById(R.id.home_content).isShown());
        }
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television-night-xhdpi")
    public void actionRepliesCanInterruptRecoverOrRetireThePanelWithoutAnotherWake() throws Exception {
        ComputerDetails pc = nativeHost("studio", "Studio PC", true);
        HomeDestinationsTest.capabilities(pc, true, true);
        AtomicReference<String> projection = new AtomicReference<>(SAVED_WORKSPACE);
        List<String> calls = new ArrayList<>();
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            showHostsOnHome(screen, new ArrayList<>(), pc);
            HomeDestinations destinations = destinationsOf(screen);
            destinations.setBindingFactory((activity, handle) -> WorkspaceBindings.fake(activity, handle, action -> {
                calls.add(action);
                return projection.get();
            }));
            screen.findViewById(R.id.home_work).performClick();
            WorkDestinationView view = destinations.workView();
            layOut(screen);
            assertTrue(view.refreshButton().requestFocusFromTouch());
            destinations.workspaceChanged(pc.uuid, 17);
            layOut(screen);
            assertEquals(Arrays.asList("open"), calls);
            assertTrue(view.contentSlot().hasFocus());

            View refresh = panelButton(view, R.string.ws_refresh);
            assertTrue(refresh.requestFocus());
            projection.set(INTERRUPTED);
            refresh.performClick();
            assertEquals("refresh", new JSONObject(calls.get(1)).getJSONObject("action").getString("op"));
            assertEquals(screen.getString(R.string.ws_interrupted), view.sessionStatusView().getText().toString());
            View retry = panelButton(view, R.string.ws_retry);
            assertTrue("Retry should have focus, current focus is " + screen.getCurrentFocus(), retry.hasFocus());
            projection.set(SAVED_WORKSPACE);
            retry.performClick();
            assertEquals("retry", new JSONObject(calls.get(2)).getJSONObject("action").getString("op"));
            assertEquals(screen.getString(R.string.ws_session_connected), view.sessionStatusView().getText().toString());
            assertTrue(view.contentSlot().hasFocus());

            projection.set("{");
            View retiredAction = panelButton(view, R.string.ws_refresh);
            retiredAction.performClick();
            assertTrue(screen.findViewById(R.id.home_work_status).isShown());
            assertTrue(view.refreshButton().hasFocus());
            assertEquals(screen.getString(R.string.ws_no_active_session), view.sessionStatusView().getText().toString());
            projection.set(SAVED_WORKSPACE);
            retiredAction.performClick();
            assertEquals(4, calls.size());

            // A new wake can re-open even the same handle. Taking access away also retires these actions.
            destinations.workspaceChanged(pc.uuid, 17);
            assertEquals("open", calls.get(4));
            View stale = panelButton(view, R.string.ws_refresh);
            assertTrue(stale.requestFocus());
            HomeDestinationsTest.capabilities(pc, true, false);
            assertTrue(screen.findViewById(R.id.home_pc).hasFocus());
            stale.performClick();
            destinations.workspaceChanged(pc.uuid, 17);
            assertEquals(5, calls.size());
            HomeDestinationsTest.capabilities(pc, true, true);
            assertTrue(screen.findViewById(R.id.home_work_status).isShown());
            assertNull(nextStarted(screen));
        }
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television-night-xhdpi")
    public void gamesFromInsideWorkReturnsDpadToTheSelectedTab() throws Exception {
        ComputerDetails pc = nativeHost("studio", "Studio PC", true);
        HomeDestinationsTest.capabilities(pc, true, true);
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            showHostsOnHome(screen, new ArrayList<>(), pc);
            screen.findViewById(R.id.home_work).performClick();
            // Deliver the initial window focus and pending Home layout before sending the remote key.
            ScreenShots.fit(screen, 1920, 1080);
            WorkDestinationView view = destinationsOf(screen).workView();
            assertTrue(view.gamesButton().requestFocusFromTouch());
            press(screen, KeyEvent.KEYCODE_DPAD_CENTER);
            ScreenShots.fit(screen, 1920, 1080);
            assertTrue(screen.findViewById(R.id.home_games).isSelected());
            assertTrue("Games tab should have focus, current focus is " + screen.getCurrentFocus(),
                    screen.findViewById(R.id.home_games).hasFocus());
            assertFalse(screen.findViewById(R.id.home_work_area).isShown());
            assertNull(nextStarted(screen));
        }
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television-night-xhdpi")
    public void tvDpadNavigationReachesWorkControlsReturnsToTabAndRecoversAfterRevocation() throws Exception {
        ComputerDetails pc = nativeHost("studio", "Studio PC", true);
        HomeDestinationsTest.capabilities(pc, true, true);
        List<String> invalidated = new ArrayList<>();
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            showHostsOnHome(screen, invalidated, pc);
            screen.findViewById(R.id.home_work).performClick();
            layOut(screen);

            WorkDestinationView workView = destinationsOf(screen).workView();
            int minTarget = screen.getResources().getDimensionPixelSize(R.dimen.touch_target);
            for (View control : Arrays.asList(workView.detailsButton(), workView.refreshButton(),
                    workView.gamesButton(), workView.pcsButton())) {
                assertTrue("Work control must be D-pad focusable", control.isFocusable());
                assertFalse("Work control must not steal touch-mode focus", control.isFocusableInTouchMode());
                assertTrue("Work control height >= touch target", control.getMeasuredHeight() >= minTarget);
            }

            View workTab = screen.findViewById(R.id.home_work);
            assertTrue(workTab.requestFocus());
            assertTrue(screen.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DPAD_DOWN)));
            assertTrue("D-pad down from Work tab enters Work actions", workView.detailsButton().hasFocus());
            assertEquals(workTab, workView.detailsButton().focusSearch(View.FOCUS_UP));
            assertEquals(workView.detailsButton(), workView.refreshButton().focusSearch(View.FOCUS_UP));

            // Revoking Work while focus is inside the Work surface recovers focus to the PC selector.
            assertTrue(workView.refreshButton().requestFocus());
            assertTrue(screen.findViewById(R.id.home_work_area).hasFocus());
            HomeDestinationsTest.capabilities(pc, false, true);
            assertFalse(screen.findViewById(R.id.home_work_area).isShown());
            assertTrue("Focus recovers to the PC selector on revocation",
                    screen.findViewById(R.id.home_pc).hasFocus());
        }
    }

    @Test
    @Config(qualifiers = "de-w640dp-h360dp-land-night-xhdpi")
    public void aTouchSwipeCanReachTheLastActionWithLargeTextAndLittleHeight() throws Exception {
        RuntimeEnvironment.setFontScale(2f);
        ComputerDetails pc = nativeHost("studio", "Studio PC", true);
        HomeDestinationsTest.capabilities(pc, true, true);
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            showHostsOnHome(screen, new ArrayList<>(), pc);
            screen.findViewById(R.id.home_work).performClick();
            layOut(screen);
            View area = screen.findViewById(R.id.home_work_area);
            WorkDestinationView view = destinationsOf(screen).workView();
            View last = view.pcsButton();
            Rect visible = new Rect();
            assertFalse("The last action should start below the fold", last.getGlobalVisibleRect(visible));
            int top = area.getPaddingTop() + 16;
            int bottom = area.getHeight() - area.getPaddingBottom() - 16;
            for (int swipe = 0; swipe < 6; swipe++) {
                if (last.getGlobalVisibleRect(visible) && visible.height() == last.getHeight()) break;
                long down = SystemClock.uptimeMillis();
                for (int i = 0; i <= 5; i++) {
                    int action = i == 0 ? MotionEvent.ACTION_DOWN
                            : i == 5 ? MotionEvent.ACTION_UP : MotionEvent.ACTION_MOVE;
                    float y = bottom - (bottom - top) * Math.min(i, 4) / 4f;
                    MotionEvent event = MotionEvent.obtain(down, down + 70L * i, action, area.getWidth() / 2f, y, 0);
                    try {
                        area.dispatchTouchEvent(event);
                    } finally {
                        event.recycle();
                    }
                }
            }
            assertTrue("Open PCs should be visible after swiping", last.getGlobalVisibleRect(visible));
            assertEquals(last.getHeight(), visible.height());
            assertFalse("Scrolled content must not draw behind the tabs", view.titleView().getGlobalVisibleRect(visible));
            last.performClick();
            assertEquals(PcView.class.getName(), nextStarted(screen).getComponent().getClassName());
        }
    }

    @Test
    @Config(qualifiers = "w360dp-h800dp-port-night-xhdpi")
    public void narrowPhoneLayoutAndTitleScalingStayReadableWithinBounds() throws Exception {
        ComputerDetails pc = nativeHost("studio", "Studio Workstation Living Room PC", true);
        HomeDestinationsTest.capabilities(pc, true, true);
        List<String> invalidated = new ArrayList<>();

        float normalTitleSize;
        int normalTitleHeight;
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            showHostsOnHome(screen, invalidated, pc);
            screen.findViewById(R.id.home_work).performClick();
            layOut(screen);

            WorkDestinationView workView = destinationsOf(screen).workView();
            int screenW = screen.getResources().getDisplayMetrics().widthPixels;
            int minTarget = screen.getResources().getDimensionPixelSize(R.dimen.touch_target);
            normalTitleSize = workView.titleView().getTextSize();
            normalTitleHeight = workView.titleView().getHeight();
            assertTrue(normalTitleHeight > 0);
            assertTrue(workView.titleView().getWidth() > 0);
            assertTrue(workView.limitationView().getHeight() > 0);
            assertTrue(workView.hostStepView().getHeight() > 0);
            for (View control : Arrays.asList(workView.detailsButton(), workView.refreshButton(),
                    workView.gamesButton(), workView.pcsButton())) {
                int[] pos = new int[2];
                control.getLocationInWindow(pos);
                assertTrue("Control fits within 360dp phone width", pos[0] + control.getWidth() <= screenW);
                assertTrue("Control meets touch target height", control.getHeight() >= minTarget);
            }
        }

        // At 2.0x font scale on the same 360dp phone, title scales up cleanly and header/actions remain within bounds.
        RuntimeEnvironment.setFontScale(2.0f);
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            showHostsOnHome(screen, invalidated, pc);
            screen.findViewById(R.id.home_work).performClick();
            layOut(screen);

            WorkDestinationView workView = destinationsOf(screen).workView();
            int screenW = screen.getResources().getDisplayMetrics().widthPixels;
            int minTarget = screen.getResources().getDimensionPixelSize(R.dimen.touch_target);
            assertTrue("Title text size scales with fontScale",
                    workView.titleView().getTextSize() > normalTitleSize * 1.5f);
            assertTrue("Title grows vertically instead of clipping",
                    workView.titleView().getHeight() >= normalTitleHeight);
            for (View control : Arrays.asList(workView.detailsButton(), workView.refreshButton(),
                    workView.gamesButton(), workView.pcsButton())) {
                int[] pos = new int[2];
                control.getLocationInWindow(pos);
                assertTrue("Scaled control fits within 360dp phone width", pos[0] + control.getWidth() <= screenW);
                assertTrue("Scaled control keeps touch target height", control.getHeight() >= minTarget);
            }
        }
    }

    @Test
    public void appViewWorkActionsRecheckOpenOptionsSwitchToGamesAndReturnToPcs() throws Exception {
        ComputerDetails pc = nativeHost("studio", "Studio PC", true);
        HomeDestinationsTest.capabilities(pc, true, true);
        context.getSharedPreferences("home_destinations", Context.MODE_PRIVATE).edit()
                .putBoolean("studio", true).commit();

        List<String> invalidated = new ArrayList<>();
        Intent intent = new Intent(context, Library.class)
                .putExtra(AppView.UUID_EXTRA, pc.uuid)
                .putExtra(AppView.NAME_EXTRA, pc.name);
        try (ActivityController<Library> controller = Robolectric.buildActivity(Library.class, intent).setup().visible()) {
            Library screen = controller.get();
            ReflectionHelpers.setField(screen, "computer", pc);
            ReflectionHelpers.setField(screen, "managerBinder", trackingBinder(invalidated));
            Object chrome = ReflectionHelpers.getField(screen, "viewChrome");
            ReflectionHelpers.callInstanceMethod(chrome, "updateDestinations");

            WorkDestinationView workView = destinationsOf(chrome).workView();
            assertTrue(screen.findViewById(R.id.home_work_area).isShown());
            assertEquals("Studio PC", workView.titleView().getText().toString());
            assertEquals(screen.getString(R.string.ws_check_device, "Studio PC"),
                    workView.hostStepView().getText().toString());

            workView.refreshButton().performClick();
            assertEquals(Arrays.asList("studio"), invalidated);
            assertNull(nextStarted(screen));

            workView.detailsButton().performClick();
            ActionSheet libraryOptions = openSheet();
            assertNotNull("Details in AppView opens library options sheet", libraryOptions);
            closeSheet(libraryOptions);

            workView.gamesButton().performClick();
            assertFalse(screen.findViewById(R.id.home_work_area).isShown());
            assertTrue(screen.findViewById(R.id.library_games_header).isShown());

            // Switch back to Work, then use Open PCs to return cleanly.
            screen.findViewById(R.id.home_work).performClick();
            assertTrue(screen.findViewById(R.id.home_work_area).isShown());
            workView.pcsButton().performClick();
            assertTrue("Open PCs finishes AppView cleanly", screen.isFinishing());
        }
    }
}
