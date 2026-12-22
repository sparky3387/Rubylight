/**
 * Robolectric layout tests verifying #267: focused first and last shelf cards lift symmetrically about their
 * middle so their focus ring stays clear of adjacent cards and screen/overscan edges across all form factors and RTL.
 */
package com.limelight.console;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

import android.app.Activity;
import android.app.Application;
import android.content.Context;
import android.content.res.Resources;
import android.os.Looper;
import android.view.LayoutInflater;
import android.view.View;
import android.widget.FrameLayout;

import androidx.recyclerview.widget.LinearLayoutManager;
import androidx.recyclerview.widget.RecyclerView;

import com.limelight.R;
import com.limelight.ui.CoverCard;
import com.limelight.ui.GlassForm;
import com.limelight.ui.Springs;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.Shadows;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class)
public class ShelfFirstCardOverlapTest {

    private static final ConsoleHomeAdapter.Listener NO_OP_LISTENER = new ConsoleHomeAdapter.Listener() {
        @Override public void onGame(HomeModel.GameCard card) { }
        @Override public void onGameMenu(HomeModel.GameCard card) { }
        @Override public void onGameToggleFavourite(HomeModel.GameCard card) { }
        @Override public void onHost(HomeModel.HostCard card) { }
        @Override public void onHostOptions(HomeModel.HostCard card) { }
    };

    private void assertFirstAndLastCardClearOfNeighbors(int widthPx, int heightPx, boolean rtl) {
        try (ActivityController<Activity> controller = Robolectric.buildActivity(Activity.class).setup().visible()) {
            Activity activity = controller.get();
            activity.setTheme(R.style.AppTheme);
            Resources res = activity.getResources();
            GlassForm form = GlassForm.of(activity);

            FrameLayout host = new FrameLayout(activity);
            if (rtl) {
                activity.getWindow().getDecorView().setLayoutDirection(View.LAYOUT_DIRECTION_RTL);
                host.setLayoutDirection(View.LAYOUT_DIRECTION_RTL);
            }

            View shelf = LayoutInflater.from(activity).inflate(R.layout.console_shelf, host, false);
            RecyclerView cards = shelf.findViewById(R.id.shelf_cards);
            if (rtl) {
                shelf.setLayoutDirection(View.LAYOUT_DIRECTION_RTL);
                cards.setLayoutDirection(View.LAYOUT_DIRECTION_RTL);
            }
            if (form == GlassForm.HANDHELD) {
                cards.setPaddingRelative(res.getDimensionPixelSize(R.dimen.glass_edge), 0, cards.getPaddingEnd(), 0);
            }
            LinearLayoutManager layout = new LinearLayoutManager(activity, LinearLayoutManager.HORIZONTAL, rtl);
            cards.setLayoutManager(layout);

            ShelfAdapter.Env env = new ShelfAdapter.Env(activity, null, uuid -> null, NO_OP_LISTENER);
            env.coverHeightPx = ShelfAdapter.coverHeight(activity, form == GlassForm.TELEVISION);
            ShelfAdapter adapter = new ShelfAdapter(env);

            List<ShelfAdapter.Item> items = new ArrayList<>();
            for (int i = 0; i < 12; i++) {
                HomeModel.GameCard game = new HomeModel.GameCard(
                        "g:" + i, "Game " + i, "tower", "Tower", 100 + i,
                        HomeModel.Badge.NONE, null, 1, false, false, Collections.singletonList("tower"));
                items.add(new ShelfAdapter.Item("g:" + i, game, null));
            }
            adapter.setItems("shelf:test", items);
            cards.setAdapter(adapter);
            host.addView(shelf);
            activity.setContentView(host);

            View decor = activity.getWindow().getDecorView();
            decor.measure(View.MeasureSpec.makeMeasureSpec(widthPx, View.MeasureSpec.EXACTLY),
                    View.MeasureSpec.makeMeasureSpec(heightPx, View.MeasureSpec.EXACTLY));
            decor.layout(0, 0, widthPx, heightPx);
            Shadows.shadowOf(Looper.getMainLooper()).idle();

            CoverCard card0 = (CoverCard) layout.findViewByPosition(0);
            View card1 = layout.findViewByPosition(1);
            assertNotNull("card 0 laid out", card0);
            assertNotNull("card 1 laid out", card1);
            if (rtl) {
                assertTrue("RTL layout places card 0 right of card 1 (" + card0.getLeft() + " vs " + card1.getRight() + ")",
                        card0.getLeft() >= card1.getRight());
            }
            assertEquals("card 0 lifts from middle (#267)", CoverCard.LIFT_MIDDLE, adapter.liftAt(card0, 0));
            assertEquals("last card lifts from middle (#267)", CoverCard.LIFT_MIDDLE, adapter.liftAt(card0, items.size() - 1));

            card0.setFocusableInTouchMode(true);
            assertTrue("card 0 takes focus", card0.requestFocus());
            Springs.finish(card0);
            Shadows.shadowOf(Looper.getMainLooper()).idle();

            View frame0 = card0.findViewById(R.id.console_cover_frame);
            View frame1 = card1.findViewById(R.id.console_cover_frame);
            float scale = card0.getScaleX();
            assertTrue("the first card holds focus", card0.isFocused());
            assertEquals("the ring marks focus without resizing artwork", 1f, scale, 0f);
            float pivotX = card0.getPivotX();
            assertEquals("pivot stays centered on card 0", card0.getWidth() / 2f, pivotX, 0.5f);

            float outset = res.getDimension(R.dimen.glass_ring_gap) + res.getDimension(R.dimen.glass_ring_width);
            float ringLeftInCard0 = pivotX + (frame0.getLeft() - outset - pivotX) * scale;
            float ringRightInCard0 = pivotX + (frame0.getRight() + outset - pivotX) * scale;
            float ringLeftInShelf = card0.getLeft() + ringLeftInCard0;
            float ringRightInShelf = card0.getLeft() + ringRightInCard0;

            float card1FrameLeft = card1.getLeft() + frame1.getLeft();
            float card1FrameRight = card1.getLeft() + frame1.getRight();

            if (rtl) {
                assertTrue("RTL card 0 ring (" + ringLeftInShelf + ") clears card 1 frame (" + card1FrameRight + ")",
                        ringLeftInShelf > card1FrameRight);
                assertTrue("RTL card 0 ring (" + ringRightInShelf + ") clears shelf edge (" + cards.getWidth() + ")",
                        ringRightInShelf <= cards.getWidth());
            } else {
                assertTrue("LTR card 0 ring (" + ringRightInShelf + ") clears card 1 frame (" + card1FrameLeft + ")",
                        ringRightInShelf < card1FrameLeft);
                assertTrue("LTR card 0 ring (" + ringLeftInShelf + ") clears shelf start edge (0)",
                        ringLeftInShelf >= 0f);
            }
        }
    }

    @Test
    @Config(qualifiers = "w1280dp-h800dp-land-xhdpi")
    public void tabletFirstCardFocusRingClearsCard1AndScreenEdge() {
        assertFirstAndLastCardClearOfNeighbors(2560, 1600, false);
    }

    @Test
    @Config(qualifiers = "w411dp-h891dp-port-xxhdpi")
    public void phoneFirstCardFocusRingClearsCard1AndScreenEdge() {
        assertFirstAndLastCardClearOfNeighbors(1233, 2673, false);
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-xhdpi")
    public void handheldFirstCardFocusRingClearsCard1AndScreenEdge() {
        assertFirstAndLastCardClearOfNeighbors(1920, 1080, false);
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television-xhdpi")
    public void tvFirstCardFocusRingClearsCard1AndOverscanEdge() {
        assertFirstAndLastCardClearOfNeighbors(1920, 1080, false);
    }

    @Test
    @Config(qualifiers = "ldrtl-w1280dp-h800dp-land-xhdpi")
    public void rtlTabletFirstCardFocusRingClearsCard1AndScreenEdge() {
        assertFirstAndLastCardClearOfNeighbors(2560, 1600, true);
    }
}
