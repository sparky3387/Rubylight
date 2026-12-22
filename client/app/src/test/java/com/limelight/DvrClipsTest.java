/**
 * Unit tests for Nightjar Android DVR Clips browser: strict capability gating
 * ({@link HostCapabilities.Feature#STREAM_DVR} + {@link HostCapabilities.Feature#DVR_DOWNLOAD}),
 * Native API clip listing/download/delete, MediaStore {@code Movies/Nightjar} export,
 * {@code ACTION_SEND} {@code video/mp4} share intent, and Host control delete permission gating.
 */
package com.limelight;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Environment;
import android.os.ParcelFileDescriptor;
import android.provider.MediaStore;

import com.limelight.computers.HostMenu;
import com.limelight.grid.PcGridAdapter;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.KnownCapabilities;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeApiException;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nativeapi.NativeDvrClips;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.Json;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowLooper;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileNotFoundException;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.CancellationException;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.BooleanSupplier;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class)
@org.robolectric.annotation.GraphicsMode(org.robolectric.annotation.GraphicsMode.Mode.NATIVE)
public class DvrClipsTest {

    private static final String CLIPS_JSON = "{"
            + "\"clips\":["
            + "{\"id\":\"20261126-153012-replay-3f2a\",\"app_title\":\"Hollow Peaks\","
            + "\"created_unix_ms\":1795707012000,\"duration_ms\":61250,\"width\":2560,\"height\":1440,"
            + "\"fps\":120.0,\"codec\":\"hevc\",\"hdr\":true,\"container\":\"mp4\",\"size_bytes\":88080384,"
            + "\"kind\":\"replay\",\"recovered\":false},"
            + "{\"id\":\"20261125-210455-manual-9c01\",\"app_title\":\"Desktop\","
            + "\"created_unix_ms\":1795655095000,\"duration_ms\":734000,\"width\":1920,\"height\":1080,"
            + "\"fps\":59.94,\"codec\":\"h264\",\"hdr\":false,\"container\":\"mp4\",\"size_bytes\":1835008000,"
            + "\"kind\":\"manual\",\"recovered\":true}"
            + "],\"next_cursor\":null,\"quota_used_bytes\":1923088384,\"quota_limit_bytes\":21474836480}";

    /** In-process MediaStore provider for Movies/Nightjar MP4 verification. */
    public static final class FakeVideoMediaStoreProvider extends ContentProvider {
        static ContentValues insertedValues;
        static ContentValues updatedValues;
        static boolean deleted;
        static int updateCallCount;
        static int deleteCallCount;
        static CountDownLatch deletion;
        static int updateResult = 1;
        static Runnable onInsert;
        static Runnable onUpdate;
        static File backingFile;

        static void reset(File file) {
            insertedValues = null;
            updatedValues = null;
            deleted = false;
            updateCallCount = 0;
            deleteCallCount = 0;
            deletion = new CountDownLatch(1);
            updateResult = 1;
            onInsert = null;
            onUpdate = null;
            backingFile = file;
        }

        @Override public boolean onCreate() { return true; }

        @Override
        public Uri insert(Uri uri, ContentValues values) {
            insertedValues = new ContentValues(values);
            Runnable hook = onInsert;
            if (hook != null) hook.run();
            return Uri.withAppendedPath(uri, "77");
        }

        @Override
        public int update(Uri uri, ContentValues values, String selection, String[] selectionArgs) {
            updateCallCount++;
            updatedValues = new ContentValues(values);
            Runnable hook = onUpdate;
            if (hook != null) hook.run();
            return updateResult;
        }

        @Override
        public int delete(Uri uri, String selection, String[] selectionArgs) {
            deleteCallCount++;
            deleted = true;
            deletion.countDown();
            return 1;
        }

        @Override
        public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
            return ParcelFileDescriptor.open(backingFile,
                    ParcelFileDescriptor.MODE_CREATE | ParcelFileDescriptor.MODE_READ_WRITE | ParcelFileDescriptor.MODE_TRUNCATE);
        }

        @Override public Cursor query(Uri u, String[] p, String s, String[] sa, String so) { return null; }
        @Override public String getType(Uri uri) { return DvrClipsStorage.MIME_MP4; }
    }

    @Before
    public void setUp() {
        KnownCapabilities.clear();
    }

    @After
    public void tearDown() {
        KnownCapabilities.clear();
    }

    private static void recordCaps(ComputerDetails host, boolean hostControl, String... features) throws Exception {
        StringBuilder feat = new StringBuilder();
        for (int i = 0; i < features.length; i++) {
            if (i > 0) feat.append(',');
            feat.append('"').append(features[i]).append('"');
        }
        String caps = NativeApiFixtures.ok("{\"api_version\":1,\"host\":{\"version\":\"3.8.0\","
                + "\"name\":\"PC\",\"unique_id\":\"U\"},\"features\":[" + feat + "],"
                + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":" + hostControl + "}}");
        NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
        transport.reply(host.uuid, "capabilities", caps);
        new NativeApiClient(transport,
                new HostEndpoint(host.uuid, "127.0.0.1", 47989, 47984, "pem", "uid", new byte[1], new byte[1]))
                .capabilities();
    }

    private static ComputerDetails dvrHost(String uuid, String name) {
        return NativeApiFixtures.host(uuid, name,
                com.limelight.nvstream.http.TestHosts.caps(
                        "<root status_code=\"200\"><RustHostVersion>3.8.0</RustHostVersion>"
                                + "<PairStatus>1</PairStatus><NativeApiVersion>1</NativeApiVersion>"
                                + "<StreamDvrVersion>1</StreamDvrVersion></root>"),
                true);
    }

    @Test
    public void dvrClipsRequiresBothStreamDvrAndDvrDownloadCapabilities() throws Exception {
        ComputerDetails sunshine = NativeApiFixtures.classicHost("sunshine", "Sunshine");
        assertFalse(NativeDvrClips.hostOffers(sunshine));

        ComputerDetails dvrOnly = dvrHost("dvr-only", "DVR Only");
        recordCaps(dvrOnly, false, "stream.dvr");
        assertFalse("Missing stream.dvr.download must hide DVR Clips browser", NativeDvrClips.hostOffers(dvrOnly));

        ComputerDetails downloadOnly = dvrHost("dl-only", "Download Only");
        recordCaps(downloadOnly, false, "stream.dvr.download");
        assertFalse("Missing stream.dvr must hide DVR Clips browser", NativeDvrClips.hostOffers(downloadOnly));

        ComputerDetails full = dvrHost("dvr-full", "Full DVR PC");
        recordCaps(full, true, "stream.dvr", "stream.dvr.download");
        assertTrue(NativeDvrClips.hostOffers(full));

        // Verify HostMenu includes Saved clips entry strictly when both capabilities are present and PC is online.
        try (var controller = Robolectric.buildActivity(com.limelight.ui.AppThemeTest.Screen.class).setup().visible()) {
            com.limelight.ui.AppThemeTest.Screen screen = controller.get();
            com.limelight.ui.ActionSheet sheetFull = HostMenu.build(screen, full, PcGridAdapter.RowState.READY, null, id -> { });
            sheetFull.show();
            ShadowLooper.idleMainLooper(300, TimeUnit.MILLISECONDS);
            assertNotNull("HostMenu shows Saved clips for STREAM_DVR + DVR_DOWNLOAD host",
                    findButton(sheetFull, screen.getString(R.string.dvr_clips_title)));
            sheetFull.dismiss();

            com.limelight.ui.ActionSheet sheetOnly = HostMenu.build(screen, dvrOnly, PcGridAdapter.RowState.READY, null, id -> { });
            sheetOnly.show();
            ShadowLooper.idleMainLooper(300, TimeUnit.MILLISECONDS);
            assertNull("HostMenu hides Saved clips when DVR_DOWNLOAD is absent",
                    findButton(sheetOnly, screen.getString(R.string.dvr_clips_title)));
            sheetOnly.dismiss();
        }
    }

    @Test
    public void clipParsingValidationAndNativeApiClientWireContract() throws Exception {
        assertTrue(NativeDvrClips.isValidClipId("20261126-153012-replay-3f2a"));
        assertFalse(NativeDvrClips.isValidClipId("../secret.mp4"));
        assertFalse(NativeDvrClips.isValidClipId("short"));

        NativeDvrClips.ClipPage page = NativeDvrClips.ClipPage.parse(Json.parseObject(CLIPS_JSON));
        assertEquals(2, page.clips.size());
        NativeDvrClips.Clip first = page.clips.get(0);
        assertEquals("Hollow Peaks", first.displayTitle());
        assertEquals("1:01", first.formattedDuration());
        assertEquals("1440p · 120 FPS · HEVC HDR", first.formattedSpec());
        assertEquals("Hollow_Peaks_20261126-153012-replay-3f2a.mp4", first.suggestedFilename());
        assertFalse(first.isManual());

        NativeDvrClips.Clip second = page.clips.get(1);
        assertTrue(second.isManual());
        assertTrue(second.recovered);
        assertEquals("12:14", second.formattedDuration());
        assertEquals("1080p · 60 FPS · H.264", second.formattedSpec());

        NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
        String uuid = "clip-host";
        transport.reply(uuid, "dvr.clips", NativeApiFixtures.ok(CLIPS_JSON));
        transport.reply(uuid, "dvr.clips.download", NativeApiFixtures.ok(
                "{\"id\":\"20261126-153012-replay-3f2a\",\"path\":\"/tmp/out.mp4\",\"bytes\":12345}"));
        transport.reply(uuid, "dvr.clips.delete", NativeApiFixtures.ok(
                "{\"deleted\":true,\"id\":\"20261126-153012-replay-3f2a\"}"));
        NativeApiClient client = new NativeApiClient(transport,
                new HostEndpoint(uuid, "127.0.0.1", 47989, 47984, "pem", "uid", new byte[1], new byte[1]));

        assertEquals(2, client.dvrClips(50, null).clips.size());
        assertEquals("{\"limit\":50}", transport.arguments.get(0));

        NativeDvrClips.DownloadResult dl = client.downloadDvrClip("20261126-153012-replay-3f2a", "/tmp/out.mp4");
        assertEquals(12345L, dl.bytes);
        assertEquals("{\"id\":\"20261126-153012-replay-3f2a\",\"dest_path\":\"/tmp/out.mp4\"}",
                transport.arguments.get(1));

        client.deleteDvrClip("20261126-153012-replay-3f2a");
        assertEquals("{\"id\":\"20261126-153012-replay-3f2a\"}", transport.arguments.get(2));

        // Path traversal clip IDs fail locally before touching transport.
        try {
            client.deleteDvrClip("../evil");
            throw new AssertionError("Expected INVALID_ARGUMENT");
        } catch (NativeApiException expected) {
            assertEquals(NativeApiException.Kind.INVALID_ARGUMENT, expected.getKind());
        }
    }

    @Test
    public void storagePublishesMp4ToMoviesNightjarAndBuildsShareIntent() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File src = File.createTempFile("src-clip-", ".mp4", app.getCacheDir());
        File dest = File.createTempFile("dest-clip-", ".mp4", app.getCacheDir());
        byte[] payload = "ftypmp42-test-video-bytes".getBytes(StandardCharsets.UTF_8);
        try (FileOutputStream out = new FileOutputStream(src)) {
            out.write(payload);
        }
        FakeVideoMediaStoreProvider.reset(dest);
        Robolectric.buildContentProvider(FakeVideoMediaStoreProvider.class).create(MediaStore.AUTHORITY);

        Uri published = DvrClipsStorage.saveMp4ToMovies(app, src, "Hollow_Peaks_clip.mp4");
        assertNotNull(published);
        assertEquals("Hollow_Peaks_clip.mp4",
                FakeVideoMediaStoreProvider.insertedValues.getAsString(MediaStore.Video.Media.DISPLAY_NAME));
        assertEquals("video/mp4",
                FakeVideoMediaStoreProvider.insertedValues.getAsString(MediaStore.Video.Media.MIME_TYPE));
        assertEquals(DvrClipsStorage.RELATIVE_DIR,
                FakeVideoMediaStoreProvider.insertedValues.getAsString(MediaStore.Video.Media.RELATIVE_PATH));
        assertEquals(Integer.valueOf(1),
                FakeVideoMediaStoreProvider.insertedValues.getAsInteger(MediaStore.Video.Media.IS_PENDING));
        assertEquals(Integer.valueOf(0),
                FakeVideoMediaStoreProvider.updatedValues.getAsInteger(MediaStore.Video.Media.IS_PENDING));
        assertFalse(FakeVideoMediaStoreProvider.deleted);

        byte[] written = new byte[payload.length];
        try (FileInputStream in = new FileInputStream(dest)) {
            assertEquals(payload.length, in.read(written));
        }
        assertEquals("ftypmp42-test-video-bytes", new String(written, StandardCharsets.UTF_8));

        Intent share = DvrClipsStorage.createShareIntent(published, "Hollow Peaks");
        assertEquals(Intent.ACTION_SEND, share.getAction());
        assertEquals("video/mp4", share.getType());
        assertEquals(published, share.getParcelableExtra(Intent.EXTRA_STREAM));
        assertTrue((share.getFlags() & Intent.FLAG_GRANT_READ_URI_PERMISSION) != 0);
        src.delete();
        dest.delete();
    }

    @Test
    public void clipsWorkLoadsDownloadsSharesAndGatesDeleteOnHostControl() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File mediaOut = File.createTempFile("media-clip-", ".mp4", app.getCacheDir());
        FakeVideoMediaStoreProvider.reset(mediaOut);
        Robolectric.buildContentProvider(FakeVideoMediaStoreProvider.class).create(MediaStore.AUTHORITY);

        ComputerDetails host = NativeApiFixtures.nativeHost("work-pc", "Studio PC", true);
        HostEndpoint endpoint = new HostEndpoint(host.uuid, "127.0.0.1", 47989, 47984,
                "pem", "uid", new byte[1], new byte[1]);
        boolean[] hostControl = {true};
        NativeApiClient client = new NativeApiClient((ep, op, arg) -> {
            if ("capabilities".equals(op)) {
                return NativeApiFixtures.ok("{\"api_version\":1,\"host\":{\"version\":\"3.8.0\","
                        + "\"name\":\"PC\",\"unique_id\":\"U\"},\"features\":[\"stream.dvr\",\"stream.dvr.download\"],"
                        + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":" + hostControl[0] + "}}");
            }
            if ("dvr.clips".equals(op)) {
                return NativeApiFixtures.ok(CLIPS_JSON);
            }
            if ("dvr.clips.download".equals(op)) {
                Json.Obj req = Json.parseObject(arg);
                File dest = new File(req.getString("dest_path"));
                try (FileOutputStream out = new FileOutputStream(dest)) {
                    out.write("mp4bytes".getBytes(StandardCharsets.UTF_8));
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
                return NativeApiFixtures.ok("{\"id\":\"" + req.getString("id") + "\",\"path\":\""
                        + dest.getAbsolutePath().replace("\\", "\\\\") + "\",\"bytes\":8}");
            }
            if ("dvr.clips.delete".equals(op)) {
                return NativeApiFixtures.ok("{\"deleted\":true,\"id\":\"20261126-153012-replay-3f2a\"}");
            }
            throw new AssertionError("Unexpected op: " + op);
        }, endpoint);

        DvrClipsActivity.ClipsWork work = new DvrClipsActivity.ClipsWork(app);
        work.clientFactory = (c, u) -> client;
        work.start(host, "uid");
        awaitUntil(() -> work.loaded);

        assertTrue("Host control grants Delete", work.canDelete);
        assertEquals(2, work.clips.size());

        // Download with Share triggers MediaStore save + ShareRequest event.
        work.downloadClip(work.clips.get(0), true);
        awaitUntil(() -> work.activeDownloadTitle == null && work.shareEvent.getValue() != null);
        DvrClipsActivity.ShareRequest req = work.shareEvent.getValue();
        assertNotNull(req);
        assertEquals("Hollow Peaks", req.title);
        assertNotNull(req.uri);

        // Delete removes clip from list and decrements quota.
        work.deleteClip(work.clips.get(0));
        awaitUntil(() -> work.deletingId == null && work.clips.size() == 1);
        assertEquals("20261125-210455-manual-9c01", work.clips.get(0).id);

        // Reload without hostControl disables delete.
        hostControl[0] = false;
        work.loaded = false;
        work.reload();
        awaitUntil(() -> work.loaded);
        assertFalse("Without Host control, Delete is gated off", work.canDelete);
        work.onCleared();
        mediaOut.delete();
    }

    @Test
    @Config(qualifiers = "w412dp-h915dp-port-night-xxhdpi")
    public void dvrClipsActivityRendersClipsListAndActionSheet() throws Exception {
        ComputerDetails host = dvrHost("ui-pc", "Studio PC");
        Intent intent = new Intent(RuntimeEnvironment.getApplication(), DvrClipsActivity.class)
                .putExtra(DvrClipsActivity.EXTRA_PC_UUID, host.uuid)
                .putExtra(DvrClipsActivity.EXTRA_PC_NAME, host.displayName());
        try (var controller = Robolectric.buildActivity(DvrClipsActivity.class, intent).setup().visible()) {
            DvrClipsActivity activity = controller.get();
            DvrClipsActivity.ClipsWork work = org.robolectric.util.ReflectionHelpers.getField(activity, "work");
            HostEndpoint endpoint = new HostEndpoint(host.uuid, "127.0.0.1", 47989, 47984,
                    "pem", "uid", new byte[1], new byte[1]);
            NativeApiClient client = new NativeApiClient((ep, op, arg) -> {
                if ("capabilities".equals(op)) {
                    return NativeApiFixtures.ok("{\"api_version\":1,\"host\":{\"version\":\"3.8.0\","
                            + "\"name\":\"PC\",\"unique_id\":\"U\"},\"features\":[\"stream.dvr\",\"stream.dvr.download\"],"
                            + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":true}}");
                }
                if ("dvr.clips".equals(op)) return NativeApiFixtures.ok(CLIPS_JSON);
                throw new AssertionError("Unexpected op: " + op);
            }, endpoint);
            work.clientFactory = (c, u) -> client;
            work.start(host, "uid");
            awaitUntil(() -> work.loaded);
            ShadowLooper.idleMainLooper();

            android.view.View clipBtn = activity.findViewById(android.R.id.content)
                    .findViewWithTag("clip:20261126-153012-replay-3f2a");
            assertNotNull("First clip row rendered in DvrClipsActivity", clipBtn);
            int minTouch = activity.getResources().getDimensionPixelSize(R.dimen.nj_size_touch_min);
            assertTrue("Clip row meets >=48dp touch floor", clipBtn.getMinimumHeight() >= minTouch);

            String outDir = System.getenv("NIGHTJAR_PREVIEW_OUTPUT");
            if (outDir != null && !outDir.isBlank()) {
                java.io.File dir = com.limelight.ui.ScreenShots.directory("cc-80");
                android.util.DisplayMetrics dm = activity.getResources().getDisplayMetrics();
                com.limelight.ui.ScreenShots.capture(activity, dm.widthPixels, dm.heightPixels,
                        new java.io.File(dir, "dvr-clips-list.png"));
                clipBtn.performClick();
                ShadowLooper.idleMainLooper(300, TimeUnit.MILLISECONDS);
                com.limelight.ui.ActionSheet sheet = org.robolectric.util.ReflectionHelpers.getField(activity, "clipSheet");
                assertNotNull("Tapping clip opens action sheet", sheet);
                com.limelight.ui.ScreenShots.capture(activity, sheet, dm.widthPixels, dm.heightPixels,
                        new java.io.File(dir, "dvr-clips-sheet.png"));
                sheet.dismiss();
            }
        }
    }

    @Test
    public void dvrClipsActivityDisplaysDeterminateProgressAndCancelsPerTransferCleanly() throws Exception {
        ComputerDetails host = dvrHost("prog-pc", "Studio PC");
        Intent intent = new Intent(RuntimeEnvironment.getApplication(), DvrClipsActivity.class)
                .putExtra(DvrClipsActivity.EXTRA_PC_UUID, host.uuid)
                .putExtra(DvrClipsActivity.EXTRA_PC_NAME, host.displayName());
        java.util.concurrent.CountDownLatch progressSent = new java.util.concurrent.CountDownLatch(1);
        java.util.concurrent.CountDownLatch cancelTriggered = new java.util.concurrent.CountDownLatch(1);
        boolean[] handleCancelled = {false};

        com.limelight.nativeapi.NativeApiTransport transport = new com.limelight.nativeapi.NativeApiTransport() {
            @Override
            public String request(HostEndpoint ep, String op, String arg) {
                if ("capabilities".equals(op)) {
                    return NativeApiFixtures.ok("{\"api_version\":1,\"host\":{\"version\":\"3.8.0\","
                            + "\"name\":\"PC\",\"unique_id\":\"U\"},\"features\":[\"stream.dvr\",\"stream.dvr.download\"],"
                            + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":false}}");
                }
                if ("dvr.clips".equals(op)) {
                    return NativeApiFixtures.ok(CLIPS_JSON);
                }
                throw new AssertionError("Unexpected op: " + op);
            }

            @Override
            public DvrDownloadHandle createDvrDownloadHandle() {
                return new DvrDownloadHandle() {
                    @Override public void cancel() {
                        handleCancelled[0] = true;
                        cancelTriggered.countDown();
                    }
                    @Override public boolean isCancelled() { return handleCancelled[0]; }
                };
            }

            @Override
            public String downloadDvrClip(HostEndpoint ep, String clipId, String destPath,
                                          DvrDownloadHandle handle,
                                          DvrDownloadProgress progress) throws NativeApiException {
                if (progress != null) {
                    progress.onProgress(500_000L, 1_000_000L);
                }
                progressSent.countDown();
                try {
                    assertTrue("Expected cancel button to trigger handle.cancel()",
                            cancelTriggered.await(3, TimeUnit.SECONDS));
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
                throw new NativeApiException(NativeApiException.Kind.CANCELLED, "Download cancelled");
            }
        };

        try (var controller = Robolectric.buildActivity(DvrClipsActivity.class, intent).setup().visible()) {
            DvrClipsActivity activity = controller.get();
            DvrClipsActivity.ClipsWork work = org.robolectric.util.ReflectionHelpers.getField(activity, "work");
            HostEndpoint endpoint = new HostEndpoint(host.uuid, "127.0.0.1", 47989, 47984,
                    "pem", "uid", new byte[1], new byte[1]);
            NativeApiClient client = new NativeApiClient(transport, endpoint);
            work.clientFactory = (c, u) -> client;
            work.start(host, "uid");
            awaitUntil(() -> work.loaded);
            ShadowLooper.idleMainLooper();

            work.downloadClip(work.clips.get(0), false);
            assertTrue(progressSent.await(2, TimeUnit.SECONDS));
            awaitUntil(() -> work.activeDownloadDoneBytes == 500_000L);
            ShadowLooper.idleMainLooper();

            com.google.android.material.progressindicator.LinearProgressIndicator bar =
                    activity.findViewById(android.R.id.content).findViewWithTag("download_progress");
            assertNotNull("Determinate download progress indicator rendered", bar);
            assertFalse("Progress indicator should switch to determinate when total > 0",
                    bar.isIndeterminate());
            assertEquals(500, bar.getProgress());

            android.view.View cancelBtn =
                    activity.findViewById(android.R.id.content).findViewWithTag("cancel_download");
            assertNotNull("Per-transfer Cancel button rendered during download", cancelBtn);
            int minTouch = activity.getResources().getDimensionPixelSize(R.dimen.nj_size_touch_min);
            assertTrue("Cancel button meets >=48dp touch floor", cancelBtn.getMinimumHeight() >= minTouch);
            cancelBtn.performClick();

            awaitUntil(() -> work.activeDownloadTitle == null);
            assertTrue("Per-transfer DvrDownloadHandle.cancel() must be invoked", handleCancelled[0]);
            assertNull("User-cancelled download must not display an error banner", work.error);
        }
    }

    @Test
    public void createStagingFileSanitizesPathSeparatorsAndEmptyIds() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File expectedDir = new File(app.getCacheDir(), "clips").getCanonicalFile();
        File traversed = DvrClipsStorage.createStagingFile(app, "../evil/clip");
        File empty = DvrClipsStorage.createStagingFile(app, "///");
        try {
            assertEquals(expectedDir, traversed.getParentFile().getCanonicalFile());
            assertTrue(traversed.getName().startsWith("clip-evilclip-"));
            assertTrue(traversed.getName().endsWith(".mp4.part"));
            assertEquals(expectedDir, empty.getParentFile().getCanonicalFile());
            assertTrue(empty.getName().startsWith("clip-clip-"));
        } finally {
            traversed.delete();
            empty.delete();
        }
    }

    @Test
    public void sanitizeFilenameStripsTraversalAndUniqueFileAtomicallyAvoidsCollisions() throws Exception {
        assertEquals("evil.mp4", DvrClipsStorage.sanitizeFilename("../../evil.mp4"));
        assertEquals("nested.mp4", DvrClipsStorage.sanitizeFilename("dir\\sub\\nested"));
        assertEquals("clip.mp4", DvrClipsStorage.sanitizeFilename("..."));
        assertEquals("clip.mp4", DvrClipsStorage.sanitizeFilename("   "));

        Application app = RuntimeEnvironment.getApplication();
        File dir = new File(app.getCacheDir(), "dvr-unique-test");
        dir.mkdirs();
        File first = DvrClipsStorage.uniqueFile(dir, "clip.mp4");
        File second = DvrClipsStorage.uniqueFile(dir, "clip.mp4");
        try {
            assertTrue(first.isFile());
            assertTrue(second.isFile());
            assertEquals("clip.mp4", first.getName());
            assertEquals("clip_1.mp4", second.getName());
        } finally {
            first.delete();
            second.delete();
            dir.delete();
        }
    }

    @Test
    public void storageMidCopyCancellationDeletesPendingRowAndNeverPublishes() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File src = File.createTempFile("src-mid-cancel-", ".mp4", app.getCacheDir());
        File dest = File.createTempFile("dest-mid-cancel-", ".mp4", app.getCacheDir());
        byte[] payload = new byte[3 * 64 * 1024];
        for (int i = 0; i < payload.length; i++) {
            payload[i] = (byte) (i & 0xFF);
        }
        try (FileOutputStream out = new FileOutputStream(src)) {
            out.write(payload);
        }
        FakeVideoMediaStoreProvider.reset(dest);
        Robolectric.buildContentProvider(FakeVideoMediaStoreProvider.class).create(MediaStore.AUTHORITY);

        BooleanSupplier cancelMidCopy = () -> dest.length() >= 64 * 1024;
        try {
            DvrClipsStorage.saveMp4ToMovies(app, src, "MidCopyCancel.mp4", cancelMidCopy);
            throw new AssertionError("Expected CancellationException when cancelled mid-copy");
        } catch (CancellationException expected) {
            // Expected clean abort.
        } finally {
            src.delete();
        }
        assertNotNull("Pending MediaStore row must have been inserted", FakeVideoMediaStoreProvider.insertedValues);
        assertEquals("IS_PENDING=0 publication must not run after mid-copy cancel",
                0, FakeVideoMediaStoreProvider.updateCallCount);
        assertNull(FakeVideoMediaStoreProvider.updatedValues);
        assertTrue("Pending MediaStore row must be deleted on mid-copy cancel",
                FakeVideoMediaStoreProvider.deleted);
        assertEquals(1, FakeVideoMediaStoreProvider.deleteCallCount);
        assertTrue("Copy must stop before transferring the full file (copied=" + dest.length() + ")",
                dest.length() < payload.length);
        dest.delete();
    }

    @Test
    public void storageCancelRightBeforePublicationDeletesPendingRowAndNeverPublishes() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File src = File.createTempFile("src-prepub-cancel-", ".mp4", app.getCacheDir());
        File dest = File.createTempFile("dest-prepub-cancel-", ".mp4", app.getCacheDir());
        byte[] payload = "ftypmp42-cancel-right-before-publish-payload".getBytes(StandardCharsets.UTF_8);
        try (FileOutputStream out = new FileOutputStream(src)) {
            out.write(payload);
        }
        FakeVideoMediaStoreProvider.reset(dest);
        Robolectric.buildContentProvider(FakeVideoMediaStoreProvider.class).create(MediaStore.AUTHORITY);

        // Let copy and flush complete, then trigger cancellation on the check immediately before
        // resolver.update(IS_PENDING = 0).
        AtomicInteger checksAfterFullCopy = new AtomicInteger(0);
        BooleanSupplier cancelRightBeforePublish = () ->
                dest.length() >= payload.length && checksAfterFullCopy.incrementAndGet() >= 2;

        try {
            DvrClipsStorage.saveMp4ToMovies(app, src, "PrePublishCancel.mp4", cancelRightBeforePublish);
            throw new AssertionError("Expected CancellationException right before MediaStore publication");
        } catch (CancellationException expected) {
            // Expected clean abort right before publication.
        } finally {
            src.delete();
        }
        assertEquals("Full file must have been copied before pre-publish check", payload.length, dest.length());
        assertEquals("IS_PENDING=0 update must not be called when cancelled right before publish",
                0, FakeVideoMediaStoreProvider.updateCallCount);
        assertNull(FakeVideoMediaStoreProvider.updatedValues);
        assertTrue("Pending MediaStore row must be deleted when cancelled right before publish",
                FakeVideoMediaStoreProvider.deleted);
        assertEquals(1, FakeVideoMediaStoreProvider.deleteCallCount);
        dest.delete();
    }

    @Test
    @Config(sdk = 28)
    public void storagePreQCancellationCleansUpPartialAndReservedFiles() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File src = File.createTempFile("src-preq-cancel-", ".mp4", app.getCacheDir());
        byte[] payload = new byte[3 * 64 * 1024];
        try (FileOutputStream out = new FileOutputStream(src)) {
            out.write(payload);
        }
        File moviesDir = new File(app.getExternalFilesDir(Environment.DIRECTORY_MOVIES), "Nightjar");
        if (moviesDir.isDirectory()) {
            File[] existing = moviesDir.listFiles();
            if (existing != null) {
                for (File f : existing) f.delete();
            }
        }
        BooleanSupplier cancelMidCopy = () -> {
            File[] files = moviesDir.listFiles();
            if (files == null) return false;
            for (File f : files) {
                if (f.getName().endsWith(".tmp") && f.length() >= 64 * 1024) {
                    return true;
                }
            }
            return false;
        };
        try {
            DvrClipsStorage.saveMp4ToMovies(app, src, "PreQCancel.mp4", cancelMidCopy);
            throw new AssertionError("Expected CancellationException on pre-Q mid-copy cancel");
        } catch (CancellationException expected) {
            // Expected clean abort.
        } finally {
            src.delete();
        }
        File[] remaining = moviesDir.listFiles();
        assertTrue("Pre-Q cancel must delete partial temp file and reserved destination",
                remaining == null || remaining.length == 0);
    }

    @Test
    public void clipsWorkCancelDuringMediaStorePublicationCleansUpAndSuppressesSuccessAndShare()
            throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File mediaOut = File.createTempFile("media-cancel-pub-", ".mp4", app.getCacheDir());
        FakeVideoMediaStoreProvider.reset(mediaOut);
        CountDownLatch enteredMediaStore = new CountDownLatch(1);
        CountDownLatch cancelDispatched = new CountDownLatch(1);
        FakeVideoMediaStoreProvider.onInsert = () -> {
            enteredMediaStore.countDown();
            try {
                assertTrue("Expected test to dispatch cancelDownload()",
                        cancelDispatched.await(5, TimeUnit.SECONDS));
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        };
        Robolectric.buildContentProvider(FakeVideoMediaStoreProvider.class).create(MediaStore.AUTHORITY);

        ComputerDetails host = NativeApiFixtures.nativeHost("cancel-pub-pc", "Studio PC", true);
        HostEndpoint endpoint = new HostEndpoint(host.uuid, "127.0.0.1", 47989, 47984,
                "pem", "uid", new byte[1], new byte[1]);
        NativeApiClient client = new NativeApiClient((ep, op, arg) -> {
            if ("capabilities".equals(op)) {
                return NativeApiFixtures.ok("{\"api_version\":1,\"host\":{\"version\":\"3.8.0\","
                        + "\"name\":\"PC\",\"unique_id\":\"U\"},\"features\":[\"stream.dvr\",\"stream.dvr.download\"],"
                        + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":false}}");
            }
            if ("dvr.clips".equals(op)) {
                return NativeApiFixtures.ok(CLIPS_JSON);
            }
            if ("dvr.clips.download".equals(op)) {
                Json.Obj req = Json.parseObject(arg);
                File dest = new File(req.getString("dest_path"));
                try (FileOutputStream out = new FileOutputStream(dest)) {
                    out.write("mp4bytes-for-publication".getBytes(StandardCharsets.UTF_8));
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
                return NativeApiFixtures.ok("{\"id\":\"" + req.getString("id") + "\",\"path\":\""
                        + dest.getAbsolutePath().replace("\\", "\\\\") + "\",\"bytes\":24}");
            }
            throw new AssertionError("Unexpected op: " + op);
        }, endpoint);

        DvrClipsActivity.ClipsWork work = new DvrClipsActivity.ClipsWork(app);
        work.clientFactory = (c, u) -> client;
        work.start(host, "uid");
        awaitUntil(() -> work.loaded);

        try {
            // Request save-and-share, then cancel while MediaStore publication is in progress.
            work.downloadClip(work.clips.get(0), true);
            assertTrue("Expected download to reach MediaStore publication",
                    enteredMediaStore.await(5, TimeUnit.SECONDS));
            work.cancelDownload();
            cancelDispatched.countDown();

            awaitUntil(() -> work.activeDownloadTitle == null);
            assertEquals("Cancelled publication must never flip IS_PENDING to 0",
                    0, FakeVideoMediaStoreProvider.updateCallCount);
            assertTrue("Pending MediaStore row must be cleaned up on cancel during publication",
                    FakeVideoMediaStoreProvider.deleted);
            assertNull("Share intent must be suppressed on cancel during publication",
                    work.shareEvent.getValue());
            assertNull("Cancelled save must not show an error banner", work.error);
            assertEquals("Success toast must be suppressed in favor of cancelled notice",
                    app.getString(R.string.dvr_clips_download_cancelled), work.toastEvent.getValue());
        } finally {
            cancelDispatched.countDown();
            FakeVideoMediaStoreProvider.onInsert = null;
            work.onCleared();
            mediaOut.delete();
        }
    }

    @Test
    public void storageMediaStoreZeroUpdatedRowsThrowsAndDeletesPendingUri() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File src = File.createTempFile("src-zero-rows-", ".mp4", app.getCacheDir());
        File dest = File.createTempFile("dest-zero-rows-", ".mp4", app.getCacheDir());
        try (FileOutputStream out = new FileOutputStream(src)) {
            out.write("ftypmp42-zero-rows-test".getBytes(StandardCharsets.UTF_8));
        }
        FakeVideoMediaStoreProvider.reset(dest);
        FakeVideoMediaStoreProvider.updateResult = 0;
        Robolectric.buildContentProvider(FakeVideoMediaStoreProvider.class).create(MediaStore.AUTHORITY);

        try {
            DvrClipsStorage.saveMp4ToMovies(app, src, "ZeroUpdatedRows.mp4");
            throw new AssertionError("Expected IOException when MediaStore update returns 0 rows");
        } catch (IOException expected) {
            assertTrue("Exception message should describe publication failure: " + expected.getMessage(),
                    expected.getMessage() != null && expected.getMessage().contains("publish"));
        } finally {
            src.delete();
            dest.delete();
        }
        assertNotNull(FakeVideoMediaStoreProvider.insertedValues);
        assertEquals(1, FakeVideoMediaStoreProvider.updateCallCount);
        assertTrue("Unpublished pending MediaStore row must be deleted when update returns 0",
                FakeVideoMediaStoreProvider.deleted);
        assertEquals(1, FakeVideoMediaStoreProvider.deleteCallCount);
    }

    @Test
    public void clipsWorkMediaStorePublicationFailureReportsErrorAndSuppressesSuccessAndShare()
            throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File mediaOut = File.createTempFile("media-zero-rows-", ".mp4", app.getCacheDir());
        FakeVideoMediaStoreProvider.reset(mediaOut);
        FakeVideoMediaStoreProvider.updateResult = 0;
        Robolectric.buildContentProvider(FakeVideoMediaStoreProvider.class).create(MediaStore.AUTHORITY);

        DvrClipsActivity.ClipsWork work = loadedDownloadWork(app);
        try {
            work.downloadClip(work.clips.get(0), true);
            awaitUntil(() -> work.activeDownloadTitle == null);
            assertTrue("Failed MediaStore publication must delete pending row",
                    FakeVideoMediaStoreProvider.deleted);
            assertNull("Share intent must not fire when MediaStore publication fails",
                    work.shareEvent.getValue());
            assertNull("Success toast must not fire when MediaStore publication fails",
                    work.toastEvent.getValue());
            assertNotNull("Failed MediaStore publication must surface visible error", work.error);
        } finally {
            work.onCleared();
            mediaOut.delete();
        }
    }

    @Test
    public void clearingAfterWorkerReturnsBeforeUiAcknowledgesDeletesPublication() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File mediaOut = File.createTempFile("media-cleared-", ".mp4", app.getCacheDir());
        FakeVideoMediaStoreProvider.reset(mediaOut);
        Robolectric.buildContentProvider(FakeVideoMediaStoreProvider.class).create(MediaStore.AUTHORITY);
        DvrClipsActivity.ClipsWork work = loadedDownloadWork(app);
        java.util.concurrent.ExecutorService worker =
                org.robolectric.util.ReflectionHelpers.getField(work, "executor");
        try {
            work.downloadClip(work.clips.get(0), true);
            // Fence the serial worker without dispatching the pending main-looper callback.
            worker.submit(() -> {}).get(5, TimeUnit.SECONDS);
            assertEquals(1, FakeVideoMediaStoreProvider.updateCallCount);
            assertEquals(0, FakeVideoMediaStoreProvider.deleteCallCount);
            work.onCleared();
            assertTrue(worker.isShutdown());
            assertTrue(FakeVideoMediaStoreProvider.deletion.await(5, TimeUnit.SECONDS));
            ShadowLooper.idleMainLooper();
            assertEquals(1, FakeVideoMediaStoreProvider.deleteCallCount);
            assertNull(work.shareEvent.getValue());
            assertNull(work.toastEvent.getValue());
        } finally {
            if (!worker.isShutdown()) work.onCleared();
            mediaOut.delete();
        }
    }

    private static DvrClipsActivity.ClipsWork loadedDownloadWork(Application app) throws Exception {
        ComputerDetails host = NativeApiFixtures.nativeHost("fail-pub-pc", "Studio PC", true);
        HostEndpoint endpoint = new HostEndpoint(host.uuid, "127.0.0.1", 47989, 47984,
                "pem", "uid", new byte[1], new byte[1]);
        NativeApiClient client = new NativeApiClient((ep, op, arg) -> {
            if ("capabilities".equals(op)) {
                return NativeApiFixtures.ok("{\"api_version\":1,\"host\":{\"version\":\"3.8.0\","
                        + "\"name\":\"PC\",\"unique_id\":\"U\"},\"features\":[\"stream.dvr\",\"stream.dvr.download\"],"
                        + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":false}}");
            }
            if ("dvr.clips".equals(op)) {
                return NativeApiFixtures.ok(CLIPS_JSON);
            }
            if ("dvr.clips.download".equals(op)) {
                Json.Obj req = Json.parseObject(arg);
                File dest = new File(req.getString("dest_path"));
                try (FileOutputStream out = new FileOutputStream(dest)) {
                    out.write("mp4bytes".getBytes(StandardCharsets.UTF_8));
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
                return NativeApiFixtures.ok("{\"id\":\"" + req.getString("id") + "\",\"path\":\""
                        + dest.getAbsolutePath().replace("\\", "\\\\") + "\",\"bytes\":8}");
            }
            throw new AssertionError("Unexpected op: " + op);
        }, endpoint);

        DvrClipsActivity.ClipsWork work = new DvrClipsActivity.ClipsWork(app);
        work.clientFactory = (c, u) -> client;
        work.start(host, "uid");
        awaitUntil(() -> work.loaded);
        return work;
    }

    private static void awaitUntil(java.util.function.BooleanSupplier done) throws InterruptedException {
        long deadline = System.currentTimeMillis() + 5000;
        while (System.currentTimeMillis() < deadline) {
            ShadowLooper.idleMainLooper();
            if (done.getAsBoolean()) return;
            Thread.sleep(15);
        }
        ShadowLooper.idleMainLooper();
        assertTrue("Timed out waiting for async ClipsWork completion", done.getAsBoolean());
    }

    private static com.google.android.material.button.MaterialButton findButton(
            com.limelight.ui.ActionSheet sheet, String label) {
        return findButton(sheet.findViewById(android.R.id.content), label);
    }

    private static com.google.android.material.button.MaterialButton findButton(
            android.view.View root, String label) {
        if (root instanceof com.google.android.material.button.MaterialButton) {
            CharSequence text = ((com.google.android.material.button.MaterialButton) root).getText();
            if (text != null && text.toString().startsWith(label)) {
                return (com.google.android.material.button.MaterialButton) root;
            }
        }
        if (root instanceof android.view.ViewGroup) {
            android.view.ViewGroup group = (android.view.ViewGroup) root;
            for (int i = 0; i < group.getChildCount(); i++) {
                com.google.android.material.button.MaterialButton found = findButton(group.getChildAt(i), label);
                if (found != null) return found;
            }
        }
        return null;
    }
}
