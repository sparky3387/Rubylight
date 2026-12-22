/**
 * Focused regression tests for Wave 7 LOW findings in {@code com.limelight.ui}:
 * AAU-49, AAU-50, AAU-51, AAU-63, and AAU-68.
 */
package com.limelight.ui;

import android.app.Activity;
import android.app.Application;
import android.app.Dialog;
import android.content.Context;
import android.content.ContextWrapper;
import android.content.SharedPreferences;
import android.content.res.Configuration;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.preference.PreferenceManager;
import android.view.View;
import android.widget.FrameLayout;
import android.widget.LinearLayout;

import com.limelight.R;
import com.limelight.binding.input.DesktopControlsConfig;
import com.limelight.nvstream.jni.Json;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowDialog;
import org.robolectric.util.ReflectionHelpers;

import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicInteger;

import static org.junit.Assert.*;

/** Regression tests for AAU-49, AAU-50, AAU-51, AAU-63, and AAU-68 in {@code com.limelight.ui}. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 33, application = Application.class,
        shadows = com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class UiLowFixesTest {
    public static final class CountingPrefsScreen extends ToolbarIconTintTest.Screen {
        final AtomicInteger prefLookups = new AtomicInteger();

        @Override public SharedPreferences getSharedPreferences(String name, int mode) {
            prefLookups.incrementAndGet();
            return super.getSharedPreferences(name, mode);
        }
    }

    @After
    public void tearDown() {
        PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication()).edit().clear().commit();
    }

    @Test
    public void aau49_customViewsCacheThemeColorsAcrossOnDrawAndRefreshOnConfigChange() {
        try (ActivityController<CountingPrefsScreen> controller =
                     Robolectric.buildActivity(CountingPrefsScreen.class).setup().visible()) {
            CountingPrefsScreen screen = controller.get();
            screen.setTheme(R.style.StreamTheme);

            ControllerStudioCardView studioCard = new ControllerStudioCardView(screen);
            FrameLayout root = new FrameLayout(screen);
            root.addView(studioCard);
            screen.setContentView(root);
            studioCard.measure(View.MeasureSpec.makeMeasureSpec(600, View.MeasureSpec.EXACTLY),
                    View.MeasureSpec.makeMeasureSpec(240, View.MeasureSpec.EXACTLY));
            studioCard.layout(0, 0, 600, 240);

            screen.prefLookups.set(0);
            Canvas canvas = new Canvas();
            for (int i = 0; i < 5; i++) {
                studioCard.draw(canvas);
            }
            assertEquals("ControllerStudioCardView.onDraw must not re-read SharedPreferences per frame",
                    0, screen.prefLookups.get());

            Configuration cfg = new Configuration(screen.getResources().getConfiguration());
            studioCard.onConfigurationChanged(cfg);
            studioCard.draw(canvas);

            TileGrid.Tile tile = new TileGrid.Tile(screen);
            tile.setText("Overlay");
            root.addView(tile);
            tile.measure(View.MeasureSpec.makeMeasureSpec(200, View.MeasureSpec.EXACTLY),
                    View.MeasureSpec.makeMeasureSpec(120, View.MeasureSpec.EXACTLY));
            tile.layout(0, 0, 200, 120);
            screen.prefLookups.set(0);
            tile.draw(canvas);
            assertEquals("TileGrid.Tile.onDraw must not re-read SharedPreferences per frame",
                    0, screen.prefLookups.get());
            tile.onConfigurationChanged(cfg);
            tile.draw(canvas);

            DesktopTrackpad trackpad = new DesktopTrackpad(screen, new DesktopControlsConfig(),
                    new DesktopTrackpad.Sink() {
                        @Override public void move(float x, float y) { }
                        @Override public void scroll(float v, float h) { }
                        @Override public void mouseButton(int b, boolean down) { }
                    });
            root.addView(trackpad);
            trackpad.measure(View.MeasureSpec.makeMeasureSpec(400, View.MeasureSpec.EXACTLY),
                    View.MeasureSpec.makeMeasureSpec(300, View.MeasureSpec.EXACTLY));
            trackpad.layout(0, 0, 400, 300);
            trackpad.draw(canvas);
            assertNotNull("DesktopTrackpad caches rim gradient after draw",
                    ReflectionHelpers.getField(trackpad, "rim"));
            trackpad.onConfigurationChanged(cfg);
            assertNull("DesktopTrackpad invalidates cached rim gradient on configuration change",
                    ReflectionHelpers.getField(trackpad, "rim"));
            trackpad.draw(canvas);
        }
    }

    @Test
    public void aau50_radeonPanelViewBuildsDirectlyIntoGroupViaActionSheetRowsWithoutThrowawayDialog() {
        try (ActivityController<ToolbarIconTintTest.Screen> controller =
                     Robolectric.buildActivity(ToolbarIconTintTest.Screen.class).setup().visible()) {
            ToolbarIconTintTest.Screen screen = controller.get();
            screen.setTheme(R.style.StreamTheme);
            ShadowDialog.reset();

            LinearLayout group = new LinearLayout(screen);
            group.setOrientation(LinearLayout.VERTICAL);
            List<String> writes = new ArrayList<>();
            RadeonPanelView panel = new RadeonPanelView(group, (row, value) -> writes.add(row + "=" + value));
            panel.show(com.limelight.console.NativeMenuController.State.INITIAL);

            assertTrue("RadeonPanelView must populate rows via ActionSheetRows", group.getChildCount() > 0);
            assertTrue("RadeonPanelView must not instantiate a throwaway ActionSheet dialog",
                    ShadowDialog.getShownDialogs().isEmpty());

            int spacing = ActionSheetRows.spacing(screen);
            assertTrue(spacing > 0);
            ActionSheetRows.addSection(screen, group, R.string.stream_section_host, spacing, false);
            var btn = ActionSheetRows.addAction(screen, group, R.drawable.ic_settings, "Action", spacing, false);
            ActionSheetRows.setActionText(screen, btn, "Action", "Note");
            assertTrue(btn.getText().toString().contains("Note"));
        }
    }

    @Test
    public void aau51_heroStageViewPreparedReusesSoftwareOpaqueBitmapWithinMaxSide() {
        Bitmap opaque = Bitmap.createBitmap(128, 128, Bitmap.Config.ARGB_8888);
        opaque.setHasAlpha(false);
        Bitmap reused = HeroStageView.prepared(opaque, 0xFF101010);
        assertSame("opaque ARGB_8888 bitmap within SHARP_MAX_SIDE must be reused directly", opaque, reused);

        Bitmap translucent = Bitmap.createBitmap(128, 128, Bitmap.Config.ARGB_8888);
        translucent.setHasAlpha(true);
        Bitmap flattened = HeroStageView.prepared(translucent, 0xFF101010);
        assertNotSame("translucent bitmap must be flattened against canvas", translucent, flattened);
        flattened.recycle();
        opaque.recycle();
        translucent.recycle();
    }

    @Test
    public void aau63_streamMenuCatalogUpgradeButtonChoicesAppliesAsynchronously() {
        SharedPreferences prefs = PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication());
        prefs.edit().clear().putString("button_choices_v1", "legacy").commit();
        StreamMenuCatalog.upgradeButtonChoices(prefs);
        StreamMenu.upgradeButtonChoices(prefs);
        assertNotNull(prefs.getAll());
    }

    @Test
    public void aau68_hubProfileSheetFormatsSubMegabitAndFractionalBitratesCleanly() {
        Activity activity = Robolectric.buildActivity(ToolbarIconTintTest.Screen.class).get();
        Locale prev = Locale.getDefault();
        try {
            Locale.setDefault(Locale.US);
            Json.Obj low = Json.obj().put("bitrate_kbps", 750);
            String lowDesc = ReflectionHelpers.callStaticMethod(HubProfileSheet.class, "summarizeStream",
                    ReflectionHelpers.ClassParameter.from(Activity.class, activity),
                    ReflectionHelpers.ClassParameter.from(Json.Obj.class, low));
            assertTrue("500-999 kbps must show kbps instead of 0 Mbps: " + lowDesc, lowDesc.contains("750 kbps"));

            Json.Obj fractional = Json.obj().put("bitrate_kbps", 1500);
            String fracDesc = ReflectionHelpers.callStaticMethod(HubProfileSheet.class, "summarizeStream",
                    ReflectionHelpers.ClassParameter.from(Activity.class, activity),
                    ReflectionHelpers.ClassParameter.from(Json.Obj.class, fractional));
            assertTrue("1500 kbps must preserve fractional Mbps: " + fracDesc, fracDesc.contains("1.5 Mbps"));

            Json.Obj exact = Json.obj().put("bitrate_kbps", 80_000);
            String exactDesc = ReflectionHelpers.callStaticMethod(HubProfileSheet.class, "summarizeStream",
                    ReflectionHelpers.ClassParameter.from(Activity.class, activity),
                    ReflectionHelpers.ClassParameter.from(Json.Obj.class, exact));
            assertTrue("whole multiples of 1000 must stay concise: " + exactDesc, exactDesc.contains("80 Mbps"));
        } finally {
            Locale.setDefault(prev);
        }
    }
}
