package com.limelight.grid;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.util.LruCache;
import android.widget.ImageView;


import com.limelight.R;
import com.limelight.grid.assets.DiskAssetLoader;
import com.limelight.grid.assets.PlaceholderArt;
import com.limelight.nvstream.http.NvApp;
import com.limelight.ui.PcScreen;

import java.io.File;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.Executor;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;

/**
 * The running game's cover, decoded on a worker. A handheld crops to the monitor face.
 * TV and phone use the whole image. A refresh of the grid costs a cache lookup.
 */
final class TileBackdrops {
    /** What the cover is cut to. */
    enum Cut {
        /** The monitor's face: the design's crop, centred vertically on the cover. */
        SCREEN(480, 480 * .62f),
        /** The whole cover. */
        COVER(320, 480);

        final int width;
        final float height;

        Cut(int width, float height) {
            this.width = width;
            this.height = height;
        }
    }

    /** How far down the cover the face's crop stands: 0 the top, 0.5 the middle, 1 the foot. */
    static final float FACE_CROP_Y = .50f;
    private static final Executor WORKER = worker();
    /** A few PCs, under a megabyte each. */
    private static final LruCache<String, Bitmap> CACHE = new LruCache<>(8);
    /** How long a cover that was not on disk is left alone before the next bind looks again; it may have been fetched since. */
    static final long RETRY_MS = 5000;
    private static Executor executor = WORKER;

    private static final class Miss {
        final long at;
        Miss(long at) {
            this.at = at;
        }
    }

    private final Context context;
    private final Handler main = new Handler(Looper.getMainLooper());
    /** Covers that were not on disk yet, and when: eligible for one delayed retry after {@link #RETRY_MS}. */
    private final Map<String, Miss> missing = new HashMap<>();
    /** Keys whose cover is definitively absent or a host placeholder, cleared only when artKey/game changes. */
    private final Set<String> settledNoArt = new HashSet<>();

    TileBackdrops(Context context) {
        this.context = context.getApplicationContext();
    }

    /** Tests run the decode on their own thread. */
    static void setWorker(Executor worker) {
        executor = worker == null ? WORKER : worker;
    }

    static void clear() {
        CACHE.evictAll();
    }

    static String key(String hostUuid, NvApp running, Cut cut) {
        return running == null ? null : hostUuid + ":" + running.getAssetCacheKey() + ":" + cut;
    }

    /** Puts the running game's cover on {@code view}, or nothing while there is none, so what lies under it shows. */
    void show(ImageView view, String hostUuid, NvApp running, PcGridAdapter.RowState state, Cut cut) {
        String key = state == PcGridAdapter.RowState.RUNNING ? key(hostUuid, running, cut) : null;
        Object shown = view.getTag(R.id.grid_backdrop);
        if (key == null) {
            cover(view, null, null);
            return;
        }
        Bitmap cached = CACHE.get(key);
        if (cached != null) {
            missing.remove(key);
            settledNoArt.remove(key);
            cover(view, key, cached);
            return;
        }
        if (settledNoArt.contains(key)) {
            cover(view, key, null);
            return;
        }
        Miss missedEntry = missing.get(key);
        boolean retry = missedEntry != null && SystemClock.uptimeMillis() - missedEntry.at >= RETRY_MS;
        if (!retry && (key.equals(shown) || missedEntry != null)) {
            // Already on its way to this view, or not on disk a moment ago.
            if (!key.equals(shown)) cover(view, key, null);
            return;
        }
        final boolean wasRetry = retry;
        missing.remove(key);
        cover(view, key, null);
        File file = new DiskAssetLoader(context).getFile(hostUuid, running.getAssetCacheKey());
        executor.execute(() -> {
            boolean isPlaceholder = file.isFile() && PlaceholderArt.matches(file);
            Bitmap tile = isPlaceholder ? null : decode(file, cut);
            main.post(() -> {
                if (tile == null) {
                    if (isPlaceholder || wasRetry) {
                        missing.remove(key);
                        settledNoArt.add(key);
                    } else {
                        missing.put(key, new Miss(SystemClock.uptimeMillis()));
                    }
                    return;
                }
                missing.remove(key);
                settledNoArt.remove(key);
                CACHE.put(key, tile);
                if (key.equals(view.getTag(R.id.grid_backdrop))) cover(view, key, tile);
            });
        });
    }

    /** True when a running game's missing cover is due for its delayed disk check. */
    boolean missed(String hostUuid, NvApp running) {
        long now = SystemClock.uptimeMillis();
        return retryDue(key(hostUuid, running, Cut.SCREEN), now)
                || retryDue(key(hostUuid, running, Cut.COVER), now);
    }

    private boolean retryDue(String key, long now) {
        Miss m = missing.get(key);
        return m != null && now - m.at >= RETRY_MS;
    }

    private static void cover(ImageView view, String key, Bitmap tile) {
        view.setTag(R.id.grid_backdrop, key);
        boolean hadArt = view.getDrawable() != null;
        if (tile == null) view.setImageDrawable(null);
        else view.setImageBitmap(tile);
        // The TV's monitor is drawn by the parent. Its hardware display list must change with the image.
        if (hadArt != (tile != null) && view.getParent() instanceof PcScreen) {
            ((PcScreen) view.getParent()).invalidate();
        }
    }

    private static Bitmap decode(File file, Cut cut) {
        // The host's grey stand-in is no cover: the PC keeps its gradient.
        if (!PlaceholderArt.isCover(file)) return null;
        BitmapFactory.Options bounds = new BitmapFactory.Options();
        bounds.inJustDecodeBounds = true;
        BitmapFactory.decodeFile(file.getPath(), bounds);
        if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null;
        BitmapFactory.Options options = new BitmapFactory.Options();
        options.inSampleSize = DiskAssetLoader.calculateInSampleSize(bounds, cut.width, Math.round(cut.height));
        Bitmap cover = BitmapFactory.decodeFile(file.getPath(), options);
        if (cover == null) return null;
        return cut == Cut.SCREEN ? cropToFace(cover) : cover;
    }

    /** The largest part of the cover with the face's shape, centred across and vertically down. */
    static Bitmap cropToFace(Bitmap cover) {
        float aspect = Cut.SCREEN.width / Cut.SCREEN.height;
        int w = cover.getWidth();
        int h = cover.getHeight();
        int cropW = Math.min(w, Math.round(h * aspect));
        int cropH = Math.min(h, Math.round(cropW / aspect));
        if (cropW == w && cropH == h) return cover;
        Bitmap face = Bitmap.createBitmap(cover, (w - cropW) / 2, Math.round((h - cropH) * FACE_CROP_Y), cropW, cropH);
        if (face != cover) cover.recycle();
        return face;
    }

    private static Executor worker() {
        ThreadPoolExecutor pool = new ThreadPoolExecutor(1, 1, 5, TimeUnit.SECONDS, new LinkedBlockingQueue<>(), runnable -> {
            Thread thread = new Thread(runnable, "pc-cover");
            thread.setDaemon(true);
            thread.setPriority(Thread.MIN_PRIORITY);
            return thread;
        });
        pool.allowCoreThreadTimeOut(true);
        return pool;
    }
}
