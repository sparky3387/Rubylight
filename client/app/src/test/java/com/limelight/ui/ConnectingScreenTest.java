package com.limelight.ui;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.app.Activity;
import android.graphics.Rect;
import android.view.KeyEvent;
import android.view.View;
import android.widget.ScrollView;
import android.widget.TextView;

import androidx.appcompat.app.AppCompatActivity;

import com.limelight.R;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.GraphicsMode;
import org.robolectric.shadows.ShadowLooper;

import java.util.concurrent.atomic.AtomicInteger;

/** Connecting and a failed connection: the words follow the stage, the window goes when it is done, every way out works. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34)
public class ConnectingScreenTest {
    public static class Stream extends AppCompatActivity {
        @Override protected void onCreate(android.os.Bundle state) {
            setTheme(R.style.StreamTheme);
            super.onCreate(state);
        }
    }

    private static String text(android.app.Dialog dialog, int id) {
        return ((TextView) dialog.findViewById(id)).getText().toString();
    }

    @Test
    public void theWordFollowsTheStageAndTheWindowGoesWhenDone() {
        ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup();
        AtomicInteger cancelled = new AtomicInteger();
        ConnectingScreen screen = ConnectingScreen.show(controller.get(), "Racing Game", "Living-room PC", "Connecting", "Starting connection", cancelled::incrementAndGet);
        android.app.Dialog dialog = screen.dialog();
        ShadowLooper.idleMainLooper();
        assertTrue(dialog.isShowing());
        assertEquals("Racing Game", text(dialog, R.id.conn_title));
        assertEquals("Living-room PC", text(dialog, R.id.conn_pc));
        assertEquals("Connecting", text(dialog, R.id.conn_word));
        assertEquals("Starting connection", text(dialog, R.id.conn_line));
        assertTrue("the ring turns while it connects", screen.isRingTurning());

        screen.setStage("Starting");
        ShadowLooper.idleMainLooper();
        assertEquals("Starting", text(dialog, R.id.conn_word));
        assertEquals(View.GONE, dialog.findViewById(R.id.conn_line).getVisibility());

        screen.dismiss();
        ShadowLooper.idleMainLooper();
        assertFalse("the window is removed, not hidden, so the stream has nothing over it", dialog.isShowing());
        assertFalse(screen.isRingTurning());
        assertEquals(0, cancelled.get());
        controller.pause().stop().destroy();
    }

    /** The press that started the game can come twice: Cancel takes keys only after a moment, Back works from the start. */
    @Test
    public void aSecondPressRightAwayCancelsNothingButBackStillDoes() {
        ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup();
        AtomicInteger cancelled = new AtomicInteger();
        ConnectingScreen screen = ConnectingScreen.show(controller.get(), "Racing Game", "PC", "Connecting", null, cancelled::incrementAndGet);
        View cancel = screen.dialog().findViewById(R.id.conn_cancel);
        assertFalse("no key can press Cancel yet", cancel.isFocusable());
        ShadowLooper.idleMainLooper(500, java.util.concurrent.TimeUnit.MILLISECONDS);
        assertFalse(cancel.isFocusable());
        ShadowLooper.idleMainLooper(200, java.util.concurrent.TimeUnit.MILLISECONDS);
        assertTrue("then Cancel is there for keys", cancel.isFocusable());
        controller.pause().stop().destroy();

        ActivityController<Stream> again = Robolectric.buildActivity(Stream.class).setup();
        ConnectingScreen early = ConnectingScreen.show(again.get(), "Racing Game", "PC", "Connecting", null, cancelled::incrementAndGet);
        early.dialog().onBackPressed();
        ShadowLooper.idleMainLooper();
        assertEquals("Back ends it at once", 1, cancelled.get());
        again.pause().stop().destroy();
    }

    @Test
    public void aCoverIsReadNoLargerThanTheWindowNeeds() {
        assertEquals(1, ConnectingScreen.sampleSize(600, 900, 1080, 2340));
        assertEquals(2, ConnectingScreen.sampleSize(2400, 3600, 1080, 1080));
        assertEquals(4, ConnectingScreen.sampleSize(9000, 13500, 1920, 1080));
        int[] sample = new int[1];
        assertNull(ConnectingScreen.readCover("big.png", 1920, 1080, (path, options) -> {
            if (options.inJustDecodeBounds) {
                options.outWidth = 9000;
                options.outHeight = 13500;
                return null;
            }
            sample[0] = options.inSampleSize;
            throw new OutOfMemoryError("test");
        }));
        assertEquals("sampled before it ran out", 4, sample[0]);
    }

    @Test
    public void cancelEndsItAsBackDoes() {
        ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup();
        AtomicInteger cancelled = new AtomicInteger();
        ConnectingScreen screen = ConnectingScreen.show(controller.get(), "Racing Game", "PC", "Connecting", null, cancelled::incrementAndGet);
        assertEquals(View.GONE, screen.dialog().findViewById(R.id.conn_line).getVisibility());
        screen.dialog().findViewById(R.id.conn_cancel).performClick();
        ShadowLooper.idleMainLooper();
        assertEquals(1, cancelled.get());
        assertFalse(screen.dialog().isShowing());
        controller.pause().stop().destroy();
    }

    @Test
    public void aFinishingActivityOpensNothing() {
        ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup();
        Activity activity = controller.get();
        activity.finish();
        assertNull(ConnectingScreen.show(activity, "Racing Game", "PC", "Connecting", null, () -> { }));
        controller.pause().stop().destroy();
    }

    @Test
    public void aFailureSaysAllOfItAndOffersTryAgainAndTheNetworkTest() throws Exception {
        ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup();
        AtomicInteger tried = new AtomicInteger();
        AtomicInteger back = new AtomicInteger();
        String message = "Stream failed to start.\nClose protected videos or restart the PC.\n\nError code: 5031";
        ConnectingScreen screen = ConnectingScreen.failure(controller.get(), "Racing Game", "Living-room PC", null, "Connection Error", message,
                new ConnectingScreen.Failure() {
                    @Override public void onTryAgain() {
                        tried.incrementAndGet();
                    }

                    @Override public CharSequence testNetwork() {
                        return "Blocked";
                    }

                    @Override public void onBack() {
                        back.incrementAndGet();
                    }
                });
        screen.showFailure();
        android.app.Dialog dialog = screen.dialog();
        ShadowLooper.idleMainLooper();
        assertEquals("Connection Error", text(dialog, R.id.conn_error_title));
        assertEquals("the app's real message, unshortened", message, text(dialog, R.id.conn_error_message));
        assertEquals("Racing Game, Living-room PC", text(dialog, R.id.conn_error_what));
        assertEquals(View.GONE, dialog.findViewById(R.id.conn_cancel).getVisibility());
        assertFalse("nothing is under way", screen.isRingTurning());
        assertEquals(dialog.getContext().getString(R.string.pair_try_again), text(dialog, R.id.conn_retry));
        assertEquals("Test the network", text(dialog, R.id.conn_test));

        View test = dialog.findViewById(R.id.conn_test);
        test.performClick();
        assertTrue("the row keeps a remote's focus while it runs", test.isEnabled());
        assertEquals(dialog.getContext().getString(R.string.pc_checking), text(dialog, R.id.conn_test_result));
        View working = dialog.findViewById(R.id.conn_test_working);
        for (int i = 0; i < 200 && working.getVisibility() == View.VISIBLE; i++) {
            Thread.sleep(5);
            ShadowLooper.idleMainLooper();
        }
        assertEquals(View.GONE, working.getVisibility());
        assertEquals("Blocked", text(dialog, R.id.conn_test_result));
        assertEquals(View.VISIBLE, dialog.findViewById(R.id.conn_test_result).getVisibility());
        assertNotNull(screen);

        dialog.findViewById(R.id.conn_retry).performClick();
        dialog.findViewById(R.id.conn_retry).performClick();
        ShadowLooper.idleMainLooper();
        assertEquals(1, tried.get());
        assertEquals(0, back.get());
        assertFalse(dialog.isShowing());
        controller.pause().stop().destroy();
    }

    @Test
    public void aFailedNetworkTestCanBeRunAgainAndNeverShowsAnExceptionAsAdvice() throws Exception {
        var preferences = android.preference.PreferenceManager.getDefaultSharedPreferences(RuntimeEnvironment.getApplication());
        preferences.edit().putString(Motion.REDUCE_MOTION, Motion.REDUCE).commit();
        try (ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup()) {
            AtomicInteger tests = new AtomicInteger();
            ConnectingScreen screen = ConnectingScreen.failure(controller.get(), "Game", "Desk", null,
                    "Stream ended", "Lost connection", new ConnectingScreen.Failure() {
                        @Override public void onTryAgain() { }
                        @Override public void onBack() { }
                        @Override public CharSequence testNetwork() {
                            if (tests.incrementAndGet() == 1) throw new IllegalStateException("internal error");
                            return null;
                        }
                    });
            screen.showFailure();
            android.app.Dialog dialog = screen.dialog();
            for (int attempt = 1; attempt <= 2; attempt++) {
                View test = dialog.findViewById(R.id.conn_test);
                test.performClick();
                test.performClick();
                View working = dialog.findViewById(R.id.conn_test_working);
                assertEquals("reduced motion uses the status alone", View.GONE, working.getVisibility());
                String checking = controller.get().getString(R.string.pc_checking);
                assertEquals(checking, text(dialog, R.id.conn_test_result));
                for (int i = 0; i < 200 && checking.equals(text(dialog, R.id.conn_test_result)); i++) {
                    Thread.sleep(5);
                    ShadowLooper.idleMainLooper();
                }
                assertEquals(View.GONE, working.getVisibility());
                assertEquals(attempt, tests.get());
                assertEquals(controller.get().getString(R.string.nettest_text_unknown), text(dialog, R.id.conn_test_result));
            }
            screen.dismiss();
        } finally {
            preferences.edit().remove(Motion.REDUCE_MOTION).commit();
        }
    }

    @Test
    public void escapeAndControllerBackCancelImmediatelyAndOnlyOnce() {
        for (int key : new int[]{android.view.KeyEvent.KEYCODE_ESCAPE, android.view.KeyEvent.KEYCODE_BUTTON_B}) {
            try (ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup()) {
                AtomicInteger cancelled = new AtomicInteger();
                ConnectingScreen screen = ConnectingScreen.show(controller.get(), "Game", "Desk",
                        "Connecting", null, cancelled::incrementAndGet);
                screen.dialog().dispatchKeyEvent(new android.view.KeyEvent(android.view.KeyEvent.ACTION_DOWN, key));
                assertEquals(0, cancelled.get());
                screen.dialog().dispatchKeyEvent(new android.view.KeyEvent(android.view.KeyEvent.ACTION_UP, key));
                assertTrue(screen.isDismissed());
                assertEquals(1, cancelled.get());
                screen.dialog().cancel();
                assertEquals(1, cancelled.get());
            }
        }
    }

    /** The panel lets a failed start change what it asked for; a row that opens nothing is not offered. */
    @Test
    public void aFailureOffersTheStreamsSettingsWithTheirValues() {
        ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup();
        AtomicInteger opened = new AtomicInteger();
        String line = ConnectingScreen.settingsLine(controller.get(), 1920, 1080, 60, 20000);
        assertEquals("1920 × 1080, 60 FPS, 20 Mbps", line);
        ConnectingScreen screen = ConnectingScreen.failure(controller.get(), "Racing Game", "PC", null, "Connection Error", "No.",
                new ConnectingScreen.Failure() {
                    @Override public void onTryAgain() { }

                    @Override public CharSequence testNetwork() {
                        return "";
                    }

                    @Override public void onBack() { }

                    @Override public CharSequence streamSettings() {
                        return line;
                    }

                    @Override public void onStreamSettings() {
                        opened.incrementAndGet();
                    }
                });
        screen.showFailure();
        android.app.Dialog dialog = screen.dialog();
        ShadowLooper.idleMainLooper();
        View row = dialog.findViewById(R.id.conn_settings);
        assertEquals(View.VISIBLE, row.getVisibility());
        assertEquals("Stream settings\n" + line, text(dialog, R.id.conn_settings));
        assertEquals("Stream settings, " + line, row.getContentDescription().toString());
        row.performClick();
        ShadowLooper.idleMainLooper();
        assertEquals(1, opened.get());
        assertFalse(dialog.isShowing());
        controller.pause().stop().destroy();
    }

    @Test
    public void aFailureWithoutSettingsHasNoSuchRow() {
        ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup();
        ConnectingScreen screen = ConnectingScreen.failure(controller.get(), "Racing Game", "PC", null, "Connection Error", "No.",
                new ConnectingScreen.Failure() {
                    @Override public void onTryAgain() { }

                    @Override public CharSequence testNetwork() {
                        return "";
                    }

                    @Override public void onBack() { }
                });
        screen.showFailure();
        ShadowLooper.idleMainLooper();
        assertEquals(View.GONE, screen.dialog().findViewById(R.id.conn_settings).getVisibility());
        controller.pause().stop().destroy();
    }

    @Test
    public void backLeavesAFailure() {
        ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup();
        AtomicInteger back = new AtomicInteger();
        ConnectingScreen screen = ConnectingScreen.failure(controller.get(), "Racing Game", "PC", null, "Connection Error", "No.",
                new ConnectingScreen.Failure() {
                    @Override public void onTryAgain() { }

                    @Override public CharSequence testNetwork() {
                        return "";
                    }

                    @Override public void onBack() {
                        back.incrementAndGet();
                    }
                });
        screen.showFailure();
        screen.dialog().findViewById(R.id.conn_back).performClick();
        ShadowLooper.idleMainLooper();
        assertEquals(1, back.get());
        controller.pause().stop().destroy();
    }

    private static void setTouchMode(boolean inTouchMode) throws Exception {
        java.lang.reflect.Method method = org.robolectric.shadows.ShadowWindowManagerGlobal.class.getDeclaredMethod("setInTouchMode", boolean.class);
        method.setAccessible(true);
        method.invoke(null, inTouchMode);
    }

    @Test
    public void firstButtonAPressInTouchModeActivatesShowPcScreenAndGuideOpensMenu() throws Exception {
        setTouchMode(true);
        try {
            InputSource.remember(InputSource.NONE);
            ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup();
            AtomicInteger cancelled = new AtomicInteger();
            AtomicInteger shown = new AtomicInteger();
            AtomicInteger menu = new AtomicInteger();
            ConnectingScreen screen = ConnectingScreen.show(controller.get(), "Racing Game", "PC", "Starting", null, cancelled::incrementAndGet);
            screen.showCurtain("Starting", null, null, shown::incrementAndGet);
            screen.setOnMenuListener(menu::incrementAndGet);
            android.app.Dialog dialog = screen.dialog();
            ShadowLooper.idleMainLooper();
            assertNull("touch launch leaves focus unset until controller presses A", dialog.getCurrentFocus());

            dialog.dispatchKeyEvent(new android.view.KeyEvent(0, 0, android.view.KeyEvent.ACTION_DOWN, android.view.KeyEvent.KEYCODE_BUTTON_A, 0, 0, 1, 0, 0, android.view.InputDevice.SOURCE_GAMEPAD));
            dialog.dispatchKeyEvent(new android.view.KeyEvent(0, 10, android.view.KeyEvent.ACTION_UP, android.view.KeyEvent.KEYCODE_BUTTON_A, 0, 0, 1, 0, 0, android.view.InputDevice.SOURCE_GAMEPAD));
            ShadowLooper.idleMainLooper();
            assertEquals("first A press in touch mode activates Show PC screen", 1, shown.get());

            dialog.dispatchKeyEvent(new android.view.KeyEvent(0, 20, android.view.KeyEvent.ACTION_DOWN, android.view.KeyEvent.KEYCODE_BUTTON_MODE, 0, 0, 1, 0, 0, android.view.InputDevice.SOURCE_GAMEPAD));
            dialog.dispatchKeyEvent(new android.view.KeyEvent(0, 30, android.view.KeyEvent.ACTION_UP, android.view.KeyEvent.KEYCODE_BUTTON_MODE, 0, 0, 1, 0, 0, android.view.InputDevice.SOURCE_GAMEPAD));
            ShadowLooper.idleMainLooper();
            assertEquals("Guide opens Control Center over Launch Curtain", 1, menu.get());
            controller.pause().stop().destroy();
        } finally {
            setTouchMode(false);
        }
    }

    private static Rect visibleButton(View button) {
        Rect bounds = new Rect();
        assertTrue(button.getGlobalVisibleRect(bounds));
        assertEquals(button.getWidth(), bounds.width());
        assertEquals(button.getHeight(), bounds.height());
        assertTrue(button.getHeight() >= button.getResources().getDimensionPixelSize(R.dimen.touch_target));
        return bounds;
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Config(qualifiers = "de-w360dp-h640dp-port-notnight-xhdpi")
    public void narrowDayPhoneKeepsTranslatedActionsSeparateAndRecoveryInView() {
        RuntimeEnvironment.setFontScale(2f);
        InputSource.remember(InputSource.REMOTE);
        try (var controller = Robolectric.buildActivity(Stream.class).setup().visible()) {
            Activity activity = controller.get();
            ConnectingScreen launch = ConnectingScreen.show(activity, "Racing Game", "Living room PC",
                    activity.getString(R.string.launch_curtain_opening), null, () -> { });
            launch.showCurtain(null, activity.getString(R.string.launch_curtain_sign_in_any), "Racing Game", () -> { });
            ShadowLooper.idleMainLooper();
            Rect show = visibleButton(launch.dialog().findViewById(R.id.conn_show_screen));
            Rect cancel = visibleButton(launch.dialog().findViewById(R.id.conn_cancel));
            assertTrue(show.bottom < cancel.top);
            assertEquals(View.GONE, launch.dialog().findViewById(R.id.conn_attention_title).getVisibility());
            launch.dismiss();

            ConnectingScreen failed = ConnectingScreen.failure(activity, "Racing Game", "Living room PC", null,
                    activity.getString(R.string.conn_terminated_title),
                    activity.getString(R.string.lost_connection) + "\n\n" + activity.getString(R.string.stream_recovery_stopped),
                    new ConnectingScreen.Failure() {
                        @Override public int retryLabel() { return R.string.stream_reconnect; }
                        @Override public void onTryAgain() { }
                        @Override public void onBack() { }
                        @Override public CharSequence testNetwork() { return null; }
                    });
            failed.showFailure();
            ShadowLooper.idleMainLooper();
            ScrollView scroll = failed.dialog().findViewById(R.id.conn_error_scroll);
            assertEquals(AppTheme.Look.NIGHT, AppTheme.look(scroll.getContext()));
            assertTrue(scroll.getClipToPadding());
            assertEquals("the reason and the action are both visible from the top", 0, scroll.getScrollY());
            View retry = failed.dialog().findViewById(R.id.conn_retry);
            assertTrue("the remote starts on reconnect", retry.hasFocus());
            visibleButton(retry);
            failed.dismiss();
        } finally {
            RuntimeEnvironment.setFontScale(1f);
            InputSource.remember(InputSource.NONE);
        }
    }

    static ConnectingScreen blockedStart(Activity activity, boolean settings) {
        return ConnectingScreen.failure(activity, "Racing Game", "Living room PC", null,
                activity.getString(R.string.conn_error_title),
                activity.getString(settings ? R.string.startup_device_resolution_unsupported : R.string.startup_not_paired),
                new ConnectingScreen.Failure() {
                    @Override public int retryLabel() { return 0; }
                    @Override public boolean offerNetworkTest() { return false; }
                    @Override public void onTryAgain() { throw new AssertionError(); }
                    @Override public void onBack() { }
                    @Override public CharSequence testNetwork() { throw new AssertionError(); }
                    @Override public CharSequence streamSettings() {
                        return settings ? ConnectingScreen.settingsLine(activity, 5120, 2880, 60, 20000) : null;
                    }
                });
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Config(qualifiers = "de-w851dp-h393dp-land-night-xhdpi")
    public void permanentBlockersKeepInstructionsAndTheirOnlyActionReachableWithAKeyboard() {
        RuntimeEnvironment.setFontScale(2f);
        InputSource.remember(InputSource.KEYBOARD);
        try (var controller = Robolectric.buildActivity(Stream.class).setup().visible()) {
            Activity activity = controller.get();
            for (boolean settings : new boolean[] {false, true}) {
                String reason = activity.getString(settings ? R.string.startup_device_resolution_unsupported : R.string.startup_not_paired);
                ConnectingScreen failed = blockedStart(activity, settings);
                failed.showFailure();
                ShadowLooper.idleMainLooper();
                View action = failed.dialog().findViewById(settings ? R.id.conn_settings : R.id.conn_back);
                assertTrue(action.hasFocus());
                visibleButton(action);
                visibleButton(failed.dialog().findViewById(R.id.conn_back));
                ScrollView scroll = failed.dialog().findViewById(R.id.conn_error_scroll);
                assertEquals(settings ? "Stream settings" : "Back", 0, scroll.getScrollY());
                assertEquals(reason, text(failed.dialog(), R.id.conn_error_message));
                failed.dismiss();
            }
        } finally {
            RuntimeEnvironment.setFontScale(1f);
            InputSource.remember(InputSource.NONE);
        }
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Config(qualifiers = "de-w851dp-h393dp-land-night-xhdpi")
    public void dpadScrollsLongInstructionsWithoutLosingTheFocusedAction() {
        RuntimeEnvironment.setFontScale(2f);
        InputSource.remember(InputSource.PAD);
        try (var controller = Robolectric.buildActivity(Stream.class).setup().visible()) {
            Activity activity = controller.get();
            ConnectingScreen screen = ConnectingScreen.show(activity, "Racing Game", "PC",
                    activity.getString(R.string.launch_curtain_opening), null, () -> { });
            String attention = activity.getString(R.string.launch_curtain_sign_in_any);
            screen.showCurtain(null, attention, "Login window\nAccount settings", () -> { });
            ShadowLooper.idleMainLooper(650, java.util.concurrent.TimeUnit.MILLISECONDS);
            View show = screen.dialog().findViewById(R.id.conn_show_screen);
            View cancel = screen.dialog().findViewById(R.id.conn_cancel);
            assertTrue(visibleButton(show).right < visibleButton(cancel).left);
            assertTrue(show.hasFocus());
            ScrollView text = screen.dialog().findViewById(R.id.conn_text_scroll);
            text.setSmoothScrollingEnabled(false);
            assertTrue(text.canScrollVertically(1));
            screen.dialog().dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DPAD_DOWN));
            assertTrue(text.getScrollY() > 0);
            assertTrue(show.hasFocus());
            assertTrue(cancel.requestFocus());
            screen.showCurtain(null, attention, "Login window", () -> { });
            ShadowLooper.idleMainLooper();
            assertTrue("a changing window title must not take focus", cancel.hasFocus());
            screen.dismiss();
        } finally {
            RuntimeEnvironment.setFontScale(1f);
            InputSource.remember(InputSource.NONE);
        }
    }

    /** nightjar#7: Cancel button's focus ring/halo must not be clipped by its parent containers in portrait or TV landscape. */
    @Test
    @Config(qualifiers = "w411dp-h891dp-port-xxhdpi")
    public void cancelButtonContainersDisableClippingInPortrait() {
        assertCancelAncestorsUnclipped();
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television-xhdpi")
    public void cancelButtonContainersDisableClippingOnTvLandscape() {
        assertCancelAncestorsUnclipped();
    }

    private void assertCancelAncestorsUnclipped() {
        ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup();
        try {
            ConnectingScreen screen = ConnectingScreen.show(controller.get(), "Racing Game", "PC", "Connecting", null, () -> { });
            android.app.Dialog dialog = screen.dialog();
            ShadowLooper.idleMainLooper();
            View cancel = dialog.findViewById(R.id.conn_cancel);
            View host = dialog.findViewById(R.id.conn_host);
            assertNotNull(cancel);
            assertNotNull(host);
            android.view.ViewParent parent = cancel.getParent();
            while (parent instanceof android.view.ViewGroup) {
                android.view.ViewGroup group = (android.view.ViewGroup) parent;
                assertFalse(group.getClass().getSimpleName() + " must not clip children", group.getClipChildren());
                assertFalse(group.getClass().getSimpleName() + " must not clip to padding", group.getClipToPadding());
                if (group == host) break;
                parent = group.getParent();
            }
            screen.dismiss();
        } finally {
            controller.pause().stop().destroy();
        }
    }

    /** AAU-27: ConnectingScreen returns null on finishing activities and ignores async UI updates once dismissed or finishing. */
    @Test
    public void asyncUiUpdatesGuardAgainstDismissedAndFinishingActivity() {
        ActivityController<Stream> controller = Robolectric.buildActivity(Stream.class).setup();
        Stream activity = controller.get();
        ConnectingScreen screen = ConnectingScreen.show(activity, "Racing Game", "PC", "Connecting", "Init", () -> { });
        assertNotNull(screen);
        screen.dismiss();
        ShadowLooper.idleMainLooper();
        screen.setWord("AfterDismiss");
        screen.setDetail("AfterDismissDetail");
        screen.showFailure();
        ShadowLooper.idleMainLooper();
        assertFalse(screen.dialog().isShowing());

        activity.finish();
        assertNull("failure returns null when activity is finishing", ConnectingScreen.failure(activity, "Game", "PC",
                null, "Err", "Msg", new ConnectingScreen.Failure() {
                    @Override public void onTryAgain() { }
                    @Override public CharSequence testNetwork() { return ""; }
                    @Override public void onBack() { }
                }));
        controller.pause().stop().destroy();
    }
}
