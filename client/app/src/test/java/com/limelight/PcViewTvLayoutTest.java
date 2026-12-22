/** TV PC picker with a real selection, remote hints and a running game's cached cover. */
package com.limelight;

import static com.limelight.PcViewTestSupport.pc;
import static com.limelight.nvstream.http.ComputerDetails.State.OFFLINE;
import static com.limelight.nvstream.http.ComputerDetails.State.ONLINE;
import static com.limelight.nvstream.http.PairingManager.PairState.NOT_PAIRED;
import static com.limelight.nvstream.http.PairingManager.PairState.PAIRED;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.graphics.Rect;
import android.preference.PreferenceManager;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.widget.GridView;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.TextView;

import com.limelight.PcViewLifecycleTest.Library;
import com.limelight.grid.TvPcTilesTest;
import com.limelight.grid.assets.DiskAssetLoader;
import com.limelight.nvstream.http.NvApp;
import com.limelight.nvstream.http.TestHosts;
import com.limelight.ui.AppTheme;
import com.limelight.ui.FastTravel;
import com.limelight.ui.InputSource;
import com.limelight.ui.Motion;
import com.limelight.ui.TvScreensPreviewTest;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.GraphicsMode;

import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.util.concurrent.CountDownLatch;

@RunWith(RobolectricTestRunner.class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = 34, application = Application.class, qualifiers = "de-w960dp-h540dp-land-television-night-xhdpi",
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class, instrumentedPackages = "com.limelight.nvstream.jni")
public class PcViewTvLayoutTest {
    private final PcViewTestSupport support = new PcViewTestSupport();

    @After public void restore() {
        TvPcTilesTest.inlineCoverLoads(false);
        InputSource.remember(null);
        RuntimeEnvironment.setFontScale(1f);
    }

    private static Rect bounds(View view) {
        Rect r = new Rect();
        assertTrue(view + " has no visible bounds", view.getGlobalVisibleRect(r));
        return r;
    }

    // getGlobalVisibleRect clips a child to its ancestors, hiding precisely the overflow we need to detect.
    private static Rect inCard(ViewGroup card, View child) {
        Rect r = new Rect(0, 0, child.getWidth(), child.getHeight());
        card.offsetDescendantRectToMyCoords(child, r);
        return r;
    }

    private static void preview(Library screen, String name) throws Exception {
        TvScreensPreviewTest.settle(screen);
        GridView grid = screen.findViewById(R.id.fragmentView);
        FastTravel.settle(grid);
        TvScreensPreviewTest.previewIfRequested(screen, "pcs-" + name);
        TextView hint = screen.findViewById(R.id.pc_options_hint);
        View tile = grid.getSelectedView();
        assertNotNull(tile);
        assertEquals(name + ": complete row inside the grid", grid.getHeight(), tile.getHeight());
        ViewGroup panel = tile.findViewById(R.id.grid_card);
        LinearLayout row = tile.findViewById(R.id.grid_row);
        Rect labels = inCard(panel, tile.findViewById(R.id.grid_labels));
        assertTrue(name + ": labels " + labels + " in " + panel.getWidth() + "x" + panel.getHeight(),
                new Rect(0, 0, panel.getWidth(), panel.getHeight()).contains(labels));
        if (row.getOrientation() == LinearLayout.HORIZONTAL) {
            Rect art = inCard(panel, tile.findViewById(R.id.grid_screen));
            int dots = panel.getResources().getDimensionPixelSize(R.dimen.pc_more_inset);
            assertTrue(name + ": text must clear artwork and menu " + labels,
                    labels.left >= art.right && labels.right <= panel.getWidth() - dots);
        }
        Rect card = bounds(tile.findViewById(R.id.grid_ring));
        Rect keys = bounds(hint);
        TextView title = screen.findViewById(R.id.pc_focus_title);
        assertTrue(name + ": title clear of ring", bounds(title).bottom < card.top);
        assertTrue(name + ": hints clear of ring", card.bottom < keys.top);
        assertTrue(name + ": keycaps fit", hint.getLayout().getHeight() <= hint.getHeight());
        assertTrue(name + ": a remote action is visible", hint.length() > 0);
        for (int id : new int[]{R.id.grid_text, R.id.grid_status}) {
            TextView label = tile.findViewById(id);
            assertTrue(name + ": " + label.getText(), labels.contains(inCard(panel, label)));
            assertTrue(name + ": " + label.getText() + " needs " + label.getLayout().getHeight() + "px, has " + label.getHeight(),
                    label.getLayout().getHeight() <= label.getHeight());
            assertEquals(name + ": " + label.getText(), 0, label.getLayout().getEllipsisCount(label.getLineCount() - 1));
        }
        assertTrue(name + ": room for artwork", tile.findViewById(R.id.grid_screen).getHeight() > 0);
    }

    @Test public void singlePcFollowsLateWindowInsets() throws Exception {
        InputSource.remember(InputSource.REMOTE);
        try (var controller = support.emptyScreen(new CountDownLatch(0))) {
            Library screen = controller.get();
            TvScreensPreviewTest.leaveTouchMode(screen);
            support.report(pc("first", "Wohnzimmer", ONLINE, NOT_PAIRED));
            GridView grid = screen.findViewById(R.id.fragmentView);
            preview(screen, "single");
            int original = grid.getHeight();
            View page = screen.findViewById(R.id.pc_chrome);
            page.setPadding(page.getPaddingLeft(), page.getPaddingTop(), page.getPaddingRight(), page.getPaddingBottom() + 96);
            preview(screen, "insets");
            assertEquals(original - 96, grid.getHeight());
        }
    }

    @Test public void twoUnpairedComputers() throws Exception {
        InputSource.remember(InputSource.REMOTE);
        try (var controller = support.emptyScreen(new CountDownLatch(0))) {
            Library screen = controller.get();
            TvScreensPreviewTest.leaveTouchMode(screen);
            support.report(pc("first", "Wohnzimmer", ONLINE, NOT_PAIRED));
            support.report(pc("second", "Workstation-Notebook", ONLINE, NOT_PAIRED));
            GridView grid = screen.findViewById(R.id.fragmentView);
            preview(screen, "pair");
            assertEquals(0, grid.getSelectedItemPosition());
            TvScreensPreviewTest.key(screen, KeyEvent.KEYCODE_DPAD_RIGHT);
            preview(screen, "second");
            assertEquals(1, grid.getSelectedItemPosition());
            TextView hint = screen.findViewById(R.id.pc_options_hint);
            assertTrue(hint.getText().toString().contains(screen.getString(R.string.pcview_menu_pair_pc)));
            TvScreensPreviewTest.key(screen, KeyEvent.KEYCODE_DPAD_RIGHT);
            preview(screen, "options");
            assertFalse(hint.getText().toString().contains(screen.getString(R.string.pcview_menu_pair_pc)));
            assertTrue(hint.getText().toString().contains(screen.getString(R.string.console_hint_options)));
            TvScreensPreviewTest.key(screen, KeyEvent.KEYCODE_DPAD_RIGHT);
            TvScreensPreviewTest.settle(screen);
            assertTrue(screen.findViewById(R.id.manuallyAddPc).hasFocus());
            assertEquals(View.INVISIBLE, hint.getVisibility());
            TvScreensPreviewTest.previewIfRequested(screen, "pcs-add");
            TvScreensPreviewTest.key(screen, KeyEvent.KEYCODE_DPAD_DOWN);
            TvScreensPreviewTest.settle(screen);
            assertTrue(grid.hasFocus());
            assertEquals(View.VISIBLE, hint.getVisibility());
        }
    }

    @Test @Config(qualifiers = "en-w1280dp-h720dp-land-television-notnight-hdpi")
    public void secondRow() throws Exception {
        InputSource.remember(InputSource.REMOTE);
        PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication()).edit()
                .putString(AppTheme.THEME, AppTheme.THEME_OLED_BLACK).commit();
        try (var controller = support.emptyScreen(new CountDownLatch(0))) {
            Library screen = controller.get();
            TvScreensPreviewTest.leaveTouchMode(screen);
            for (int i = 1; i <= 6; i++) support.report(pc("pc" + i, "Studio " + i, ONLINE, PAIRED));
            GridView grid = screen.findViewById(R.id.fragmentView);
            preview(screen, "row-one");
            assertEquals(0, grid.getSelectedItemPosition());
            TvScreensPreviewTest.key(screen, KeyEvent.KEYCODE_DPAD_DOWN);
            preview(screen, "row-two");
            assertEquals(4, grid.getSelectedItemPosition());
            TvScreensPreviewTest.key(screen, KeyEvent.KEYCODE_DPAD_UP);
            TvScreensPreviewTest.settle(screen);
            assertEquals(0, grid.getSelectedItemPosition());
        }
    }

    @Test public void runningGame() throws Exception {
        runningGame("Studio", "");
    }

    @Test public void runningGameAtLargestScale() throws Exception {
        RuntimeEnvironment.setFontScale(2f);
        PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication()).edit()
                .putString(AppTheme.UI_SCALE, "150").commit();
        runningGame("Studio", "-large");
    }

    @Test public void largeTextWithLongPcNameAndUpdate() throws Exception {
        RuntimeEnvironment.setFontScale(2f);
        runningGame("Wohnzimmer-Workstation XL", "-long-name");
    }

    @Test public void enlargedTextWithLongPcNameAndUpdate() throws Exception {
        RuntimeEnvironment.setFontScale(1.5f);
        runningGame("Wohnzimmer-Workstation XL", "-enlarged");
    }

    private void runningGame(String pcName, String suffix) throws Exception {
        InputSource.remember(InputSource.REMOTE);
        TvPcTilesTest.inlineCoverLoads(true);
        try (var controller = support.emptyScreen(new CountDownLatch(0))) {
            Library screen = controller.get();
            TvScreensPreviewTest.leaveTouchMode(screen);
            var game = new NvApp("Racing Game – Championship Edition", 2, false);
            var file = new DiskAssetLoader(screen).getFile("studio", game.getAssetCacheKey());
            Files.createDirectories(file.getParentFile().toPath());
            try (var art = screen.getAssets().open("demo/art/2.jpg")) {
                Files.copy(art, file.toPath(), StandardCopyOption.REPLACE_EXISTING);
            }
            var host = pc("studio", pcName, ONLINE, PAIRED);
            host.runningGameId = game.getAppId();
            support.report(host);
            screen.findComputer("studio").runningGame = game;
            screen.pcGridAdapter.notifyDataSetChanged();
            GridView grid = screen.findViewById(R.id.fragmentView);
            TvScreensPreviewTest.settle(screen);
            ImageView image = grid.getSelectedView().findViewById(R.id.grid_backdrop);
            assertNotNull(image.getDrawable());
            preview(screen, "running" + suffix);
            TextView title = screen.findViewById(R.id.pc_focus_title);
            assertEquals(game.getAppName(), title.getText().toString());
            assertEquals(0, title.getLayout().getEllipsisCount(0));
            assertEquals(grid.getWidth() / 2, grid.getSelectedView().getLeft() + grid.getSelectedView().getWidth() / 2);
            if (!suffix.isEmpty()) {
                screen.getSharedPreferences("host_update_state", 0).edit().putString("latest_version", "2.5.11").apply();
                screen.findComputer("studio").details.caps = TestHosts.caps("<root><RustHostVersion>2.5.10</RustHostVersion></root>");
                screen.pcGridAdapter.notifyDataSetChanged();
                preview(screen, "update" + suffix);
                TextView status = grid.getSelectedView().findViewById(R.id.grid_status);
                TextView update = grid.getSelectedView().findViewById(R.id.grid_update);
                if (update.getVisibility() == View.VISIBLE) {
                    assertTrue(update.getText().toString().contains("2.5.11"));
                    assertTrue(update.getLayout().getHeight() <= update.getHeight());
                } else {
                    assertTrue(status.getText().toString().contains(screen.getString(R.string.update_available_title)));
                }
                assertTrue(grid.getSelectedView().getContentDescription().toString().contains("2.5.11"));
                return;
            }
            int rowHeight = grid.getHeight();
            float normalSize = title.getTextSize();
            var special = new NvApp("Racing Game – World Championship Collector’s Edition (Director’s Cut)", 2, false);
            screen.findComputer("studio").runningGame = special;
            screen.pcGridAdapter.notifyDataSetChanged();
            preview(screen, "long-title");
            assertEquals(special.getAppName(), title.getText().toString());
            assertEquals(0, title.getLayout().getEllipsisCount(0));
            assertEquals(rowHeight, grid.getHeight());
            screen.findComputer("studio").runningGame = game;
            support.report(pc("second", "Notebook", ONLINE, PAIRED));
            support.report(pc("third", "Workstation-Notebook", ONLINE, NOT_PAIRED));
            support.report(pc("fourth", "Büro", OFFLINE, PAIRED));
            preview(screen, "mixed");
            assertEquals(game.getAppName(), title.getText().toString());
            assertEquals(normalSize, title.getTextSize(), 1f);
            TvScreensPreviewTest.key(screen, KeyEvent.KEYCODE_DPAD_RIGHT);
            TvScreensPreviewTest.key(screen, KeyEvent.KEYCODE_DPAD_RIGHT);
            preview(screen, "mixed-unpaired");
        }
    }

    @Test public void oversizedText() throws Exception {
        stress("large", 2f, "100", false);
    }

    @Test public void largeUi() throws Exception {
        stress("big-ui", 1f, "150", false);
    }

    @Test public void largeUiAndText() throws Exception {
        stress("combined", 2f, "150", false);
    }

    @Test @Config(qualifiers = "ja-w960dp-h540dp-land-television-night-xhdpi")
    public void japanese() throws Exception {
        stress("ja", 1.3f, "100", true);
    }

    private void stress(String name, float scale, String ui, boolean hc) throws Exception {
        InputSource.remember(InputSource.PAD);
        RuntimeEnvironment.setFontScale(scale);
        PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication()).edit()
                .putBoolean(AppTheme.HIGH_CONTRAST, hc).putString(AppTheme.UI_SCALE, ui)
                .putString(Motion.REDUCE_MOTION, Motion.REDUCE).commit();
        try (var controller = support.emptyScreen(new CountDownLatch(0))) {
            Library screen = controller.get();
            TvScreensPreviewTest.leaveTouchMode(screen);
            support.report(pc("first", hc ? "リビングルーム" : "Wohnzimmer", ONLINE, NOT_PAIRED));
            support.report(pc("second", hc ? "ゲーム用パソコン" : "Workstation-Notebook", ONLINE, NOT_PAIRED));
            preview(screen, name);
            if (scale == 2f && "150".equals(ui)) {
                TvScreensPreviewTest.key(screen, KeyEvent.KEYCODE_DPAD_DOWN);
                preview(screen, "combined-second");
            }
        }
    }
}
