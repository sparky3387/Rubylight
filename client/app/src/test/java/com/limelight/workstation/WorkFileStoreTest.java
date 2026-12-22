/** Offline tests for WorkFileStore filename rules, SAF URI gating, staging cleanup and clipboard isolation. */
package com.limelight.workstation;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.net.Uri;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.io.File;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;

/** Verifies M3 Windows filename parity, H10 SAF publication/cleanup, and H6 clipboard isolation. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class WorkFileStoreTest {
    @Test
    public void safeDisplayNameMatchesNativeApiWindowsRulesAndUtf8ByteLimit() {
        assertTrue(WorkFileStore.safeDisplayName("report.txt"));
        assertTrue(WorkFileStore.safeDisplayName("日本語.txt"));

        // >255 UTF-8 bytes even with <255 UTF-16 chars (CJK 3 bytes each: 86 * 3 = 258 bytes)
        StringBuilder longCjk = new StringBuilder();
        for (int i = 0; i < 86; i++) longCjk.append('漢');
        assertFalse("UTF-8 length > 255 must be rejected",
                WorkFileStore.safeDisplayName(longCjk.toString()));

        StringBuilder okCjk = new StringBuilder();
        for (int i = 0; i < 85; i++) okCjk.append('漢'); // 255 bytes exact
        assertTrue(WorkFileStore.safeDisplayName(okCjk.toString()));

        // Reserved Windows device names including CLOCK$, COM0, LPT0, superscripts, CONIN$
        assertFalse(WorkFileStore.safeDisplayName("CLOCK$"));
        assertFalse(WorkFileStore.safeDisplayName("clock$.txt"));
        assertFalse(WorkFileStore.safeDisplayName("COM0"));
        assertFalse(WorkFileStore.safeDisplayName("LPT0.log"));
        assertFalse(WorkFileStore.safeDisplayName("COM\u00B9"));
        assertFalse(WorkFileStore.safeDisplayName("LPT\u00B2.txt"));
        assertFalse(WorkFileStore.safeDisplayName("COM\u00B3"));
        assertFalse(WorkFileStore.safeDisplayName("CONIN$"));
        assertFalse(WorkFileStore.safeDisplayName("CONOUT$"));
        // M3: ASCII-only uppercasing parity with Rust (U+0131 dotless 'ı' must NOT fold to 'I').
        assertTrue("Dotless i (U+0131) must match Rust ASCII-only uppercasing",
                WorkFileStore.safeDisplayName("CON\u0131N$.txt"));
        assertFalse(WorkFileStore.safeDisplayName("AUX.txt"));
        assertFalse(WorkFileStore.safeDisplayName("NUL"));
        assertFalse(WorkFileStore.safeDisplayName("bad\u007fname.txt"));
        assertFalse(WorkFileStore.safeDisplayName("trailing."));
        assertFalse(WorkFileStore.safeDisplayName("trailing "));
        assertFalse(WorkFileStore.safeDisplayName("a/b.txt"));
        assertFalse(WorkFileStore.safeDisplayName("a\\b.txt"));
    }

    @Test
    public void safUriValidationAndStagingCleanupAreStrict() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        assertTrue(WorkFileStore.isAuthorizedSafUri(Uri.parse(
                "content://com.android.externalstorage.documents/document/primary:test.txt")));
        assertFalse(WorkFileStore.isAuthorizedSafUri(null));
        assertFalse(WorkFileStore.isAuthorizedSafUri(Uri.parse("file:///etc/passwd")));
        assertFalse(WorkFileStore.isAuthorizedSafUri(Uri.parse("http://example.com/a.bin")));

        File staged = WorkFileStore.newDownloadStaging(app);
        assertNotNull(staged);
        try (FileOutputStream out = new FileOutputStream(staged)) {
            out.write("hello".getBytes(StandardCharsets.UTF_8));
        }
        assertTrue(staged.isFile());
        // Unauthorized file:// destination is refused without publishing.
        assertFalse(WorkFileStore.publishDownload(app, staged, Uri.parse("file:///tmp/out.txt"), 5));

        WorkFileStore.cleanupAllStaging(app);
        assertFalse("cleanupAllStaging must remove every leftover .part staging file",
                staged.exists());
    }

    @Test
    public void workClipboardCacheIsIsolatedAndClearOwnedPreservesUnrelatedUserClips()
            throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File sharedDir = new File(app.getCacheDir(), "clipboard");
        assertTrue(sharedDir.isDirectory() || sharedDir.mkdirs());
        File unrelatedSharedImage = new File(sharedDir, "game-stream-image.png");
        try (FileOutputStream out = new FileOutputStream(unrelatedSharedImage)) {
            out.write(new byte[]{1, 2, 3, 4});
        }
        assertTrue(unrelatedSharedImage.isFile());

        ClipboardManager manager =
                (ClipboardManager) app.getSystemService(Context.CLIPBOARD_SERVICE);
        assertNotNull(manager);

        WorkClipboardBridge bridge = new WorkClipboardBridge(app, null);
        bridge.updateGrants(true, true);
        assertTrue(bridge.applyRemote(1, "session clip"));
        assertEquals("session clip", manager.getPrimaryClip().getItemAt(0).getText().toString());

        // Overwrite clipboard with an unrelated user clip (no session owner marker).
        manager.setPrimaryClip(ClipData.newPlainText("user", "personal note"));
        bridge.detach();

        assertTrue("Work detach must never delete unrelated shared clipboard images",
                unrelatedSharedImage.isFile());
        assertNotNull(manager.getPrimaryClip());
        assertEquals("Work detach must not clobber a non-owned user clip",
                "personal note", manager.getPrimaryClip().getItemAt(0).getText().toString());

        // When the clip IS still owned by the Work session, detach clears it cleanly.
        bridge.updateGrants(true, true);
        assertTrue(bridge.applyRemote(2, "sensitive host secret"));
        bridge.detach();
        ClipData after = manager.getPrimaryClip();
        assertTrue(after == null || after.getItemCount() == 0
                || after.getItemAt(0).getText() == null
                || after.getItemAt(0).getText().length() == 0);
        unrelatedSharedImage.delete();
    }

    public static final class DiscardingStreamProvider extends android.content.ContentProvider {
        @Override public boolean onCreate() { return true; }
        @Override public android.database.Cursor query(Uri u, String[] p, String s, String[] sa, String o) { return null; }
        @Override public String getType(Uri u) { return "application/octet-stream"; }
        @Override public Uri insert(Uri u, android.content.ContentValues v) { return null; }
        @Override public int delete(Uri u, String s, String[] sa) { return 0; }
        @Override public int update(Uri u, android.content.ContentValues v, String s, String[] sa) { return 0; }
        @Override public android.os.ParcelFileDescriptor openFile(Uri uri, String mode) {
            // Simulates a provider that cannot offer a verifiable ParcelFileDescriptor.
            return null;
        }
    }

    public static final class VerifiedFileProvider extends android.content.ContentProvider {
        static File destination;
        @Override public boolean onCreate() { return true; }
        @Override public android.database.Cursor query(Uri u, String[] p, String s, String[] sa, String o) { return null; }
        @Override public String getType(Uri u) { return "application/octet-stream"; }
        @Override public Uri insert(Uri u, android.content.ContentValues v) { return null; }
        @Override public int delete(Uri u, String s, String[] sa) { return 0; }
        @Override public int update(Uri u, android.content.ContentValues v, String s, String[] sa) { return 0; }
        @Override public android.os.ParcelFileDescriptor openFile(Uri uri, String mode)
                throws java.io.FileNotFoundException {
            return android.os.ParcelFileDescriptor.open(destination,
                    android.os.ParcelFileDescriptor.MODE_READ_WRITE
                            | android.os.ParcelFileDescriptor.MODE_CREATE
                            | android.os.ParcelFileDescriptor.MODE_TRUNCATE);
        }
    }

    @Test
    public void publishDownloadRejectsUnverifiableProviderAndPublishesAdoptedFdStrictly()
            throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        org.robolectric.Robolectric.buildContentProvider(DiscardingStreamProvider.class)
                .create("com.limelight.test.discard");
        org.robolectric.Robolectric.buildContentProvider(VerifiedFileProvider.class)
                .create("com.limelight.test.verified");

        byte[] payload = "verified-saf-download-bytes".getBytes(StandardCharsets.UTF_8);
        File staged = WorkFileStore.newDownloadStaging(app);
        assertNotNull(staged);
        try (FileOutputStream out = new FileOutputStream(staged)) {
            out.write(payload);
        }

        // Unverifiable provider (no ParcelFileDescriptor) MUST fail closed!
        Uri discardingUri = Uri.parse("content://com.limelight.test.discard/doc/1");
        assertFalse("Unverifiable provider must be rejected instead of faking success",
                WorkFileStore.publishDownload(app, staged, discardingUri, payload.length));

        // Verified provider publishes exact bytes from an adopted ParcelFileDescriptor without path reopen.
        File dest = File.createTempFile("saf-dest", ".bin", app.getCacheDir());
        VerifiedFileProvider.destination = dest;
        Uri verifiedUri = Uri.parse("content://com.limelight.test.verified/doc/1");
        android.os.ParcelFileDescriptor sourcePfd = android.os.ParcelFileDescriptor.open(
                staged, android.os.ParcelFileDescriptor.MODE_READ_ONLY);
        assertTrue(WorkFileStore.publishDownloadFromFd(app, sourcePfd, verifiedUri, payload.length));
        assertEquals(payload.length, dest.length());
        byte[] actual = java.nio.file.Files.readAllBytes(dest.toPath());
        assertEquals(new String(payload, StandardCharsets.UTF_8),
                new String(actual, StandardCharsets.UTF_8));

        // Mismatched expected size fails closed even on a verified provider.
        android.os.ParcelFileDescriptor badSizePfd = android.os.ParcelFileDescriptor.open(
                staged, android.os.ParcelFileDescriptor.MODE_READ_ONLY);
        assertFalse(WorkFileStore.publishDownloadFromFd(
                app, badSizePfd, verifiedUri, payload.length + 10));

        staged.delete();
        dest.delete();
    }
}
