package com.limelight.console;

import static com.limelight.nativeapi.NativeApiFixtures.game;
import static com.limelight.nativeapi.NativeApiFixtures.library;
import static com.limelight.nativeapi.NativeApiFixtures.ok;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.view.ContextThemeWrapper;
import android.widget.FrameLayout;

import androidx.recyclerview.widget.RecyclerView;

import com.limelight.R;
import com.limelight.nativeapi.NativeApiFixtures;

import org.junit.After;
import org.junit.Before;
import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/** The Favourites row of Home and the menu on a long press (a held D-pad centre is a long press too). */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class FavouritesRowTest {
    @Rule public TemporaryFolder temporary = new TemporaryFolder();

    private ConsoleRig rig;
    private ContextThemeWrapper context;
    private final Recorder recorder = new Recorder();

    @Before
    public void setUp() throws Exception {
        rig = new ConsoleRig(temporary.newFolder());
        context = new ContextThemeWrapper(RuntimeEnvironment.getApplication(), R.style.AppTheme);
        rig.seedTower();
    }

    @After
    public void tearDown() {
        rig.close();
    }

    private HomeModel model() throws Exception {
        return rig.towerModel();
    }

    @Test
    public void theFavouritesRowComesBeforeContinuePlayingAndTheLibrary() throws Exception {
        rig.recents.add(new com.limelight.nativeapi.RecentsStore.Recent("tower", "Tower", 11, "Portal", 10));
        rig.repository.setFavourite("tower", "Tower", 12, "Zelda", true);
        ConsoleHomeListAdapter adapter = new ConsoleHomeListAdapter(context, null, uuid -> null, recorder);
        adapter.submit(model());

        // Header, Zelda (favourite), header, Portal (recent), header, library, header, hosts.
        assertEquals(ConsoleHomeListAdapter.HEADER, adapter.viewTypeAt(0));
        assertEquals(ConsoleHomeListAdapter.COVER_GAME, adapter.viewTypeAt(1));
        assertEquals(ConsoleHomeListAdapter.HEADER, adapter.viewTypeAt(2));
        assertEquals(ConsoleHomeListAdapter.WIDE_GAME, adapter.viewTypeAt(3));
        FrameLayout parent = new FrameLayout(context);
        RecyclerView.ViewHolder first = adapter.onCreateViewHolder(parent, ConsoleHomeListAdapter.HEADER);
        adapter.onBindViewHolder(first, 0);
        assertEquals(context.getString(R.string.console_section_favourites),
                ((android.widget.TextView) first.itemView).getText().toString());
        assertEquals(1, adapter.firstCard());
    }

    @Test
    public void aLongPressOnAGameCardOpensItsMenuAndAHostCardOpensTheHostOptions() throws Exception {
        rig.repository.setFavourite("tower", "Tower", 12, "Zelda", true);
        ConsoleHomeListAdapter adapter = new ConsoleHomeListAdapter(context, null, uuid -> null, recorder);
        HomeModel model = model();
        adapter.submit(model);
        FrameLayout parent = new FrameLayout(context);

        RecyclerView.ViewHolder card = adapter.onCreateViewHolder(parent, ConsoleHomeListAdapter.COVER_GAME);
        adapter.onBindViewHolder(card, 1);
        assertTrue(card.itemView.isFocusable());
        assertTrue(card.itemView.performLongClick());
        assertEquals(1, recorder.menus.size());
        assertEquals("Zelda", recorder.menus.get(0).title);
        assertTrue(recorder.menus.get(0).favourite);
        assertTrue(card.itemView.getContentDescription().toString()
                .endsWith(context.getString(R.string.console_favourite_description)));

        // A host card has no game menu; its long press opens the PC's options instead.
        RecyclerView.ViewHolder host = adapter.onCreateViewHolder(parent, ConsoleHomeListAdapter.HOST);
        adapter.onBindViewHolder(host, adapter.getItemCount() - 1);
        assertTrue(host.itemView.performLongClick());
        assertEquals(1, recorder.menus.size());
        assertEquals(1, recorder.hostOptions.size());
    }

    static final class RecordedMenu {
        final String title;
        final boolean favourite;

        RecordedMenu(String title, boolean favourite) {
            this.title = title;
            this.favourite = favourite;
        }
    }

    static final class Recorder implements ConsoleHomeAdapter.Listener {
        final List<RecordedMenu> menus = new ArrayList<>();
        final List<String> started = new ArrayList<>();
        final List<String> toggles = new ArrayList<>();
        final List<String> hostOptions = new ArrayList<>();

        @Override public void onGame(HomeModel.GameCard card) {
            started.add(card.title);
        }

        @Override public void onGameMenu(HomeModel.GameCard card) {
            menus.add(new RecordedMenu(card.title, card.favourite));
        }

        @Override public void onGameToggleFavourite(HomeModel.GameCard card) {
            toggles.add(card.title);
        }

        @Override public void onHost(HomeModel.HostCard card) {
            started.add(card.uuid);
        }

        @Override public void onHostOptions(HomeModel.HostCard card) {
            hostOptions.add(card.uuid);
        }
    }

    /** A view group hands key events to its own listener only while it has focus, so give the card its focus. */
    static void focus(FrameLayout parent, android.view.View card) {
        parent.addView(card);
        parent.measure(android.view.View.MeasureSpec.makeMeasureSpec(600, android.view.View.MeasureSpec.EXACTLY),
                android.view.View.MeasureSpec.makeMeasureSpec(600, android.view.View.MeasureSpec.EXACTLY));
        parent.layout(0, 0, 600, 600);
        card.setFocusable(true);
        assertTrue(card.requestFocus());
    }

    @Test
    public void theMenuKeyOnAGameCardTogglesItsFavouriteOnceAndAHostCardIgnoresIt() throws Exception {
        rig.repository.setFavourite("tower", "Tower", 12, "Zelda", true);
        ConsoleHomeListAdapter adapter = new ConsoleHomeListAdapter(context, null, uuid -> null, recorder);
        adapter.submit(model());
        FrameLayout parent = new FrameLayout(context);
        RecyclerView.ViewHolder card = adapter.onCreateViewHolder(parent, ConsoleHomeListAdapter.COVER_GAME);
        adapter.onBindViewHolder(card, 1);
        focus(parent, card.itemView);

        card.itemView.dispatchKeyEvent(new android.view.KeyEvent(android.view.KeyEvent.ACTION_DOWN,
                android.view.KeyEvent.KEYCODE_MENU));
        assertTrue(recorder.toggles.isEmpty());
        card.itemView.dispatchKeyEvent(new android.view.KeyEvent(android.view.KeyEvent.ACTION_UP,
                android.view.KeyEvent.KEYCODE_MENU));
        assertEquals(Collections.singletonList("Zelda"), recorder.toggles);

        RecyclerView.ViewHolder host = adapter.onCreateViewHolder(parent, ConsoleHomeListAdapter.HOST);
        adapter.onBindViewHolder(host, adapter.getItemCount() - 1);
        parent.removeAllViews();
        focus(parent, host.itemView);
        host.itemView.dispatchKeyEvent(new android.view.KeyEvent(android.view.KeyEvent.ACTION_UP,
                android.view.KeyEvent.KEYCODE_MENU));
        assertEquals(1, recorder.toggles.size());
    }

    // Nightjar #81: a pad's Y left to Android becomes Space, which presses the focused card and starts its game.
    @Test
    public void theMoreKeysOpenACardsOptionsAndNeverStartIt() throws Exception {
        ConsoleHomeListAdapter adapter = new ConsoleHomeListAdapter(context, null, uuid -> null, recorder);
        adapter.submit(model());
        FrameLayout parent = new FrameLayout(context);
        RecyclerView.ViewHolder card = adapter.onCreateViewHolder(parent, ConsoleHomeListAdapter.COVER_GAME);
        adapter.onBindViewHolder(card, 1);
        focus(parent, card.itemView);
        int[] more = {android.view.KeyEvent.KEYCODE_BUTTON_Y, android.view.KeyEvent.KEYCODE_F,
                android.view.KeyEvent.KEYCODE_BUTTON_X};
        for (int i = 0; i < more.length; i++) {
            // Both halves are taken, so Android makes no Space of them.
            assertTrue("down " + more[i], card.itemView.dispatchKeyEvent(
                    new android.view.KeyEvent(android.view.KeyEvent.ACTION_DOWN, more[i])));
            assertEquals("opens on release", i, recorder.menus.size());
            assertTrue("up " + more[i], card.itemView.dispatchKeyEvent(
                    new android.view.KeyEvent(android.view.KeyEvent.ACTION_UP, more[i])));
            assertEquals(i + 1, recorder.menus.size());
        }
        // A release Android cancelled (the press went elsewhere) opens nothing.
        card.itemView.dispatchKeyEvent(new android.view.KeyEvent(0, 0, android.view.KeyEvent.ACTION_UP,
                android.view.KeyEvent.KEYCODE_BUTTON_Y, 0, 0, 0, 0, android.view.KeyEvent.FLAG_CANCELED));
        assertEquals(more.length, recorder.menus.size());
        assertTrue(recorder.toggles.isEmpty());

        RecyclerView.ViewHolder host = adapter.onCreateViewHolder(parent, ConsoleHomeListAdapter.HOST);
        adapter.onBindViewHolder(host, adapter.getItemCount() - 1);
        parent.removeAllViews();
        focus(parent, host.itemView);
        for (int key : new int[] {android.view.KeyEvent.KEYCODE_BUTTON_Y, android.view.KeyEvent.KEYCODE_F}) {
            assertTrue(host.itemView.dispatchKeyEvent(new android.view.KeyEvent(android.view.KeyEvent.ACTION_DOWN, key)));
            assertTrue(host.itemView.dispatchKeyEvent(new android.view.KeyEvent(android.view.KeyEvent.ACTION_UP, key)));
        }
        assertEquals(2, recorder.hostOptions.size());
        assertTrue("nothing was started or opened", recorder.started.isEmpty());
        // What the keys stand in for still presses the card.
        assertTrue(card.itemView.performClick());
        assertEquals(1, recorder.started.size());
    }

    @Test
    public void initialFocusGoesToTheRunningGameWhileFavouritesStayFirst() throws Exception {
        rig.transport.reply("tower", "session", ok(NativeApiFixtures.session("streaming", "you",
                "{\"install_id\":\"t-portal\",\"app_id\":11,\"title\":\"Portal\"}", "[]")));
        rig.transport.reply("tower", "library", ok(library("t1",
                game("t-portal", 11, "Portal", "steam:400", true), game("t-zelda", 12, "Zelda", null, false))));
        rig.repository.setFavourite("tower", "Tower", "t-zelda", 12, "Zelda", true);
        ConsoleHomeListAdapter adapter = new ConsoleHomeListAdapter(context, null, uuid -> null, recorder);
        adapter.submit(model());

        // Favourites row first, then Continue playing with the running Portal.
        assertEquals(ConsoleHomeListAdapter.HEADER, adapter.viewTypeAt(0));
        assertEquals(1, adapter.firstCard());
        assertEquals("favourite:tower:t-zelda", adapter.keyAt(1));
        int focus = adapter.initialFocus();
        assertEquals(ConsoleHomeListAdapter.WIDE_GAME, adapter.viewTypeAt(focus));
        assertTrue(adapter.keyAt(focus).startsWith("continue:tower:11"));
    }

    @Test
    public void aCardIsFoundAgainByItsStableIdAndAMissingOneHasANeighbour() throws Exception {
        rig.repository.setFavourite("tower", "Tower", 12, "Zelda", true);
        ConsoleHomeListAdapter adapter = new ConsoleHomeListAdapter(context, null, uuid -> null, recorder);
        adapter.submit(model());
        int library = adapter.positionOfKey("game:host:tower:12");
        assertTrue(library > 1);
        assertEquals("game:host:tower:12", adapter.keyAt(library));
        assertEquals(-1, adapter.positionOfKey("favourite:tower:gone"));
        assertNull(adapter.keyAt(0));
        // Where a header or a removed card was, the nearest card takes over.
        assertEquals(1, adapter.nearestCard(0));
        assertNotNull(adapter.keyAt(adapter.nearestCard(2)));
    }

    @Test
    public void aHostThatRenumbersItsAppsKeepsTheStarOnTheSameGame() throws Exception {
        rig.repository.setFavourite("tower", "Tower", "t-zelda", 12, "Zelda", true);
        assertEquals(Collections.singletonList("Zelda"), ConsoleRig.titles(model().favourites));

        // The host now numbers Zelda 40, and another title took the id 12.
        rig.transport.reply("tower", "library", ok(library("t2",
                game("t-portal", 11, "Portal", "steam:400", false), game("t-zelda", 40, "Zelda", null, false),
                game("t-other", 12, "Other", null, false))));
        HomeModel renumbered = model();
        assertEquals(Collections.singletonList("Zelda"), ConsoleRig.titles(renumbered.favourites));
        assertEquals(40, renumbered.favourites.get(0).appId);
        for (HomeModel.GameCard card : renumbered.library) {
            assertEquals(card.title, "Zelda".equals(card.title), card.favourite);
        }
        assertTrue(rig.repository.isFavourite("tower", "t-zelda", 40));
        assertFalse(rig.repository.isFavourite("tower", "t-other", 12));
    }
}
