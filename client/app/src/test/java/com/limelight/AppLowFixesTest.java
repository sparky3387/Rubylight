/**
 * Focused regression tests for Wave 7 LOW Android app findings across root-package classes:
 * AAU-26, AAU-55, AAU-67, and AAU-68.
 */
package com.limelight;

import android.app.Application;
import android.app.Dialog;
import android.content.ActivityNotFoundException;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.DialogInterface;
import android.content.Intent;
import android.content.pm.ProviderInfo;
import android.net.Uri;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.view.View;

import androidx.appcompat.app.AlertDialog;

import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nativeapi.NativeGuests;
import com.limelight.nvstream.ClientHintBitrateController;
import com.limelight.nvstream.RateChangeResult;
import com.limelight.nvstream.jni.HandleReaper;
import com.limelight.utils.CacheHelper;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.Shadows;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowAlertDialog;
import org.robolectric.shadows.ShadowToast;
import org.robolectric.util.ReflectionHelpers;

import java.io.File;
import java.io.FileNotFoundException;
import java.nio.file.Files;
import java.security.cert.X509Certificate;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;

import static org.junit.Assert.*;

/** Regression tests for AAU-26, AAU-55, AAU-67, and AAU-68 in {@code com.limelight}. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 33, application = Application.class,
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class AppLowFixesTest {
    public static class UnresolvableShareBenchmark extends LatencyBenchmarkActivity {
        @Override public void startActivity(Intent intent) {
            throw new ActivityNotFoundException("no share target");
        }
    }

    public static class NullClipboardBenchmark extends LatencyBenchmarkActivity {
        @Override public Object getSystemService(String name) {
            if (CLIPBOARD_SERVICE.equals(name)) return null;
            return super.getSystemService(name);
        }
    }

    public static class UnresolvableShareGame extends Game {
        @Override public void startActivity(Intent intent) {
            throw new ActivityNotFoundException("no share target");
        }
    }

    @After
    public void tearDown() {
        ShadowToast.reset();
    }

    @Test
    public void aau26_streamRateChangesClosesAutomaticControllerOnStopAndRefusal() {
        List<int[]> sent = new ArrayList<>();
        StreamRateChanges changes = new StreamRateChanges((serial, kbps, mhz) -> {
            sent.add(new int[] {serial, kbps, mhz});
            return true;
        });

        changes.startAutomatic(20_000, 0);
        ClientHintBitrateController stopped = changes.automatic();
        assertNotNull(stopped);
        HandleReaper.Token stopToken = ReflectionHelpers.getField(stopped, "reaper");
        AtomicBoolean stopClosed = ReflectionHelpers.getField(stopToken, "closed");
        assertFalse(stopClosed.get());

        changes.stopAutomatic();
        assertTrue("stopAutomatic must deterministically close the controller", stopClosed.get());
        assertNull(changes.automatic());

        changes.startAutomatic(20_000, 0);
        ClientHintBitrateController refused = changes.automatic();
        assertNotNull(refused);
        HandleReaper.Token refusedToken = ReflectionHelpers.getField(refused, "reaper");
        AtomicBoolean refusedClosed = ReflectionHelpers.getField(refusedToken, "closed");

        for (long now = ClientHintBitrateController.START_DELAY_MS; now < 25_000 && sent.isEmpty(); now += 1_000) {
            changes.sampleAutomatic(now, true, 10, 0);
        }
        assertFalse(sent.isEmpty());
        int serial = sent.get(0)[0];
        RateChangeResult decline = new RateChangeResult(serial, 20_000, 0,
                RateChangeResult.STATUS_REFUSED, RateChangeResult.REASON_CODEC,
                RateChangeResult.STATUS_UNCHANGED, RateChangeResult.REASON_NONE);
        assertEquals(StreamRateChanges.Answer.AUTOMATIC_STOPPED, changes.onResult(decline, 10_000).answer);
        assertTrue("host refusal must deterministically close the controller", refusedClosed.get());
        assertNull(changes.automatic());
    }

    @Test
    public void aau55_hostWebUiRefreshHidesErrorPanelAndDestroysDialogsCleanly() throws Exception {
        X509Certificate cert = NativeApiFixtures.certificate();
        Intent intent = HostWebUiActivity.createIntent(
                RuntimeEnvironment.getApplication(), "https://127.0.0.1:47990/", "PC", cert);
        try (ActivityController<HostWebUiActivity> controller =
                     Robolectric.buildActivity(HostWebUiActivity.class, intent).setup().visible()) {
            HostWebUiActivity activity = controller.get();
            View errorPanel = activity.findViewById(R.id.webui_error_panel);
            View webView = activity.findViewById(R.id.webui_webview);

            ReflectionHelpers.callInstanceMethod(activity, "showLoadError");
            assertEquals(View.VISIBLE, errorPanel.getVisibility());
            assertEquals(View.GONE, webView.getVisibility());

            activity.findViewById(R.id.webui_refresh).performClick();
            assertEquals("refresh must clear error panel", View.GONE, errorPanel.getVisibility());
            assertEquals("refresh must restore WebView visibility", View.VISIBLE, webView.getVisibility());

            ReflectionHelpers.callInstanceMethod(activity, "showCertRejectedDialog");
            Dialog shown = ShadowAlertDialog.getLatestDialog();
            assertNotNull(shown);
            assertTrue(shown.isShowing());

            controller.pause().stop().destroy();
            assertFalse("UiHelper-tracked dialogs must dismiss on destroy", shown.isShowing());
        }
    }

    @Test
    public void aau67_latencyBenchmarkShareFallbackAndNullClipboardAreSafe() {
        try (ActivityController<UnresolvableShareBenchmark> controller =
                     Robolectric.buildActivity(UnresolvableShareBenchmark.class).setup()) {
            UnresolvableShareBenchmark activity = controller.get();
            ClipboardManager clipboard = (ClipboardManager) activity.getSystemService(Context.CLIPBOARD_SERVICE);
            assertNotNull(clipboard);
            clipboard.clearPrimaryClip();

            activity.findViewById(R.id.benchmark_share).performClick();
            Dialog shareDialog = ShadowAlertDialog.getLatestDialog();
            assertNotNull(shareDialog);
            shareDialog.findViewById(R.id.device_results_share).performClick();

            assertNotNull("fallback must copy JSON results to clipboard", clipboard.getPrimaryClip());
            String copied = clipboard.getPrimaryClip().getItemAt(0).getText().toString();
            assertTrue(copied.contains("\"format\": \"nightjar-device-results\""));
            assertEquals(activity.getString(R.string.latency_benchmark_copied), ShadowToast.getTextOfLatestToast());
        }

        try (ActivityController<NullClipboardBenchmark> controller =
                     Robolectric.buildActivity(NullClipboardBenchmark.class).setup()) {
            ReflectionHelpers.callInstanceMethod(controller.get(), "copyResults",
                    ReflectionHelpers.ClassParameter.from(String.class, "{}"));
        }
    }

    @Test
    public void aau67_streamGuestsShareInviteFallbackCopiesInviteLink() {
        Game game = Robolectric.buildActivity(UnresolvableShareGame.class).get();
        game.setTheme(R.style.AppTheme);
        ReflectionHelpers.setField(game, "foreground", true);
        ClipboardManager clipboard = (ClipboardManager) game.getSystemService(Context.CLIPBOARD_SERVICE);
        assertNotNull(clipboard);
        clipboard.clearPrimaryClip();

        StreamGuests guests = new StreamGuests(game, null);
        NativeGuests.Invite invite = new NativeGuests.Invite("https://example.invalid/join/123", 123456L);
        ReflectionHelpers.callInstanceMethod(guests, "showInvite",
                ReflectionHelpers.ClassParameter.from(NativeGuests.Invite.class, invite));

        Dialog dialog = ReflectionHelpers.getField(game, "streamMenu");
        if (dialog == null) dialog = org.robolectric.shadows.ShadowDialog.getLatestDialog();
        assertTrue(dialog instanceof AlertDialog);
        ((AlertDialog) dialog).getButton(DialogInterface.BUTTON_POSITIVE).performClick();
        Shadows.shadowOf(Looper.getMainLooper()).idle();

        assertNotNull("share failure must fall back to copying invite link", clipboard.getPrimaryClip());
        String copied = clipboard.getPrimaryClip().getItemAt(0).getText().toString();
        assertTrue(copied, copied.contains("https://example.invalid/join/123"));
        assertEquals(game.getString(R.string.invite_copied), ShadowToast.getTextOfLatestToast());
        guests.stop();
    }

    @Test
    public void aau67_folderBrowserRootBackWhileTransferRunningShowsBusyToast() {
        Intent intent = new Intent(RuntimeEnvironment.getApplication(), FolderBrowserActivity.class)
                .putExtra(FolderBrowserActivity.EXTRA_PC_UUID, "pc")
                .putExtra(FolderBrowserActivity.EXTRA_PC_NAME, "PC");
        try (ActivityController<FolderBrowserActivity> controller =
                     Robolectric.buildActivity(FolderBrowserActivity.class, intent).setup()) {
            FolderBrowserActivity activity = controller.get();
            FolderBrowserActivity.FolderWork work = ReflectionHelpers.getField(activity, "work");
            work.folder = null;
            work.transfer = new FolderBrowserActivity.Transfer(false, "save.zip", 128);

            ReflectionHelpers.callInstanceMethod(activity, "navigateBack");

            assertFalse("Back at root with active transfer must stay open", activity.isFinishing());
            assertEquals(activity.getString(R.string.folders_busy), ShadowToast.getTextOfLatestToast());
            work.transfer = null;
        }
    }

    @Test
    public void aau68_posterContentProviderMatchesBoxArtUriAndRejectsUnknown() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        PosterContentProvider provider = new PosterContentProvider();
        ProviderInfo info = new ProviderInfo();
        info.authority = PosterContentProvider.AUTHORITY;
        provider.attachInfo(app, info);

        String validUuid = "11111111-2222-3333-4444-555555555555";
        File cached = CacheHelper.openPath(true, app.getCacheDir(), "boxart", validUuid, "42.png");
        Files.write(cached.toPath(), new byte[] {1, 2, 3, 4});
        try {
            Uri boxArtUri = PosterContentProvider.createBoxArtUri(validUuid, "42");
            try (ParcelFileDescriptor pfd = provider.openFile(boxArtUri, "r")) {
                assertNotNull("boxart/*/* URI must match UriMatcher", pfd);
            }

            Uri unknownUri = Uri.parse("content://" + PosterContentProvider.AUTHORITY + "/other/path");
            try {
                provider.openFile(unknownUri, "r");
                fail("expected FileNotFoundException for unsupported URI");
            } catch (FileNotFoundException expected) {
                assertTrue(expected.getMessage().contains("Unsupported URI"));
            }
        } finally {
            cached.delete();
            Shadows.shadowOf(Looper.getMainLooper()).idle();
        }
    }
}
