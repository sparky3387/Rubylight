/**
 * Local MediaStore video storage and Android share-sheet helpers for {@link DvrClipsActivity}:
 * publishes downloaded host DVR MP4 clips into {@code Movies/Nightjar} with zero runtime storage
 * permissions on Android 10+ and creates {@code ACTION_SEND} ({@code video/mp4}) share intents.
 */
package com.limelight;

import android.content.ClipData;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.media.MediaScannerConnection;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.provider.MediaStore;

import androidx.core.content.FileProvider;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.Locale;
import java.util.concurrent.CancellationException;
import java.util.function.BooleanSupplier;

/** Saves downloaded MP4 clips into {@code Movies/Nightjar} and builds share intents. */
public final class DvrClipsStorage {
    /** MediaStore relative directory for saved DVR clips on Android 10+. */
    public static final String RELATIVE_DIR = Environment.DIRECTORY_MOVIES + "/Nightjar";
    public static final String MIME_MP4 = "video/mp4";
    private static final int COPY_BUFFER_BYTES = 64 * 1024;

    private DvrClipsStorage() { }

    /** Creates a temporary staging file in the app cache for {@code dvr.clips.download}. */
    static File createStagingFile(Context context, String clipId) throws IOException {
        File dir = new File(context.getCacheDir(), "clips");
        if (!dir.isDirectory() && !dir.mkdirs()) {
            throw new IOException("Could not create clip staging directory");
        }
        return File.createTempFile("clip-" + sanitizeClipId(clipId) + "-", ".mp4.part", dir);
    }

    private static String sanitizeClipId(String clipId) {
        if (clipId == null) return "clip";
        StringBuilder sb = new StringBuilder(Math.min(clipId.length(), 64));
        for (int i = 0; i < clipId.length() && sb.length() < 64; i++) {
            char c = clipId.charAt(i);
            if ((c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9')
                    || c == '_' || c == '-') {
                sb.append(c);
            }
        }
        return sb.length() == 0 ? "clip" : sb.toString();
    }

    /** Strips path components and unsafe filesystem characters, keeping a safe {@code .mp4} basename. */
    static String sanitizeFilename(String filename) {
        if (filename == null) return "clip.mp4";
        String trimmed = filename.trim();
        if (trimmed.isEmpty()) return "clip.mp4";
        int slash = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'));
        String base = slash >= 0 ? trimmed.substring(slash + 1) : trimmed;
        StringBuilder sb = new StringBuilder(base.length());
        for (int i = 0; i < base.length(); i++) {
            char c = base.charAt(i);
            if (c < 0x20 || c == 0x7F || c == '/' || c == '\\' || c == ':'
                    || c == '*' || c == '?' || c == '"' || c == '<' || c == '>' || c == '|') {
                sb.append('_');
            } else {
                sb.append(c);
            }
        }
        String cleaned = sb.toString().trim();
        while (cleaned.startsWith(".")) {
            cleaned = cleaned.substring(1);
        }
        if (cleaned.isEmpty()) {
            return "clip.mp4";
        }
        if (!cleaned.toLowerCase(Locale.ROOT).endsWith(".mp4")) {
            cleaned = cleaned + ".mp4";
        }
        return cleaned;
    }

    /**
     * Copies {@code sourceMp4} into {@code Movies/Nightjar} via {@link MediaStore.Video} (API 29+)
     * or app external Movies directory (API 25-28) and returns a shareable {@link Uri}.
     */
    public static Uri saveMp4ToMovies(Context context, File sourceMp4, String filename) throws IOException {
        return saveMp4ToMovies(context, sourceMp4, filename, null);
    }

    /**
     * Copies {@code sourceMp4} into {@code Movies/Nightjar} via {@link MediaStore.Video} (API 29+)
     * or app external Movies directory (API 25-28) and returns a shareable {@link Uri}.
     *
     * <p>When {@code cancelled} reports {@code true} (or the calling thread is interrupted) before
     * or during the copy or immediately before publication, throws {@link CancellationException}
     * and cleans up any pending MediaStore row or partial file.
     */
    public static Uri saveMp4ToMovies(Context context, File sourceMp4, String filename,
                                      BooleanSupplier cancelled) throws IOException {
        checkNotCancelled(cancelled);
        if (sourceMp4 == null || !sourceMp4.isFile()) {
            throw new IOException("Downloaded clip file is missing");
        }
        String safeName = sanitizeFilename(filename);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            ContentResolver resolver = context.getContentResolver();
            ContentValues values = new ContentValues();
            values.put(MediaStore.Video.Media.DISPLAY_NAME, safeName);
            values.put(MediaStore.Video.Media.MIME_TYPE, MIME_MP4);
            values.put(MediaStore.Video.Media.RELATIVE_PATH, RELATIVE_DIR);
            values.put(MediaStore.Video.Media.IS_PENDING, 1);
            Uri uri = resolver.insert(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, values);
            if (uri == null) {
                throw new IOException("MediaStore rejected clip entry");
            }
            boolean published = false;
            try {
                checkNotCancelled(cancelled);
                try (InputStream in = new FileInputStream(sourceMp4);
                     OutputStream out = resolver.openOutputStream(uri, "w")) {
                    if (out == null) {
                        throw new IOException("Could not open MediaStore video stream");
                    }
                    copy(in, out, cancelled);
                    checkNotCancelled(cancelled);
                    out.flush();
                }
                checkNotCancelled(cancelled);
                ContentValues ready = new ContentValues();
                ready.put(MediaStore.Video.Media.IS_PENDING, 0);
                int updated = resolver.update(uri, ready, null, null);
                if (updated != 1) {
                    throw new IOException("MediaStore failed to publish clip entry (updated=" + updated + ")");
                }
                checkNotCancelled(cancelled);
                published = true;
                return uri;
            } finally {
                if (!published) {
                    try {
                        resolver.delete(uri, null, null);
                    } catch (RuntimeException ignored) {
                    }
                }
            }
        }
        File base = context.getExternalFilesDir(Environment.DIRECTORY_MOVIES);
        if (base == null) {
            throw new IOException("External movies storage unavailable");
        }
        File dir = new File(base, "Nightjar");
        if (!dir.isDirectory() && !dir.mkdirs()) {
            throw new IOException("Could not create Movies/Nightjar directory");
        }
        checkNotCancelled(cancelled);
        File dest = uniqueFile(dir, safeName);
        File tempFile = null;
        boolean published = false;
        try {
            checkNotCancelled(cancelled);
            tempFile = File.createTempFile(".nightjar_clip_", ".tmp", dir);
            try (InputStream in = new FileInputStream(sourceMp4);
                 FileOutputStream out = new FileOutputStream(tempFile)) {
                copy(in, out, cancelled);
                checkNotCancelled(cancelled);
                out.flush();
                try {
                    out.getFD().sync();
                } catch (IOException ignored) {
                    // Best-effort sync on virtual/emulated filesystems.
                }
            }
            checkNotCancelled(cancelled);
            if (!tempFile.renameTo(dest)) {
                if (!dest.delete() || !tempFile.renameTo(dest)) {
                    throw new IOException("Could not commit clip file");
                }
            }
            checkNotCancelled(cancelled);
            published = true;
        } finally {
            if (!published) {
                if (tempFile != null) {
                    tempFile.delete();
                }
                dest.delete();
            }
        }
        MediaScannerConnection.scanFile(context, new String[] {dest.getAbsolutePath()},
                new String[] {MIME_MP4}, null);
        return FileProvider.getUriForFile(context, context.getPackageName() + ".reports", dest);
    }

    /** Best-effort deletion of a saved clip URI when cancellation races with completion. */
    static void deleteQuietly(Context context, Uri uri) {
        if (context == null || uri == null) return;
        try {
            context.getContentResolver().delete(uri, null, null);
        } catch (RuntimeException ignored) {
        }
    }

    /** Builds an Android {@link Intent#ACTION_SEND} intent for sharing a saved {@code video/mp4} clip. */
    public static Intent createShareIntent(Uri videoUri, String title) {
        Intent send = new Intent(Intent.ACTION_SEND);
        send.setType(MIME_MP4);
        send.putExtra(Intent.EXTRA_STREAM, videoUri);
        if (title != null && !title.isEmpty()) {
            send.putExtra(Intent.EXTRA_SUBJECT, title);
        }
        send.setClipData(ClipData.newRawUri(title, videoUri));
        send.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        return send;
    }

    /** Atomically reserves a unique file path inside {@code dir}, appending {@code _1}, {@code _2}, ... on collision. */
    static File uniqueFile(File dir, String name) throws IOException {
        int dot = name.lastIndexOf('.');
        String stem = dot > 0 ? name.substring(0, dot) : name;
        String ext = dot > 0 ? name.substring(dot) : "";
        for (int attempt = 0; attempt < 10_000; attempt++) {
            String candidateName = attempt == 0 ? name : stem + "_" + attempt + ext;
            File candidate = new File(dir, candidateName);
            if (candidate.createNewFile()) {
                return candidate;
            }
        }
        throw new IOException("Could not reserve unique clip filename for " + name);
    }

    private static void checkNotCancelled(BooleanSupplier cancelled) {
        if ((cancelled != null && cancelled.getAsBoolean()) || Thread.currentThread().isInterrupted()) {
            throw new CancellationException("Clip save cancelled");
        }
    }

    private static void copy(InputStream in, OutputStream out, BooleanSupplier cancelled) throws IOException {
        byte[] buffer = new byte[COPY_BUFFER_BYTES];
        checkNotCancelled(cancelled);
        int read;
        while ((read = in.read(buffer)) != -1) {
            checkNotCancelled(cancelled);
            out.write(buffer, 0, read);
        }
    }
}
