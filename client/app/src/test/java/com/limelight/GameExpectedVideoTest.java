package com.limelight;

import static org.junit.Assert.*;

import android.app.Application;
import android.content.Intent;
import android.os.Handler;

import com.limelight.binding.video.HdrPolicy;
import com.limelight.nvstream.NvConnection;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.preferences.PreferenceConfiguration;
import com.limelight.ui.StreamMessages;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.util.List;

/**
 * The Game-level wiring of the refresh switch monitor and the HDR status line. Neither has run on a
 * phone with several refresh rates or an HDR panel; see docs/expected-refresh-switch.md and
 * docs/expected-hdr10.md.
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class)
public class GameExpectedVideoTest {
    private static Game game() {
        Game game = Robolectric.buildActivity(Game.class).get();
        game.setIntent(new Intent().putExtra(Game.EXTRA_PC_UUID, "pc"));
        return game;
    }

    private static int count(List<String> notes, String text) {
        int n = 0;
        for (String note : notes) if (note.equals(text)) n++;
        return n;
    }

    @Test public void aRefusedHdrRequestShowsOnTheStatusLineExactlyOnce() {
        Game game = game();
        StreamMessages messages = ReflectionHelpers.getField(game, "messages");
        ReflectionHelpers.setField(game, "streamHdr", false);

        ReflectionHelpers.callInstanceMethod(game.overlays, "refuseHdr",
                ReflectionHelpers.ClassParameter.from(HdrPolicy.Refusal.class, HdrPolicy.Refusal.DISPLAY_WITHOUT_HDR10));
        // The poll runs every second for the rest of the stream; it must not add the refusal again.
        for (int i = 0; i < 3; i++) ReflectionHelpers.callInstanceMethod(game.videoOutput, "checkHdrStatus");

        String text = game.getString(R.string.stream_hdr_display_unsupported);
        assertEquals(1, count(messages.notes(), text));
        assertEquals(1, messages.notes().size());
    }

    @Test public void everyRefusalReasonNotesItsOwnTextOnce() {
        for (HdrPolicy.Refusal refusal : new HdrPolicy.Refusal[] {HdrPolicy.Refusal.MODE_WITHOUT_HDR10, HdrPolicy.Refusal.DECODER_WITHOUT_HDR10,
                HdrPolicy.Refusal.DISPLAY_WITHOUT_HDR10, HdrPolicy.Refusal.HLG_NEEDS_DIRECT_OUTPUT}) {
            Game game = game();
            StreamMessages messages = ReflectionHelpers.getField(game, "messages");
            ReflectionHelpers.callInstanceMethod(game.overlays, "refuseHdr",
                    ReflectionHelpers.ClassParameter.from(HdrPolicy.Refusal.class, refusal));
            ReflectionHelpers.callInstanceMethod(game.videoOutput, "checkHdrStatus");
            assertEquals(refusal.toString(), 1, messages.notes().size());
        }
    }

    @Test public void anHlgOnlyScreenNamesItsOwnRefusalAndAPqStream() {
        Game game = game();
        StreamMessages messages = ReflectionHelpers.getField(game, "messages");
        ReflectionHelpers.callInstanceMethod(game.overlays, "refuseHdr", ReflectionHelpers.ClassParameter.from(
                HdrPolicy.Refusal.class, HdrPolicy.Refusal.HLG_NEEDS_DIRECT_OUTPUT));
        assertEquals(1, count(messages.notes(), game.getString(R.string.stream_hdr_hlg_needs_direct_output)));
        assertEquals(R.string.stream_hdr_pq_on_hlg_screen, Game.hdrStatusText(HdrPolicy.Status.PQ_ON_HLG_SCREEN));
    }

    @Test public void theVulkanRendererNamesHdrItShowsAsSdrAndWhatItLeavesOut() {
        Game game = game();
        assertEquals(R.string.stream_hdr_vulkan_shown_as_sdr, Game.hdrStatusText(HdrPolicy.Status.SHOWN_AS_SDR));
        assertEquals("HLG shown as SDR: the display refused HDR from “Render through Vulkan”.",
                game.getString(Game.hdrStatusText(HdrPolicy.Status.SHOWN_AS_SDR), "HLG"));
        assertEquals(R.string.stream_hdr_vulkan_no_dolby_vision,
                Game.vulkanHdrLimitText(com.limelight.binding.video.HdrFormatPolicy.DrawnLimit.DOLBY_VISION, false));
        // Frame Warp brings the renderer with "Render through Vulkan" off: the words name it instead.
        assertEquals("Dolby Vision needs Frame Warp off, so the stream is HDR10.", game.getString(
                Game.vulkanHdrLimitText(com.limelight.binding.video.HdrFormatPolicy.DrawnLimit.DOLBY_VISION, true)));
        // HDR10+ is left out only when the window refuses it (Game.checkHdrStatus).
        assertEquals("HDR10+ is not passed on with “Render through Vulkan” on this Android version, so the stream is "
                + "HDR10 without it.", game.getString(R.string.stream_hdr_vulkan_no_hdr10_plus));
        assertEquals(0, Game.vulkanHdrLimitText(com.limelight.binding.video.HdrFormatPolicy.DrawnLimit.NONE, false));
        assertEquals(0, Game.vulkanHdrLimitText(com.limelight.binding.video.HdrFormatPolicy.DrawnLimit.NONE, true));
    }

    @Test public void pyroWaveNamesWhatItLeavesOutAndTheHostUpdateForHlg() {
        Game game = game();
        assertEquals("Dolby Vision needs HEVC or AV1, so PyroWave streams HLG.", game.getString(
                Game.pyroWaveHdrLimitText(com.limelight.binding.video.HdrFormatPolicy.DrawnLimit.DOLBY_VISION), "HLG"));
        assertEquals("Dolby Vision needs HEVC or AV1, so PyroWave streams HDR10.", game.getString(
                Game.pyroWaveHdrLimitText(com.limelight.binding.video.HdrFormatPolicy.DrawnLimit.DOLBY_VISION), "HDR10"));
        assertEquals(R.string.stream_hdr_pyrowave_no_hdr10_plus,
                Game.pyroWaveHdrLimitText(com.limelight.binding.video.HdrFormatPolicy.DrawnLimit.HDR10_PLUS));
        assertEquals(0, Game.pyroWaveHdrLimitText(com.limelight.binding.video.HdrFormatPolicy.DrawnLimit.NONE));
        assertEquals(R.string.stream_hdr_pq_on_hlg_screen_host_update,
                Game.hdrStatusText(HdrPolicy.Status.PQ_ON_HLG_SCREEN, true, false));
        assertEquals(R.string.stream_hdr_pq_on_hlg_screen,
                Game.hdrStatusText(HdrPolicy.Status.PQ_ON_HLG_SCREEN, false, false));
        // The update words replace only the HLG-screen text.
        assertEquals(R.string.stream_hdr_host_sdr, Game.hdrStatusText(HdrPolicy.Status.HOST_SDR, true, false));
        assertEquals(0, Game.hdrStatusText(HdrPolicy.Status.QUIET, true, false));
    }

    @Test public void anHlgOnlyScreenWhoseWindowRefusedHlgSaysSo() {
        assertEquals(R.string.stream_hdr_pq_on_hlg_screen_display_refused,
                Game.hdrStatusText(HdrPolicy.Status.PQ_ON_HLG_SCREEN, false, true));
        assertEquals(R.string.stream_hdr_host_sdr, Game.hdrStatusText(HdrPolicy.Status.HOST_SDR, false, true));
        assertEquals(0, Game.hdrStatusText(HdrPolicy.Status.QUIET, false, true));
    }

    @Test public void theRefreshSwitchPollIsPostedOnConnectAndRemovedOnTeardown() {
        Game game = game();
        Handler handler = ReflectionHelpers.getField(game, "bitrateHandler");
        Runnable poll = ReflectionHelpers.getField(game.videoOutput, "pollRefreshSwitch");
        assertFalse(handler.hasCallbacks(poll));

        ReflectionHelpers.callInstanceMethod(game.videoOutput, "startRefreshSwitchPolling");
        assertTrue("Posted when the stream connects", handler.hasCallbacks(poll));
        // A second connect (recovery) must not leave two polls running.
        ReflectionHelpers.callInstanceMethod(game.videoOutput, "startRefreshSwitchPolling");
        assertTrue(handler.hasCallbacks(poll));

        ReflectionHelpers.setField(game, "prefConfig", new PreferenceConfiguration());
        ReflectionHelpers.setField(game, "app", new NvApp("Game", 73, false));
        ReflectionHelpers.setField(game, "conn", new NvConnection(null,
                new ComputerDetails.AddressTuple("192.0.2.1", 47989), 47984, "test",
                new StreamConfiguration.Builder().build(), null, null) {
            @Override public void stop() {}
        });
        ReflectionHelpers.callInstanceMethod(game.streamConnection, "stopConnection");
        assertFalse("Removed when the stream stops", handler.hasCallbacks(poll));
    }

    @Test public void tearingDownClearsTheRefreshAndHdrStatusLines() {
        Game game = game();
        StreamMessages messages = ReflectionHelpers.getField(game, "messages");
        messages.status("refresh", "stays at 60");
        messages.status("hdr", "PC reports SDR");
        ReflectionHelpers.callInstanceMethod(game.videoOutput, "stopRefreshSwitchPolling");
        assertTrue(messages.notes().isEmpty());
    }

    /** AAU-27: setHdrMode tolerates a null renderer and linkNotice ignores finishing activities. */
    @Test public void setHdrModeAndLinkNoticeGuardMissingRendererAndFinishingActivity() {
        Game game = game();
        ReflectionHelpers.setField(game, "decoderRenderer", null);
        game.setHdrMode(true, null);

        game.finish();
        game.linkNotice(1, 50_000, 20_000);
        org.robolectric.shadows.ShadowLooper.idleMainLooper();
        assertNull("linkNotice must not mutate state on finishing activity",
                ReflectionHelpers.getField(game, "linkNotice"));
    }

    /** AAU-28: isTelevision caches PackageManager lookup and checkHdrStatus caches HDR types until onDisplayChanged. */
    @Test public void televisionFlagAndDisplayHdrTypesAreCachedUntilDisplayChanged() {
        Game game = game();
        org.robolectric.Shadows.shadowOf(game.getPackageManager())
                .setSystemFeature(android.content.pm.PackageManager.FEATURE_LEANBACK, true);
        assertTrue((boolean) ReflectionHelpers.callInstanceMethod(game.videoOutput, "isTelevision"));
        // Mutating system features afterwards keeps the per-Game cached value without new IPCs.
        org.robolectric.Shadows.shadowOf(game.getPackageManager())
                .setSystemFeature(android.content.pm.PackageManager.FEATURE_LEANBACK, false);
        assertTrue((boolean) ReflectionHelpers.callInstanceMethod(game.videoOutput, "isTelevision"));

        android.view.Display display = ReflectionHelpers.callInstanceMethod(game.videoOutput, "getVideoDisplay");
        int displayId = display.getDisplayId();
        org.robolectric.Shadows.shadowOf(display).setDisplayHdrCapabilities(displayId, 1000, 500, 0.001f,
                android.view.Display.HdrCapabilities.HDR_TYPE_HDR10);
        ReflectionHelpers.setField(game, "streamHdr", true);
        PreferenceConfiguration hdrConfig = new PreferenceConfiguration();
        hdrConfig.width = 1920; hdrConfig.height = 1080; hdrConfig.fps = 60;
        ReflectionHelpers.setStaticField(com.limelight.binding.video.MediaCodecHelper.class, "initialized", true);
        com.limelight.binding.video.MediaCodecDecoderRenderer fakeRenderer =
                new com.limelight.binding.video.MediaCodecDecoderRenderer(game, hdrConfig, null, 0, false, false, "", null) {
                    @Override public int getActiveVideoFormat() { return com.limelight.nvstream.jni.MoonBridge.VIDEO_FORMAT_H265_MAIN10; }
                    @Override public Boolean getHostHdrReport() { return Boolean.TRUE; }
                    @Override public HdrPolicy.Metadata getHdrMetadataState() { return HdrPolicy.Metadata.USABLE; }
                    @Override public Integer getDecodedTransfer() { return android.media.MediaFormat.COLOR_TRANSFER_ST2084; }
                    @Override public int getStreamTransfer() { return android.media.MediaFormat.COLOR_TRANSFER_ST2084; }
                };
        ReflectionHelpers.setField(game, "decoderRenderer", fakeRenderer);

        ReflectionHelpers.callInstanceMethod(game.videoOutput, "checkHdrStatus");
        assertEquals(HdrPolicy.Status.QUIET, ReflectionHelpers.getField(game.videoOutput.refresh, "lastHdrStatus"));

        // Changing display HDR caps without onDisplayChanged uses cached capabilities.
        org.robolectric.Shadows.shadowOf(display).setDisplayHdrCapabilities(displayId, 1000, 500, 0.001f,
                android.view.Display.HdrCapabilities.HDR_TYPE_HLG);
        ReflectionHelpers.callInstanceMethod(game.videoOutput, "checkHdrStatus");
        assertEquals("cached caps remain until onDisplayChanged",
                HdrPolicy.Status.QUIET, ReflectionHelpers.getField(game.videoOutput.refresh, "lastHdrStatus"));

        android.hardware.display.DisplayManager.DisplayListener listener =
                ReflectionHelpers.getField(game, "inputDisplayListener");
        listener.onDisplayChanged(displayId);
        ReflectionHelpers.callInstanceMethod(game.videoOutput, "checkHdrStatus");
        assertEquals(HdrPolicy.Status.PQ_ON_HLG_SCREEN,
                ReflectionHelpers.getField(game.videoOutput.refresh, "lastHdrStatus"));
    }
}
