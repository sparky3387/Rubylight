/**
 * Unit tests for Nightjar Android 8.0 Control Center features: Live Privacy Curtain, In-Stream
 * Local Audio Volume & Quick Mute (on every host), Live Monitor Switcher, and In-Stream Screenshot.
 */
package com.limelight.ui;

import static com.limelight.ui.ControlCenterTest.HANDHELD;
import static com.limelight.ui.ControlCenterTest.TELEVISION;
import static com.limelight.ui.ControlCenterTest.forgetDevice;
import static com.limelight.ui.ControlCenterTest.layOut;
import static com.limelight.ui.ControlCenterTest.open;
import static com.limelight.ui.ControlCenterTest.quietDevice;
import static com.limelight.ui.StreamMenu.Item.PRIVACY_CURTAIN;
import static com.limelight.ui.StreamMenu.Item.SCREENSHOT;
import static com.limelight.ui.StreamMenu.Item.STREAM_MUTE;
import static com.limelight.ui.StreamMenu.Item.SWITCH_DISPLAY;
import static com.limelight.ui.StreamMenuTestSupport.options;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.app.Activity;
import android.app.Application;
import android.view.KeyEvent;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.KnownCapabilities;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nativeapi.NativeDisplays;
import com.limelight.nativeapi.NativePrivacyCurtain;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.nvstream.jni.Json;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.GraphicsMode;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class, qualifiers = HANDHELD)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
public class ControlCenter80FeaturesTest {

    @Before
    public void setUp() {
        quietDevice();
        KnownCapabilities.clear();
    }

    @After
    public void tearDown() {
        KnownCapabilities.clear();
        forgetDevice();
    }

    private static NativeApiClient recordCapabilities(ComputerDetails host, String... features) throws Exception {
        StringBuilder feat = new StringBuilder();
        for (int i = 0; i < features.length; i++) {
            if (i > 0) feat.append(',');
            feat.append('"').append(features[i]).append('"');
        }
        String capsReply = NativeApiFixtures.ok("{\"api_version\":1,\"host\":{\"version\":\"3.8.0\","
                + "\"name\":\"PC\",\"unique_id\":\"U\"},\"features\":[" + feat + "],"
                + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":false}}");
        NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
        transport.reply(host.uuid, "capabilities", capsReply);
        HostEndpoint endpoint = new HostEndpoint(host.uuid, "127.0.0.1", 47989, 47984,
                "pem", "uid", new byte[1], new byte[1]);
        NativeApiClient client = new NativeApiClient(transport, endpoint);
        client.capabilities();
        return client;
    }

    @Test
    public void privacyCurtainIsCapabilityGatedCyclesOffBlankPosterAndUpdatesInPlace() throws Exception {
        ComputerDetails sunshine = NativeApiFixtures.classicHost("sunshine", "Sunshine");
        assertFalse("Sunshine never offers privacy curtain", NativePrivacyCurtain.hostOffers(sunshine));

        ComputerDetails nativeWithout = NativeApiFixtures.nativeHost("no-curtain", "Native PC", true);
        recordCapabilities(nativeWithout);
        assertFalse("Host without session.privacy_curtain must not offer privacy curtain",
                NativePrivacyCurtain.hostOffers(nativeWithout));

        ComputerDetails nativeWith = NativeApiFixtures.nativeHost("with-curtain", "Privacy PC", true);
        recordCapabilities(nativeWith, "session.privacy_curtain");
        assertTrue("Host advertising session.privacy_curtain offers privacy curtain",
                NativePrivacyCurtain.hostOffers(nativeWith));

        // Verify NativeApiClient request/response contract and Off -> Blank -> Poster -> Off cycle.
        NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
        transport.reply(nativeWith.uuid, "session.privacy_curtain", NativeApiFixtures.ok(
                "{\"mode\":\"off\",\"active\":false,\"emergency_dismissed\":false,\"can_toggle\":true,\"monitors_covered\":0}"));
        transport.reply(nativeWith.uuid, "session.privacy_curtain.set", NativeApiFixtures.ok(
                "{\"mode\":\"blank\",\"active\":true,\"emergency_dismissed\":false,\"can_toggle\":true,\"monitors_covered\":1}"));
        HostEndpoint endpoint = new HostEndpoint(nativeWith.uuid, "127.0.0.1", 47989, 47984,
                "pem", "uid", new byte[1], new byte[1]);
        NativeApiClient client = new NativeApiClient(transport, endpoint);
        NativePrivacyCurtain.Status initial = client.privacyCurtain();
        assertEquals(NativePrivacyCurtain.Mode.OFF, initial.mode);
        assertTrue(initial.canToggle);
        assertEquals(NativePrivacyCurtain.Mode.BLANK, initial.mode.next());
        assertEquals(NativePrivacyCurtain.Mode.POSTER, NativePrivacyCurtain.Mode.BLANK.next());
        assertEquals(NativePrivacyCurtain.Mode.OFF, NativePrivacyCurtain.Mode.POSTER.next());

        NativePrivacyCurtain.Status updated = client.setPrivacyCurtain(NativePrivacyCurtain.Mode.BLANK);
        assertEquals(NativePrivacyCurtain.Mode.BLANK, updated.mode);
        assertTrue(updated.active);
        assertEquals("{\"mode\":\"blank\"}", transport.arguments.get(1));

        // Verify Control Center Controls & PC card updates in place and keeps menu open on click.
        try (var controller = Robolectric.buildActivity(Activity.class).setup().visible()) {
            Activity activity = controller.get();
            StreamMenu.Options state = options(nativeWith, NvApp.Role.STREAM);
            state.privacyCurtainOffered = true;
            state.privacyCurtainStatus = initial;
            List<StreamMenu.Item> chosen = new ArrayList<>();
            StreamMenu menu = open(activity, state, chosen, null);
            layOut(activity, menu);

            MaterialButton tile = menu.reveal(PRIVACY_CURTAIN);
            assertNotNull("Privacy curtain card rendered on Controls & PC tab", tile);
            assertEquals(ControlCenterModel.CONTROLS_PC, menu.module());
            int minTouch = activity.getResources().getDimensionPixelSize(R.dimen.nj_size_touch_min);
            assertTrue("Privacy curtain tile meets >=48dp touch floor", tile.getMinimumHeight() >= minTouch);
            assertFalse(tile.isChecked());
            assertTrue(tile.getText().toString().contains("Off"));

            // Simulate clicking -> cycles state in place without closing menu.
            state.privacyCurtainStatus = updated;
            tile.performClick();
            assertEquals(Collections.singletonList(PRIVACY_CURTAIN), chosen);
            assertTrue("Control Center stays open while cycling privacy curtain", menu.sheet().isShowing());
            assertTrue("Active blank curtain highlights card", tile.isChecked());
            assertTrue(tile.getText().toString().contains("Blank"));
            menu.sheet().dismiss();
        }
    }

    @Test
    public void localVolumeAndMuteAppearOnEveryHostIncludingStockSunshineWithDpadSupport() throws Exception {
        try (var controller = Robolectric.buildActivity(Activity.class).setup().visible()) {
            Activity activity = controller.get();
            ComputerDetails sunshine = NativeApiFixtures.classicHost("sunshine-audio", "Sunshine");
            StreamMenu.Options state = options(sunshine, NvApp.Role.STREAM);
            AtomicInteger volumePct = new AtomicInteger(80);
            AtomicBoolean muted = new AtomicBoolean(false);
            state.streamVolumePct = volumePct.get();
            state.streamAudioMuted = muted.get();
            state.streamMuteAvailable = true;
            state.streamVolumeChange = pct -> {
                volumePct.set(pct);
                state.streamVolumePct = pct;
                if (pct > 0 && muted.get()) {
                    muted.set(false);
                    state.streamAudioMuted = false;
                }
            };

            List<StreamMenu.Item> chosen = new ArrayList<>();
            StreamMenu menu = open(activity, state, chosen, null);
            layOut(activity, menu);

            assertTrue("Audio tab appears even on stock Sunshine without mic or host audio",
                    menu.modules().contains(ControlCenterModel.AUDIO));
            // Stepping with R2 reaches Audio cleanly without skipping over it.
            menu.step(true);
            assertEquals(ControlCenterModel.PICTURE, menu.module());
            menu.step(true);
            assertEquals(ControlCenterModel.AUDIO, menu.module());

            MaterialButton muteBtn = menu.row(STREAM_MUTE);
            StepSlider volSlider = menu.volumeSlider();
            assertNotNull("Mute audio card present on Audio tab", muteBtn);
            assertNotNull("Stream volume slider present on Audio tab", volSlider);
            assertEquals(100, volSlider.getMax());
            assertEquals(5, volSlider.getKeyStep());
            assertEquals(80, volSlider.getPosition());
            int minTouch = activity.getResources().getDimensionPixelSize(R.dimen.nj_size_touch_min);
            assertTrue("Mute card meets >=48dp touch floor", muteBtn.getMinimumHeight() >= minTouch);

            // Toggle Mute keeps menu open and updates card state in place.
            muted.set(true);
            state.streamAudioMuted = true;
            muteBtn.performClick();
            assertEquals(Collections.singletonList(STREAM_MUTE), chosen);
            assertTrue(menu.sheet().isShowing());
            assertTrue("Mute card is checked when muted", muteBtn.isChecked());

            // TV D-pad Right steps slider by 5% and auto-unmutes cleanly.
            assertTrue(volSlider.onKeyDown(KeyEvent.KEYCODE_DPAD_RIGHT,
                    new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DPAD_RIGHT)));
            assertEquals(85, volumePct.get());
            assertEquals(85, volSlider.getPosition());
            assertFalse("Raising volume via D-pad auto-unmutes", muted.get());
            assertFalse(muteBtn.isChecked());
            menu.sheet().dismiss();
        }
    }

    @Test
    @Config(qualifiers = TELEVISION)
    public void monitorSwitcherIsCapabilityGatedAndHiddenUnlessEligibleWithAtLeastTwoDisplays() throws Exception {
        ComputerDetails sunshine = NativeApiFixtures.classicHost("sunshine-disp", "Sunshine");
        assertFalse(NativeDisplays.hostOffers(sunshine));

        ComputerDetails host = NativeApiFixtures.nativeHost("multi-disp", "Multi Monitor PC", true);
        recordCapabilities(host, "session.monitor_switch");
        assertTrue(NativeDisplays.hostOffers(host));

        NativeDisplays.Response oneDisplay = NativeDisplays.Response.parse(Json.parseObject(
                "{\"eligible\":true,\"current_display\":\"\\\\\\\\.\\\\DISPLAY1\",\"displays\":["
                        + "{\"index\":1,\"name\":\"\\\\\\\\.\\\\DISPLAY1\",\"width\":2560,\"height\":1440,\"primary\":true,\"current\":true}]}"));
        assertFalse("Single display must not show Switch display", oneDisplay.canSwitch());

        NativeDisplays.Response ineligible = NativeDisplays.Response.parse(Json.parseObject(
                "{\"eligible\":false,\"current_display\":\"\\\\\\\\.\\\\DISPLAY1\",\"displays\":["
                        + "{\"index\":1,\"name\":\"\\\\\\\\.\\\\DISPLAY1\",\"width\":2560,\"height\":1440,\"primary\":true,\"current\":true},"
                        + "{\"index\":2,\"name\":\"\\\\\\\\.\\\\DISPLAY2\",\"width\":1920,\"height\":1080,\"primary\":false,\"current\":false}]}"));
        assertFalse("Ineligible stream must not show Switch display", ineligible.canSwitch());

        String twoJson = "{\"eligible\":true,\"current_display\":\"\\\\\\\\.\\\\DISPLAY1\",\"displays\":["
                + "{\"index\":1,\"name\":\"\\\\\\\\.\\\\DISPLAY1\",\"friendly_name\":\"GPU\",\"width\":2560,\"height\":1440,\"primary\":true,\"current\":true},"
                + "{\"index\":2,\"name\":\"\\\\\\\\.\\\\DISPLAY2\",\"friendly_name\":\"GPU\",\"width\":1920,\"height\":1080,\"primary\":false,\"current\":false}]}";
        NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
        transport.reply(host.uuid, "session.displays", NativeApiFixtures.ok(twoJson));
        transport.reply(host.uuid, "session.displays.switch", NativeApiFixtures.ok(
                twoJson.replace("\"current_display\":\"\\\\\\\\.\\\\DISPLAY1\"", "\"current_display\":\"\\\\\\\\.\\\\DISPLAY2\"")
                        .replace("\"index\":1,\"name\":\"\\\\\\\\.\\\\DISPLAY1\",\"friendly_name\":\"GPU\",\"width\":2560,\"height\":1440,\"primary\":true,\"current\":true",
                                "\"index\":1,\"name\":\"\\\\\\\\.\\\\DISPLAY1\",\"friendly_name\":\"GPU\",\"width\":2560,\"height\":1440,\"primary\":true,\"current\":false")
                        .replace("\"index\":2,\"name\":\"\\\\\\\\.\\\\DISPLAY2\",\"friendly_name\":\"GPU\",\"width\":1920,\"height\":1080,\"primary\":false,\"current\":false",
                                "\"index\":2,\"name\":\"\\\\\\\\.\\\\DISPLAY2\",\"friendly_name\":\"GPU\",\"width\":1920,\"height\":1080,\"primary\":false,\"current\":true")));
        NativeApiClient client = new NativeApiClient(transport,
                new HostEndpoint(host.uuid, "127.0.0.1", 47989, 47984, "pem", "uid", new byte[1], new byte[1]));
        NativeDisplays.Response twoDisplays = client.sessionDisplays();
        assertTrue(twoDisplays.canSwitch());
        assertEquals(2, twoDisplays.displays.size());

        NativeDisplays.Response switched = client.switchSessionDisplay("\\\\.\\DISPLAY2");
        assertEquals("\\\\.\\DISPLAY2", switched.currentDisplay);
        assertEquals("{\"name\":\"\\\\\\\\.\\\\DISPLAY2\"}", transport.arguments.get(1));

        // Control Center Picture tab hides row for 1 display, reveals it dynamically for 2 eligible displays.
        try (var controller = Robolectric.buildActivity(Activity.class).setup().visible()) {
            Activity activity = controller.get();
            StreamMenu.Options state = options(host, NvApp.Role.STREAM);
            state.monitorDisplays = oneDisplay;
            List<StreamMenu.Item> chosen = new ArrayList<>();
            StreamMenu menu = open(activity, state, chosen, null);
            assertNull("Hidden with only 1 display", menu.reveal(SWITCH_DISPLAY));

            state.monitorDisplays = twoDisplays;
            menu.refresh();
            MaterialButton row = menu.reveal(SWITCH_DISPLAY);
            assertNotNull("Shown in Picture tab when eligible && displays.size() >= 2", row);
            assertEquals(ControlCenterModel.PICTURE, menu.module());
            int minTouch = activity.getResources().getDimensionPixelSize(R.dimen.nj_size_touch_min);
            assertTrue("Switch display row meets TV touch target floor", row.getMinimumHeight() >= minTouch);

            row.performClick();
            assertEquals(Collections.singletonList(SWITCH_DISPLAY), chosen);
            menu.sheet().dismiss();
        }
    }

    @Test
    public void screenshotCardRendersOnQuickTabAndDispatchesAction() throws Exception {
        try (var controller = Robolectric.buildActivity(Activity.class).setup().visible()) {
            Activity activity = controller.get();
            StreamMenu.Options state = options(NativeApiFixtures.classicHost("shot-host", "PC"), NvApp.Role.STREAM);
            state.screenshotAvailable = true;
            List<StreamMenu.Item> chosen = new ArrayList<>();
            StreamMenu menu = open(activity, state, chosen, null);
            layOut(activity, menu);

            MaterialButton card = menu.reveal(SCREENSHOT);
            assertNotNull("Screenshot card rendered on Quick tab", card);
            assertEquals(ControlCenterModel.QUICK, menu.module());
            int minTouch = activity.getResources().getDimensionPixelSize(R.dimen.nj_size_touch_min);
            assertTrue("Screenshot card meets >=48dp touch floor", card.getMinimumHeight() >= minTouch);
            card.performClick();
            assertEquals(Arrays.asList(SCREENSHOT), chosen);
            menu.sheet().dismiss();
        }
    }

    @Test
    @Config(qualifiers = "w640dp-h360dp-land-night-xxhdpi")
    public void captureAllFour80ControlCenterTabsForVisualReview() throws Exception {
        String outDir = System.getenv("NIGHTJAR_PREVIEW_OUTPUT");
        if (outDir == null || outDir.isBlank()) return;
        java.io.File dir = ScreenShots.directory("cc-80");
        ComputerDetails host = NativeApiFixtures.nativeHost("vis-host", "Studio PC", true);
        recordCapabilities(host, "session.privacy_curtain", "session.monitor_switch");
        NativeDisplays.Response displays = NativeDisplays.Response.parse(Json.parseObject(
                "{\"eligible\":true,\"current_display\":\"\\\\\\\\.\\\\DISPLAY1\",\"displays\":["
                        + "{\"index\":1,\"name\":\"\\\\\\\\.\\\\DISPLAY1\",\"friendly_name\":\"GPU\",\"width\":2560,\"height\":1440,\"primary\":true,\"current\":true},"
                        + "{\"index\":2,\"name\":\"\\\\\\\\.\\\\DISPLAY2\",\"friendly_name\":\"GPU\",\"width\":1920,\"height\":1080,\"primary\":false,\"current\":false}]}"));
        try (var controller = Robolectric.buildActivity(Activity.class).setup().visible()) {
            Activity activity = controller.get();
            StreamMenu.Options state = ControlCenterTest.everything(NvApp.Role.STREAM);
            state.screenshotAvailable = true;
            state.streamVolumePct = 75;
            state.streamAudioMuted = false;
            state.streamMuteAvailable = true;
            state.streamVolumeChange = pct -> { };
            state.monitorDisplays = displays;
            state.privacyCurtainOffered = true;
            state.privacyCurtainStatus = new NativePrivacyCurtain.Status(
                    NativePrivacyCurtain.Mode.BLANK, true, false, true, 1);

            StreamMenu menu = open(activity, state, new ArrayList<>(), null);
            android.util.DisplayMetrics dm = activity.getResources().getDisplayMetrics();
            for (String tab : Arrays.asList(ControlCenterModel.QUICK, ControlCenterModel.PICTURE,
                    ControlCenterModel.AUDIO, ControlCenterModel.CONTROLS_PC)) {
                menu.select(tab);
                ScreenShots.capture(activity, menu.sheet(), dm.widthPixels, dm.heightPixels,
                        new java.io.File(dir, "handheld-" + tab + ".png"));
            }
            menu.sheet().dismiss();
        }
    }

    @Test
    @Config(qualifiers = TELEVISION)
    public void captureTvAudioAndPictureHighContrastForVisualReview() throws Exception {
        String outDir = System.getenv("NIGHTJAR_PREVIEW_OUTPUT");
        if (outDir == null || outDir.isBlank()) return;
        java.io.File dir = ScreenShots.directory("cc-80");
        android.preference.PreferenceManager.getDefaultSharedPreferences(org.robolectric.RuntimeEnvironment.getApplication())
                .edit().putBoolean(AppTheme.HIGH_CONTRAST, true).commit();
        try (var controller = Robolectric.buildActivity(Activity.class).setup().visible()) {
            Activity activity = controller.get();
            StreamMenu.Options state = ControlCenterTest.everything(NvApp.Role.STREAM);
            state.streamVolumePct = 60;
            state.streamAudioMuted = true;
            state.streamMuteAvailable = true;
            state.streamVolumeChange = pct -> { };
            state.privacyCurtainOffered = true;
            state.privacyCurtainStatus = new NativePrivacyCurtain.Status(
                    NativePrivacyCurtain.Mode.POSTER, true, false, true, 2);

            StreamMenu menu = open(activity, state, new ArrayList<>(), null);
            android.util.DisplayMetrics dm = activity.getResources().getDisplayMetrics();
            menu.select(ControlCenterModel.AUDIO);
            ScreenShots.capture(activity, menu.sheet(), dm.widthPixels, dm.heightPixels,
                    new java.io.File(dir, "tv-hc-audio.png"));
            menu.select(ControlCenterModel.CONTROLS_PC);
            ScreenShots.capture(activity, menu.sheet(), dm.widthPixels, dm.heightPixels,
                    new java.io.File(dir, "tv-hc-controls-pc.png"));
            menu.sheet().dismiss();
        }
    }

    @Test
    public void privacyCurtainUnknownIsDisabledAndUnreadIsRetryable() throws Exception {
        ComputerDetails host = NativeApiFixtures.nativeHost("curtain-sync", "Privacy PC", true);
        recordCapabilities(host, "session.privacy_curtain");
        try (var controller = Robolectric.buildActivity(Activity.class).setup().visible()) {
            Activity activity = controller.get();
            StreamMenu.Options state = options(host, NvApp.Role.STREAM);
            state.privacyCurtainOffered = true;
            state.privacyCurtainStatus = null;
            state.privacyCurtainUnread = false;

            StreamMenu menu = open(activity, state, new ArrayList<>(), null);
            layOut(activity, menu);
            MaterialButton tile = menu.reveal(PRIVACY_CURTAIN);
            assertNotNull(tile);
            assertFalse("Unknown checking curtain state must disable writes", tile.isEnabled());
            assertTrue(tile.getText().toString().contains(
                    activity.getString(R.string.stream_privacy_curtain_checking)));

            // Failed status read shows retryable error state and re-enables tap to retry read.
            state.privacyCurtainUnread = true;
            menu.refresh();
            assertTrue("Unread curtain state must stay clickable to retry read", tile.isEnabled());
            assertTrue(tile.getText().toString().contains(
                    activity.getString(R.string.stream_privacy_curtain_unread)));
            menu.sheet().dismiss();
        }
    }

    @Test
    public void passthroughDisablesVolumeSliderWhileKeepingMuteWorkingAndLiveSliderUsesLiveMuteState() {
        try (var controller = Robolectric.buildActivity(Activity.class).setup().visible()) {
            Activity activity = controller.get();
            ComputerDetails sunshine = NativeApiFixtures.classicHost("passthrough-audio", "Sunshine");

            // 1. Passthrough disables the volume slider while Mute remains enabled and functional.
            StreamMenu.Options passthrough = options(sunshine, NvApp.Role.STREAM);
            passthrough.streamMuteAvailable = true;
            passthrough.streamVolumeSupported = false;
            passthrough.streamAudioMuted = false;
            passthrough.streamVolumePct = 100;
            passthrough.streamVolumeChange = pct -> { };
            StreamMenu ptMenu = open(activity, passthrough, new ArrayList<>(), null);
            layOut(activity, ptMenu);
            ptMenu.select(ControlCenterModel.AUDIO);
            MaterialButton ptMute = ptMenu.row(STREAM_MUTE);
            StepSlider ptSlider = ptMenu.volumeSlider();
            assertNotNull(ptMute);
            assertNotNull(ptSlider);
            assertTrue("Mute card must remain enabled during passthrough", ptMute.isEnabled());
            assertFalse("Volume slider must be disabled during passthrough", ptSlider.isEnabled());
            ptMenu.sheet().dismiss();

            // 2. Stale Options mute snapshot bug: toggling Mute card ON after open then setting
            // volume slider to 0 must reflect the LIVE mute card state ("Muted", not "0%").
            StreamMenu.Options live = options(sunshine, NvApp.Role.STREAM);
            live.streamMuteAvailable = true;
            live.streamVolumeSupported = true;
            live.streamAudioMuted = false;
            live.streamVolumePct = 50;
            live.streamVolumeChange = pct -> live.streamVolumePct = pct;
            StreamMenu liveMenu = open(activity, live, new ArrayList<>(), null);
            layOut(activity, liveMenu);
            liveMenu.select(ControlCenterModel.AUDIO);
            MaterialButton muteCard = liveMenu.row(STREAM_MUTE);
            StepSlider volSlider = liveMenu.volumeSlider();
            assertNotNull(muteCard);
            assertNotNull(volSlider);

            // Toggle mute ON via live state refresh (does not rebuild the page).
            live.streamAudioMuted = true;
            liveMenu.refresh();
            assertTrue(muteCard.isChecked());

            // Drag slider to 0 while muted: live mute state keeps showing "Muted".
            volSlider.setPosition(0);
            org.robolectric.util.ReflectionHelpers.<StepSlider.OnPositionChangeListener>getField(
                    volSlider, "listener").onPositionChanged(volSlider, 0);
            StreamMenuModulePage page = org.robolectric.util.ReflectionHelpers.getField(liveMenu, "modulePage");
            android.widget.TextView shown = org.robolectric.util.ReflectionHelpers.getField(page, "volumeShown");
            assertEquals(activity.getString(R.string.stream_audio_muted), shown.getText().toString());
            liveMenu.sheet().dismiss();
        }
    }
}
