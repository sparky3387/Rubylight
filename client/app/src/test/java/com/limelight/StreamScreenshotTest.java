/**
 * Unit tests for {@link StreamScreenshot}: pure video-surface PixelCopy capture, PNG encoding into
 * MediaStore {@code Pictures/Nightjar}, filename sanitization, dimension clamping, and error cleanup.
 */
package com.limelight;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.content.ContentProvider;
import android.content.ContentValues;
import android.database.Cursor;
import android.graphics.Color;
import android.graphics.SurfaceTexture;
import android.net.Uri;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.provider.MediaStore;
import android.view.PixelCopy;
import android.view.Surface;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.GraphicsMode;
import org.robolectric.shadows.ShadowLooper;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileNotFoundException;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicReference;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
public class StreamScreenshotTest {

    /** Minimal in-process MediaStore provider recording inserted rows, updates, deletes, and PNG bytes. */
    public static final class FakeMediaStoreProvider extends ContentProvider {
        static ContentValues insertedValues;
        static ContentValues updatedValues;
        static boolean deleted;
        static int updateResult;
        static File backingFile;

        static void reset(File file) {
            insertedValues = null;
            updatedValues = null;
            deleted = false;
            updateResult = 1;
            backingFile = file;
        }

        @Override public boolean onCreate() { return true; }

        @Override
        public Uri insert(Uri uri, ContentValues values) {
            insertedValues = new ContentValues(values);
            return Uri.withAppendedPath(uri, "42");
        }

        @Override
        public int update(Uri uri, ContentValues values, String selection, String[] selectionArgs) {
            updatedValues = new ContentValues(values);
            return updateResult;
        }

        @Override
        public int delete(Uri uri, String selection, String[] selectionArgs) {
            deleted = true;
            return 1;
        }

        @Override
        public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
            return ParcelFileDescriptor.open(backingFile,
                    ParcelFileDescriptor.MODE_CREATE | ParcelFileDescriptor.MODE_READ_WRITE | ParcelFileDescriptor.MODE_TRUNCATE);
        }

        @Override public Cursor query(Uri u, String[] p, String s, String[] sa, String so) { return null; }
        @Override public String getType(Uri uri) { return "image/png"; }
    }

    @Test
    public void buildFilenameSanitizesAppTitleAndTargetSizeBoundsResolution() {
        String name = StreamScreenshot.buildFilename("Hollow Peaks: Deluxe / Edition!", 1_700_000_000_000L);
        assertTrue(name.startsWith("Nightjar_Hollow_Peaks_Deluxe_Edition_"));
        assertTrue(name.endsWith(".png"));
        assertFalse(name.contains("/"));
        assertFalse(name.contains(":"));

        String bare = StreamScreenshot.buildFilename("   ", 1_700_000_000_123L);
        assertTrue("Expected millisecond-precision filename, got: " + bare,
                bare.matches("Nightjar_\\d{8}_\\d{6}_\\d{3}\\.png"));
        assertTrue(bare.endsWith("_123.png"));
        assertFalse("Distinct milliseconds produce distinct filenames",
                bare.equals(StreamScreenshot.buildFilename("   ", 1_700_000_000_124L)));

        assertArrayEquals(new int[] {2560, 1440}, StreamScreenshot.targetSize(2560, 1440, 1080, 720));
        assertArrayEquals(new int[] {1080, 720}, StreamScreenshot.targetSize(0, 0, 1080, 720));
        assertNull(StreamScreenshot.targetSize(0, 0, 0, 0));
        // Over 4K clamps longest edge to 3840 preserving aspect ratio.
        assertArrayEquals(new int[] {3840, 2160}, StreamScreenshot.targetSize(7680, 4320, 1920, 1080));
    }

    @Test
    public void captureWithSurfaceWritesValidPngToMediaStorePicturesNightjarAndPublishes() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File outFile = File.createTempFile("shot-test-", ".png", app.getCacheDir());
        FakeMediaStoreProvider.reset(outFile);
        Robolectric.buildContentProvider(FakeMediaStoreProvider.class).create(MediaStore.AUTHORITY);

        SurfaceTexture texture = new SurfaceTexture(0);
        Surface surface = new Surface(texture) {
            @Override public boolean isValid() { return true; }
        };
        AtomicReference<String> savedName = new AtomicReference<>();
        AtomicReference<String> failure = new AtomicReference<>();
        AtomicBoolean cleanedUp = new AtomicBoolean();
        Handler main = new Handler(Looper.getMainLooper());
        try {
            StreamScreenshot.captureWithSurface(app, surface, 64, 36, "Nightjar_Test.png",
                    (src, dest, listener, handler) -> {
                        dest.eraseColor(Color.rgb(220, 20, 60));
                        listener.onPixelCopyFinished(PixelCopy.SUCCESS);
                    },
                    main, main, () -> cleanedUp.set(true),
                    new StreamScreenshot.Callback() {
                        @Override public void onSaved(String filename) { savedName.set(filename); }
                        @Override public void onFailed(String reason) { failure.set(reason); }
                    });
            ShadowLooper.idleMainLooper();
        } finally {
            surface.release();
            texture.release();
        }

        assertNull("Expected zero failure, got: " + failure.get(), failure.get());
        assertEquals("Nightjar_Test.png", savedName.get());
        assertTrue("HandlerThread cleanup invoked", cleanedUp.get());
        assertNotNull(FakeMediaStoreProvider.insertedValues);
        assertEquals("Nightjar_Test.png", FakeMediaStoreProvider.insertedValues.getAsString(MediaStore.Images.Media.DISPLAY_NAME));
        assertEquals("image/png", FakeMediaStoreProvider.insertedValues.getAsString(MediaStore.Images.Media.MIME_TYPE));
        assertEquals(StreamScreenshot.RELATIVE_DIR, FakeMediaStoreProvider.insertedValues.getAsString(MediaStore.Images.Media.RELATIVE_PATH));
        assertEquals(Integer.valueOf(1), FakeMediaStoreProvider.insertedValues.getAsInteger(MediaStore.Images.Media.IS_PENDING));
        assertNotNull(FakeMediaStoreProvider.updatedValues);
        assertEquals(Integer.valueOf(0), FakeMediaStoreProvider.updatedValues.getAsInteger(MediaStore.Images.Media.IS_PENDING));
        assertFalse(FakeMediaStoreProvider.deleted);

        // Verify real PNG magic signature was written.
        byte[] header = new byte[8];
        try (FileInputStream in = new FileInputStream(outFile)) {
            assertEquals(8, in.read(header));
        }
        assertArrayEquals(new byte[] {(byte) 0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A}, header);
        outFile.delete();
    }

    @Test
    public void captureWithSurfaceHandlesPixelCopyFailureAndInvalidSurfaceCleanly() {
        Application app = RuntimeEnvironment.getApplication();
        SurfaceTexture texture = new SurfaceTexture(0);
        boolean[] valid = {true};
        Surface surface = new Surface(texture) {
            @Override public boolean isValid() { return valid[0]; }
        };
        List<String> failures = new ArrayList<>();
        Handler main = new Handler(Looper.getMainLooper());
        try {
            StreamScreenshot.captureWithSurface(app, surface, 64, 36, "Nightjar_Fail.png",
                    (src, dest, listener, handler) -> listener.onPixelCopyFinished(PixelCopy.ERROR_SOURCE_NO_DATA),
                    main, main, null,
                    new StreamScreenshot.Callback() {
                        @Override public void onSaved(String filename) { throw new AssertionError("should not save"); }
                        @Override public void onFailed(String reason) { failures.add(reason); }
                    });
            ShadowLooper.idleMainLooper();
            assertEquals(1, failures.size());
            assertTrue(failures.get(0).contains("PixelCopy"));

            // Invalid (released) surface fails gracefully without throwing.
            valid[0] = false;
            failures.clear();
            StreamScreenshot.captureWithSurface(app, surface, 64, 36, "Nightjar_Gone.png",
                    (src, dest, listener, handler) -> { throw new AssertionError("must not invoke copier"); },
                    main, main, null,
                    new StreamScreenshot.Callback() {
                        @Override public void onSaved(String filename) { throw new AssertionError("should not save"); }
                        @Override public void onFailed(String reason) { failures.add(reason); }
                    });
            ShadowLooper.idleMainLooper();
            assertEquals(1, failures.size());
        } finally {
            surface.release();
            texture.release();
        }
    }

    @Test
    public void zeroUpdatedRowsFailsAndDeletesPendingScreenshot() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        File out = File.createTempFile("shot-zero-", ".png", app.getCacheDir());
        FakeMediaStoreProvider.reset(out);
        FakeMediaStoreProvider.updateResult = 0;
        Robolectric.buildContentProvider(FakeMediaStoreProvider.class).create(MediaStore.AUTHORITY);
        android.graphics.Bitmap bitmap = android.graphics.Bitmap.createBitmap(8, 8,
                android.graphics.Bitmap.Config.ARGB_8888);
        try {
            org.junit.Assert.assertThrows(java.io.IOException.class,
                    () -> StreamScreenshot.savePng(app, bitmap, "unpublished.png"));
            assertNotNull(FakeMediaStoreProvider.updatedValues);
            assertTrue(FakeMediaStoreProvider.deleted);
        } finally {
            bitmap.recycle();
            out.delete();
        }
    }

    @Test @Config(sdk = 28)
    public void failedLegacyTempCreationRemovesReservedDestination() throws Exception {
        File dir = RuntimeEnvironment.getApplication().getCacheDir();
        File reserved = StreamScreenshot.uniqueFile(dir, "reservation.png");
        android.graphics.Bitmap bitmap = android.graphics.Bitmap.createBitmap(8, 8,
                android.graphics.Bitmap.Config.ARGB_8888);
        try {
            // A regular file cannot hold a temporary child, even on a privileged test worker.
            org.junit.Assert.assertThrows(java.io.IOException.class,
                    () -> StreamScreenshot.writeReservedPng(bitmap, reserved, reserved));
            assertFalse(reserved.exists());
        } finally {
            bitmap.recycle();
            reserved.delete();
        }
    }

    @Test @Config(sdk = 28)
    public void failedLegacyEncodingRemovesReservationAndTemporaryFile() {
        Application app = RuntimeEnvironment.getApplication();
        File dir = new File(app.getExternalFilesDir(android.os.Environment.DIRECTORY_PICTURES), "Nightjar");
        String[] before = dir.list();
        android.graphics.Bitmap bitmap = android.graphics.Bitmap.createBitmap(8, 8,
                android.graphics.Bitmap.Config.ARGB_8888);
        bitmap.recycle();
        org.junit.Assert.assertThrows(IllegalStateException.class,
                () -> StreamScreenshot.savePng(app, bitmap, "failed.png"));
        assertArrayEquals(before == null ? new String[0] : before, dir.list());
    }

    @Test
    @Config(sdk = 28)
    public void api28RapidSameNameSavesProduceDistinctValidPngFilesWithoutOverwriting() throws Exception {
        Application app = RuntimeEnvironment.getApplication();
        android.graphics.Bitmap firstBmp = android.graphics.Bitmap.createBitmap(16, 16,
                android.graphics.Bitmap.Config.ARGB_8888);
        android.graphics.Bitmap secondBmp = android.graphics.Bitmap.createBitmap(16, 16,
                android.graphics.Bitmap.Config.ARGB_8888);
        firstBmp.eraseColor(Color.RED);
        secondBmp.eraseColor(Color.BLUE);
        File f1 = null;
        File f2 = null;
        try {
            String sameName = "Nightjar_Rapid_20261220_094500_001.png";
            Uri uri1 = StreamScreenshot.savePng(app, firstBmp, sameName);
            Uri uri2 = StreamScreenshot.savePng(app, secondBmp, sameName);
            assertNotNull(uri1);
            assertNotNull(uri2);
            f1 = new File(uri1.getPath());
            f2 = new File(uri2.getPath());
            assertTrue(f1.exists());
            assertTrue(f2.exists());
            assertFalse("Same-millisecond saves must reserve distinct paths",
                    f1.getAbsolutePath().equals(f2.getAbsolutePath()));
            assertEquals(sameName, f1.getName());
            assertEquals("Nightjar_Rapid_20261220_094500_001_1.png", f2.getName());

            byte[] pngMagic = new byte[] {(byte) 0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A};
            for (File file : new File[] {f1, f2}) {
                byte[] header = new byte[8];
                try (FileInputStream in = new FileInputStream(file)) {
                    assertEquals(8, in.read(header));
                }
                assertArrayEquals("Saved screenshot must be a valid PNG", pngMagic, header);
            }
        } finally {
            firstBmp.recycle();
            secondBmp.recycle();
            if (f1 != null) f1.delete();
            if (f2 != null) f2.delete();
        }
    }
}
