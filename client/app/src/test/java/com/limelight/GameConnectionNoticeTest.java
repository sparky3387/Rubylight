package com.limelight;

import android.app.Application;
import android.app.Dialog;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.drawable.Drawable;
import android.view.View;
import android.widget.TextView;

import androidx.core.content.ContextCompat;

import com.limelight.nvstream.jni.MoonBridge;
import com.limelight.preferences.PreferenceConfiguration;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.GraphicsMode;
import org.robolectric.shadows.ShadowDialog;
import org.robolectric.util.ReflectionHelpers;

import static org.junit.Assert.*;
import static org.robolectric.Shadows.shadowOf;

@RunWith(RobolectricTestRunner.class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = 29, application = Application.class,
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class GameConnectionNoticeTest {
    private static Game streamingGame() {
        Game game = Robolectric.buildActivity(Game.class).get();
        game.setTheme(R.style.StreamTheme);
        game.setContentView(R.layout.activity_game);
        ReflectionHelpers.setField(game, "prefConfig", new PreferenceConfiguration());
        ReflectionHelpers.setField(game, "connected", true);
        ReflectionHelpers.setField(game, "notificationOverlayView", game.findViewById(R.id.notificationOverlay));
        return game;
    }

    @Test
    public void defaultSettingsSuppressPoorConnectionBannerAndBatteryHint() {
        Game game = streamingGame();
        assertTrue(game.prefConfig.disableWarnings);
        TextView notice = game.findViewById(R.id.notificationOverlay);
        assertEquals(View.GONE, notice.getVisibility());

        game.connectionStatusUpdate(MoonBridge.CONN_STATUS_POOR);
        assertEquals("default disableWarnings suppresses poor connection banner",
                View.GONE, notice.getVisibility());

        game.setIntent(new Intent());
        ShadowDialog.reset();
        GameStreamUiSetup.maybeShowBatteryHint(game);
        assertNull("default disableWarnings suppresses battery optimisation modal",
                ShadowDialog.getLatestDialog());
        assertFalse("suppressed hint does not burn one-time flag",
                game.getSharedPreferences("stream_hints", Context.MODE_PRIVATE)
                        .contains("battery_hint_shown"));
    }

    @Test
    public void firstStreamOnTvOrLeanbackDoesNotPromptForBatteryExemption() {
        for (String feature : new String[] {PackageManager.FEATURE_TELEVISION, PackageManager.FEATURE_LEANBACK}) {
            Game game = streamingGame();
            game.prefConfig.disableWarnings = false;
            shadowOf(game.getPackageManager()).setSystemFeature(feature, true);
            GameStreamUiSetup.maybeShowBatteryHint(game);
            assertNull(feature, ShadowDialog.getLatestDialog());
            assertFalse(feature, game.getSharedPreferences("stream_hints", Context.MODE_PRIVATE)
                    .contains("battery_hint_shown"));
            shadowOf(game.getPackageManager()).setSystemFeature(feature, false);
        }
    }

    @Test
    public void phoneStillGetsTheBatteryHintOnceOnItsMainScreen() {
        Game game = streamingGame();
        game.prefConfig.disableWarnings = false;
        game.setIntent(new Intent().putExtra(DualScreen.EXTRA_SECOND_SCREEN, true));
        GameStreamUiSetup.maybeShowBatteryHint(game);
        assertNull(ShadowDialog.getLatestDialog());

        game.setIntent(new Intent());
        GameStreamUiSetup.maybeShowBatteryHint(game);
        Dialog hint = ShadowDialog.getLatestDialog();
        assertNotNull(hint);
        assertTrue(hint.isShowing());
        hint.dismiss();
        ShadowDialog.reset();

        GameStreamUiSetup.maybeShowBatteryHint(game);
        assertNull(ShadowDialog.getLatestDialog());
    }

    @Test
    public void aPoorConnectionShowsTheWordWithTheWarnTriangleOnTheStreamScrim() {
        Game game = streamingGame();
        game.prefConfig.disableWarnings = false;
        TextView notice = game.findViewById(R.id.notificationOverlay);
        assertEquals(View.GONE, notice.getVisibility());

        game.connectionStatusUpdate(MoonBridge.CONN_STATUS_POOR);
        assertEquals(View.VISIBLE, notice.getVisibility());
        assertEquals(game.getString(R.string.poor_connection_msg), notice.getText().toString());
        assertEquals(0xffffffff, notice.getCurrentTextColor());

        // The state is a word plus an icon, never colour alone: the triangle leads and draws in warn.
        Drawable icon = notice.getCompoundDrawablesRelative()[0];
        assertNotNull("warn triangle", icon);
        Bitmap bitmap = Bitmap.createBitmap(48, 48, Bitmap.Config.ARGB_8888);
        icon.setBounds(0, 0, 48, 48);
        icon.draw(new Canvas(bitmap));
        int warn = ContextCompat.getColor(game, R.color.night_status_warn);
        boolean drawsWarn = false;
        for (int y = 0; y < 48 && !drawsWarn; y++) for (int x = 0; x < 48; x++) {
            int pixel = bitmap.getPixel(x, y);
            if (Color.alpha(pixel) == 255 && (pixel & 0xffffff) == (warn & 0xffffff)) { drawsWarn = true; break; }
        }
        assertTrue("triangle in status_warn", drawsWarn);
        assertNotNull("sits on the stream scrim", notice.getBackground());

        game.connectionStatusUpdate(MoonBridge.CONN_STATUS_OKAY);
        assertEquals(View.GONE, notice.getVisibility());
    }
}
