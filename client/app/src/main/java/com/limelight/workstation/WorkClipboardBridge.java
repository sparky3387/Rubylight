/** Android ClipboardManager bridge for live Nightjar Workstation clipboard sync. */
package com.limelight.workstation;

import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.os.Build;
import android.os.PersistableBundle;

import androidx.core.content.FileProvider;

import com.limelight.BuildConfig;
import com.limelight.utils.BrowserInviteClipboard;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.util.Arrays;
import java.util.UUID;
import java.util.concurrent.Executor;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicLong;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;

/**
 * Bridges the Android local clipboard to a live Work session. It strictly checks the host
 * grants ({@link WorkHostState.Grants#clipboardRead} for host-to-device pastes and
 * {@link WorkHostState.Grants#clipboardWrite} for device-to-host copies) on every poll and
 * change, suppresses echo loops using host revision tracking and last-applied text, and detaches
 * the platform listener immediately on detach, revocation, handoff or isolation loss. Clipboard
 * contents are never logged or included in string representations.
 *
 * <p>{@link LocalClipboard} is injectable so JVM/Robolectric tests never touch Android IPC.
 */
public final class WorkClipboardBridge {
    /** Receives local clipboard text that the session may write to the host. */
    public interface Listener {
        void onLocalClipboardText(@NonNull String text);

        /** Receives an RGBA clipboard image that the session may write to the host. */
        default void onLocalClipboardImage(@NonNull Image image) {
        }
    }

    /** One tightly packed RGBA8 clipboard image. Contents are never logged. */
    public static final class Image {
        public final int width;
        public final int height;
        private final byte[] rgba;

        public Image(int width, int height, @NonNull byte[] rgba) {
            if (rgba == null || width <= 0 || height <= 0
                    || (long) width * height * 4L != rgba.length) {
                throw new IllegalArgumentException("clipboard image dimensions");
            }
            this.width = width;
            this.height = height;
            this.rgba = rgba.clone();
        }

        private Image(int width, int height, @NonNull byte[] rgba, boolean adopt) {
            this.width = width;
            this.height = height;
            this.rgba = adopt ? rgba : rgba.clone();
        }

        static Image adopt(int width, int height, @NonNull byte[] rgba) {
            if (rgba == null || width <= 0 || height <= 0
                    || (long) width * height * 4L != rgba.length) {
                throw new IllegalArgumentException("clipboard image dimensions");
            }
            return new Image(width, height, rgba, true);
        }

        @NonNull
        public byte[] rgba() {
            return rgba.clone();
        }

        @NonNull
        byte[] rawRgba() {
            return rgba;
        }

        public int byteCount() {
            return rgba.length;
        }

        public void wipe() {
            java.util.Arrays.fill(rgba, (byte) 0);
        }

        @Override
        public String toString() {
            return "Image{width=" + width + ",height=" + height + "}";
        }
    }

    /** Testable local clipboard seam. Image methods default to unsupported for text fakes. */
    public interface LocalClipboard {
        @Nullable String readText();

        boolean writeText(@NonNull String text);

        void setListener(@Nullable Runnable listener);

        void clearListener();

        @Nullable default Image readImage() {
            return null;
        }

        default boolean writeImage(@NonNull Image image) {
            return false;
        }

        /** Clears system clipboard ONLY if it still carries this session's marker, plus dedicated files. */
        default void clearOwnedClipboard() {
        }
    }

    private static final String CLIP_OWNER_KEY = "com.limelight.workstation.CLIP_OWNER";
    private static final int MAX_ENCODED_IMAGE_BYTES = 32 * 1024 * 1024;
    private static final Executor DEFAULT_IMAGE_DECODER = Executors.newSingleThreadExecutor(r -> {
        Thread thread = new Thread(r, "nightjar-work-clipboard");
        thread.setDaemon(true);
        return thread;
    });

    private final LocalClipboard clipboard;
    private final Executor imageExecutor;
    private final AtomicLong listenerGeneration = new AtomicLong(1L);
    @Nullable private Listener listener;
    private boolean readGranted;
    private boolean writeGranted;
    private boolean listening;
    private long lastIncomingRevision;
    private long localClipboardFenceRevision;
    @Nullable private LastSyncedSelection lastSyncedSelection;
    private boolean applyingRemote;

    /** Single active synchronized selection across text/image and both directions so A -> B -> A is never suppressed. */
    private static final class LastSyncedSelection {
        @Nullable final String text;
        @Nullable final ImageEcho image;
        final boolean fromRemote;

        private LastSyncedSelection(@Nullable String text, @Nullable ImageEcho image,
                                    boolean fromRemote) {
            this.text = text;
            this.image = image;
            this.fromRemote = fromRemote;
        }

        static LastSyncedSelection text(@NonNull String text, boolean fromRemote) {
            return new LastSyncedSelection(text, null, fromRemote);
        }

        static LastSyncedSelection image(@NonNull ImageEcho image, boolean fromRemote) {
            return new LastSyncedSelection(null, image, fromRemote);
        }

        boolean matchesText(@NonNull String candidate) {
            return text != null && text.equals(candidate);
        }

        boolean matchesImage(@NonNull ImageEcho candidate) {
            return image != null && image.equals(candidate);
        }
    }

    private static final class ImageEcho {
        final int width;
        final int height;
        final long hash;

        ImageEcho(int width, int height, byte[] rgba) {
            this.width = width;
            this.height = height;
            long value = 0xcbf29ce484222325L;
            for (int i = 0; i < rgba.length; i++) {
                value ^= rgba[i] & 0xFFL;
                value *= 0x100000001b3L;
            }
            this.hash = value;
        }

        @Override
        public boolean equals(Object other) {
            if (!(other instanceof ImageEcho)) return false;
            ImageEcho echo = (ImageEcho) other;
            return width == echo.width && height == echo.height && hash == echo.hash;
        }

        @Override
        public int hashCode() {
            return 31 * (31 * width + height) + (int) (hash ^ (hash >>> 32));
        }
    }

    /** Uses the platform {@link ClipboardManager} when {@code context} is available. */
    public WorkClipboardBridge(@Nullable Context context, @NonNull Listener listener) {
        this(context == null ? new NullClipboard() : new AndroidClipboard(context), listener,
                context == null ? Runnable::run : DEFAULT_IMAGE_DECODER);
    }

    /** Test/preview constructor with an injectable local clipboard seam. */
    public WorkClipboardBridge(@NonNull LocalClipboard clipboard, @Nullable Listener listener) {
        this(clipboard, listener, Runnable::run);
    }

    /** Test/preview constructor with injectable local clipboard and image-decode executor. */
    public WorkClipboardBridge(@NonNull LocalClipboard clipboard, @Nullable Listener listener,
                               @NonNull Executor imageExecutor) {
        if (clipboard == null) throw new IllegalArgumentException("clipboard");
        if (imageExecutor == null) throw new IllegalArgumentException("imageExecutor");
        this.clipboard = clipboard;
        this.listener = listener;
        this.imageExecutor = imageExecutor;
    }

    /** Replaces the local-clipboard listener (wired by the session controller). */
    public synchronized void setListener(@Nullable Listener listener) {
        this.listener = listener;
    }

    /**
     * Applies current host grants and local user toggles, double-checking the raw
     * {@code grants.clipboardRead} / {@code grants.clipboardWrite} fields before enabling either
     * direction.
     */
    public synchronized void sync(@Nullable WorkHostState.Grants grants,
                                  boolean readToggle, boolean writeToggle) {
        boolean read = grants != null && grants.clipboardRead && readToggle;
        boolean write = grants != null && grants.clipboardWrite && writeToggle;
        updateGrants(read, write);
    }

    /** Enables or disables the two clipboard directions; disables detach the platform listener. */
    public synchronized void updateGrants(boolean read, boolean write) {
        if (readGranted == read && writeGranted == write) return;
        boolean wasRead = readGranted;
        readGranted = read;
        writeGranted = write;
        if (!read && !write) {
            listenerGeneration.incrementAndGet();
            clearTracking();
        }
        if (write) {
            if (!listening) {
                final long registeredGen = listenerGeneration.incrementAndGet();
                clipboard.setListener(() -> onPlatformClipboardChanged(registeredGen));
                listening = true;
            }
        } else if (listening) {
            listenerGeneration.incrementAndGet();
            clipboard.clearListener();
            listening = false;
            if (lastSyncedSelection != null && !lastSyncedSelection.fromRemote) {
                lastSyncedSelection = null;
            }
        }
        if (!read) {
            // Never apply a stale remote paste or leave session-owned remote clips after read withdrawal.
            if (lastSyncedSelection != null && lastSyncedSelection.fromRemote) {
                lastSyncedSelection = null;
            }
            if (wasRead) {
                try {
                    clipboard.clearOwnedClipboard();
                } catch (RuntimeException ignored) {
                }
            }
        }
    }

    /**
     * Applies one granted host clipboard item. Returns true only when it was written locally.
     * Revisions must advance monotonically; echoed remote text and empty items are ignored.
     */
    public synchronized boolean applyRemote(long revision, @Nullable String text) {
        if (!readGranted || text == null || text.isEmpty()) return false;
        if (revision == 0L || Long.compareUnsigned(revision, lastIncomingRevision) <= 0
                || isFenced(revision)) {
            return false;
        }
        lastIncomingRevision = revision;
        if (lastSyncedSelection != null && lastSyncedSelection.matchesText(text)) {
            return false;
        }
        LastSyncedSelection previous = lastSyncedSelection;
        lastSyncedSelection = LastSyncedSelection.text(text, true);
        applyingRemote = true;
        boolean written;
        try {
            written = clipboard.writeText(text);
        } catch (RuntimeException failure) {
            written = false;
        } finally {
            applyingRemote = false;
        }
        if (!written) lastSyncedSelection = previous;
        return written;
    }

    /** Applies one granted host RGBA clipboard image. Returns true only when written locally. */
    public synchronized boolean applyRemoteImage(long revision, int width, int height,
                                                @Nullable byte[] rgba) {
        if (!readGranted || rgba == null || width <= 0 || height <= 0
                || (long) width * height * 4L != rgba.length) return false;
        if (revision == 0L || Long.compareUnsigned(revision, lastIncomingRevision) <= 0
                || isFenced(revision)) {
            return false;
        }
        lastIncomingRevision = revision;
        ImageEcho echo = new ImageEcho(width, height, rgba);
        if (lastSyncedSelection != null && lastSyncedSelection.matchesImage(echo)) return false;
        LastSyncedSelection previous = lastSyncedSelection;
        lastSyncedSelection = LastSyncedSelection.image(echo, true);
        applyingRemote = true;
        boolean written;
        try {
            written = clipboard.writeImage(new Image(width, height, rgba));
        } catch (RuntimeException failure) {
            written = false;
        } finally {
            applyingRemote = false;
        }
        if (!written) lastSyncedSelection = previous;
        return written;
    }

    /** Maximum clipboard text size (1 MiB UTF-16 including the terminator). */
    public static final int MAX_TEXT_BYTES = 1024 * 1024;
    private static final int MAX_TEXT_UTF16_UNITS = MAX_TEXT_BYTES / 2 - 1;

    /**
     * Records a deliberate local clipboard copy (such as a browser invitation code) that is not
     * exported to the host. Inbound remote text/images older than or equal to {@code revision} are
     * fenced so already-queued deliveries can never overwrite the newer local selection, while
     * newer remote revisions remain accepted. Never reads or writes the platform clipboard and
     * preserves existing echo-suppression markers.
     */
    public synchronized void noteLocalClipboardChange(long revision) {
        if (revision == 0L) return;
        if (localClipboardFenceRevision == 0L
                || Long.compareUnsigned(revision, localClipboardFenceRevision) > 0) {
            localClipboardFenceRevision = revision;
        }
    }

    private boolean isFenced(long revision) {
        return localClipboardFenceRevision != 0L
                && Long.compareUnsigned(revision, localClipboardFenceRevision) <= 0;
    }

    /** Called by the platform clipboard listener when local clipboard content changes. */
    public synchronized void onLocalClipboardChanged() {
        onPlatformClipboardChanged(listenerGeneration.get());
    }

    private synchronized void onPlatformClipboardChanged(long expectedGen) {
        if (!writeGranted || applyingRemote || listenerGeneration.get() != expectedGen) return;
        String text;
        try {
            text = clipboard.readText();
        } catch (RuntimeException failure) {
            return;
        }
        if (text != null && !text.isEmpty()) {
            if (text.length() > MAX_TEXT_UTF16_UNITS) return;
            // Suppress synchronous or delayed echoes of the current synchronized selection.
            if (lastSyncedSelection != null && lastSyncedSelection.matchesText(text)) return;
            lastSyncedSelection = LastSyncedSelection.text(text, false);
            if (listener != null) listener.onLocalClipboardText(text);
            return;
        }
        imageExecutor.execute(() -> {
            if (listenerGeneration.get() != expectedGen) return;
            Image image;
            try {
                image = clipboard.readImage();
            } catch (RuntimeException failure) {
                return;
            }
            if (image == null) return;
            Listener target = null;
            boolean forward = false;
            synchronized (WorkClipboardBridge.this) {
                if (writeGranted && !applyingRemote && listenerGeneration.get() == expectedGen) {
                    ImageEcho echo = new ImageEcho(image.width, image.height, image.rawRgba());
                    if (lastSyncedSelection == null || !lastSyncedSelection.matchesImage(echo)) {
                        lastSyncedSelection = LastSyncedSelection.image(echo, false);
                        target = listener;
                        forward = target != null;
                    }
                }
            }
            if (forward) {
                target.onLocalClipboardImage(image);
            } else {
                image.wipe();
            }
        });
    }

    /** Detaches the platform listener, clears only session-owned clips/files and resets tracking. */
    public synchronized void detach() {
        listenerGeneration.incrementAndGet();
        if (listening) {
            clipboard.clearListener();
            listening = false;
        }
        readGranted = false;
        writeGranted = false;
        try {
            clipboard.clearOwnedClipboard();
        } catch (RuntimeException ignored) {
        }
        clearTracking();
    }

    public synchronized boolean isReadGranted() {
        return readGranted;
    }

    public synchronized boolean isWriteGranted() {
        return writeGranted;
    }

    public synchronized boolean isListening() {
        return listening;
    }

    public synchronized long lastIncomingRevision() {
        return lastIncomingRevision;
    }

    private void clearTracking() {
        lastIncomingRevision = 0;
        localClipboardFenceRevision = 0;
        lastSyncedSelection = null;
        applyingRemote = false;
    }

    @Override
    public String toString() {
        return "WorkClipboardBridge{listening=" + isListening()
                + ",read=" + isReadGranted() + ",write=" + isWriteGranted() + "}";
    }

    private static final class NullClipboard implements LocalClipboard {
        @Override
        @Nullable
        public String readText() {
            return null;
        }

        @Override
        public boolean writeText(@NonNull String text) {
            return false;
        }

        @Override
        public void setListener(@Nullable Runnable listener) {
        }

        @Override
        public void clearListener() {
        }
    }

    private static final class AndroidClipboard implements LocalClipboard {
        @Nullable private final Context context;
        @Nullable private final ClipboardManager manager;
        @Nullable private volatile Runnable listener;
        private volatile String sessionOwnerMarker = UUID.randomUUID().toString();
        @Nullable private Uri ownedImageUri;
        @Nullable private File ownedImageFile;
        private final ClipboardManager.OnPrimaryClipChangedListener platformListener =
                () -> {
                    Runnable current = listener;
                    if (current != null) current.run();
                };

        AndroidClipboard(@NonNull Context context) {
            Context app = context.getApplicationContext();
            this.context = app == null ? context : app;
            ClipboardManager service = null;
            try {
                Object raw = app == null ? context.getSystemService(Context.CLIPBOARD_SERVICE)
                        : app.getSystemService(Context.CLIPBOARD_SERVICE);
                if (raw instanceof ClipboardManager) service = (ClipboardManager) raw;
            } catch (RuntimeException ignored) {
            }
            this.manager = service;
        }

        private File workClipboardDir() {
            return new File(new File(context.getCacheDir(), "clipboard"), "work");
        }

        @Override
        @Nullable
        public String readText() {
            if (manager == null) return null;
            try {
                ClipData clip = manager.getPrimaryClip();
                if (clip == null || clip.getItemCount() == 0) return null;
                ClipDescription description = clip.getDescription();
                if (description != null && skipOutbound(description)) return null;
                ClipData.Item item = clip.getItemAt(0);
                CharSequence text = item == null ? null : item.getText();
                return text == null ? null : text.toString();
            } catch (RuntimeException denied) {
                return null;
            }
        }

        @Override
        public boolean writeText(@NonNull String text) {
            if (manager == null) return false;
            try {
                revokeOwnedImage();
                ClipData clip = ClipData.newPlainText(
                        com.limelight.BuildConfig.BRAND_NAME, text);
                PersistableBundle extras = new PersistableBundle();
                extras.putBoolean("android.content.extra.IS_SENSITIVE", true);
                extras.putString(CLIP_OWNER_KEY, sessionOwnerMarker);
                clip.getDescription().setExtras(extras);
                manager.setPrimaryClip(clip);
                return true;
            } catch (RuntimeException denied) {
                return false;
            }
        }

        @Override
        @Nullable
        public Image readImage() {
            if (manager == null || context == null) return null;
            try {
                ClipData clip = manager.getPrimaryClip();
                if (clip == null) return null;
                ClipDescription description = clip.getDescription();
                if (description != null && skipOutbound(description)) return null;
                boolean described = description != null && description.hasMimeType("image/*");
                for (int i = 0; i < clip.getItemCount(); i++) {
                    Uri uri = clip.getItemAt(i).getUri();
                    if (uri == null || !"content".equals(uri.getScheme())) continue;
                    String type = described ? null
                            : context.getContentResolver().getType(uri);
                    if (!described && (type == null || !type.startsWith("image/"))) continue;
                    byte[] encoded = readBoundedStream(uri);
                    if (encoded == null) continue;
                    try {
                        BitmapFactory.Options bounds = new BitmapFactory.Options();
                        bounds.inJustDecodeBounds = true;
                        BitmapFactory.decodeByteArray(encoded, 0, encoded.length, bounds);
                        int w = bounds.outWidth;
                        int h = bounds.outHeight;
                        if (w <= 0 || h <= 0 || w > 16_384 || h > 16_384
                                || (long) w * h * 4L > 32L * 1024L * 1024L) {
                            continue;
                        }
                        BitmapFactory.Options decode = new BitmapFactory.Options();
                        decode.inPreferredConfig = Bitmap.Config.ARGB_8888;
                        Bitmap bitmap = BitmapFactory.decodeByteArray(encoded, 0, encoded.length,
                                decode);
                        if (bitmap == null) continue;
                        int[] argb = null;
                        try {
                            int width = bitmap.getWidth();
                            int height = bitmap.getHeight();
                            if (width <= 0 || height <= 0 || width > 16_384 || height > 16_384
                                    || (long) width * height * 4L > 32L * 1024L * 1024L) {
                                continue;
                            }
                            argb = new int[width * height];
                            bitmap.getPixels(argb, 0, width, 0, 0, width, height);
                            byte[] rgba = new byte[width * height * 4];
                            for (int p = 0, o = 0; p < argb.length; p++, o += 4) {
                                int color = argb[p];
                                rgba[o] = (byte) ((color >>> 16) & 0xFF);
                                rgba[o + 1] = (byte) ((color >>> 8) & 0xFF);
                                rgba[o + 2] = (byte) (color & 0xFF);
                                rgba[o + 3] = (byte) ((color >>> 24) & 0xFF);
                            }
                            return Image.adopt(width, height, rgba);
                        } finally {
                            if (argb != null) Arrays.fill(argb, 0);
                            bitmap.recycle();
                        }
                    } finally {
                        Arrays.fill(encoded, (byte) 0);
                    }
                }
            } catch (RuntimeException | java.io.IOException | OutOfMemoryError ignored) {
            }
            return null;
        }

        @Nullable
        private byte[] readBoundedStream(@NonNull Uri uri) throws java.io.IOException {
            byte[] chunk = new byte[16 * 1024];
            try (InputStream in = context.getContentResolver().openInputStream(uri)) {
                if (in == null) return null;
                ByteArrayOutputStream out = new ByteArrayOutputStream();
                int total = 0;
                int read;
                while ((read = in.read(chunk)) != -1) {
                    total += read;
                    if (total > MAX_ENCODED_IMAGE_BYTES) return null;
                    out.write(chunk, 0, read);
                }
                return total == 0 ? null : out.toByteArray();
            } finally {
                Arrays.fill(chunk, (byte) 0);
            }
        }

        @Override
        public boolean writeImage(@NonNull Image image) {
            if (manager == null || context == null) return false;
            File png = null;
            byte[] rgba = image.rawRgba();
            int[] argb = null;
            try {
                revokeOwnedImage();
                argb = new int[image.width * image.height];
                for (int p = 0, o = 0; p < argb.length; p++, o += 4) {
                    argb[p] = ((rgba[o + 3] & 0xFF) << 24)
                            | ((rgba[o] & 0xFF) << 16)
                            | ((rgba[o + 1] & 0xFF) << 8)
                            | (rgba[o + 2] & 0xFF);
                }
                Bitmap bitmap = Bitmap.createBitmap(argb, image.width, image.height,
                        Bitmap.Config.ARGB_8888);
                try {
                    File directory = workClipboardDir();
                    if (!directory.isDirectory() && !directory.mkdirs()) return false;
                    File[] old = directory.listFiles();
                    if (old != null) {
                        for (File stale : old) {
                            if (stale.isFile()) stale.delete();
                        }
                    }
                    png = File.createTempFile("work-clipboard-", ".png", directory);
                    try (FileOutputStream out = new FileOutputStream(png)) {
                        if (!bitmap.compress(Bitmap.CompressFormat.PNG, 100, out)) {
                            return false;
                        }
                    }
                } finally {
                    bitmap.recycle();
                }
                Uri uri = FileProvider.getUriForFile(context,
                        BuildConfig.APPLICATION_ID + ".reports", png);
                ClipData clip = ClipData.newUri(context.getContentResolver(),
                        BuildConfig.BRAND_NAME, uri);
                PersistableBundle extras = new PersistableBundle();
                extras.putBoolean("android.content.extra.IS_SENSITIVE", true);
                extras.putString(CLIP_OWNER_KEY, sessionOwnerMarker);
                clip.getDescription().setExtras(extras);
                manager.setPrimaryClip(clip);
                ownedImageUri = uri;
                ownedImageFile = png;
                return true;
            } catch (RuntimeException | java.io.IOException | OutOfMemoryError denied) {
                if (png != null && png.exists()) png.delete();
                return false;
            } finally {
                if (argb != null) Arrays.fill(argb, 0);
            }
        }

        @Override
        public void clearOwnedClipboard() {
            if (manager != null) {
                try {
                    ClipDescription description = manager.getPrimaryClipDescription();
                    if (description != null && isOwnedByCurrentSession(description)) {
                        if (Build.VERSION.SDK_INT >= 28) {
                            manager.clearPrimaryClip();
                        } else {
                            manager.setPrimaryClip(ClipData.newPlainText("", ""));
                        }
                    }
                } catch (RuntimeException ignored) {
                }
            }
            revokeOwnedImage();
            if (context != null) {
                File dir = workClipboardDir();
                File[] files = dir.listFiles();
                if (files != null) {
                    for (File file : files) {
                        if (file.isFile()) file.delete();
                    }
                }
            }
            sessionOwnerMarker = UUID.randomUUID().toString();
        }

        private boolean skipOutbound(@NonNull ClipDescription description) {
            return isOwnedByCurrentSession(description) || BrowserInviteClipboard.containsCode(description);
        }

        private boolean isOwnedByCurrentSession(@NonNull ClipDescription description) {
            PersistableBundle extras = description.getExtras();
            if (extras == null) return false;
            String owner = extras.getString(CLIP_OWNER_KEY);
            return sessionOwnerMarker.equals(owner);
        }

        private void revokeOwnedImage() {
            Uri uri = ownedImageUri;
            ownedImageUri = null;
            if (uri != null && context != null) {
                try {
                    context.revokeUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION);
                } catch (RuntimeException ignored) {
                }
            }
            File file = ownedImageFile;
            ownedImageFile = null;
            if (file != null && file.isFile()) {
                //noinspection ResultOfMethodCallIgnored
                file.delete();
            }
        }

        @Override
        public void setListener(@Nullable Runnable listener) {
            if (manager == null) {
                this.listener = null;
                return;
            }
            if (this.listener != null) {
                try {
                    manager.removePrimaryClipChangedListener(platformListener);
                } catch (RuntimeException ignored) {
                }
            }
            this.listener = listener;
            if (listener != null) {
                try {
                    manager.addPrimaryClipChangedListener(platformListener);
                } catch (RuntimeException ignored) {
                    this.listener = null;
                }
            }
        }

        @Override
        public void clearListener() {
            setListener(null);
        }
    }
}
