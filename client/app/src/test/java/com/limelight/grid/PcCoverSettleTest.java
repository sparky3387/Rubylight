/**
 * Regression tests for AAU-36 verifying that {@link TileBackdrops} settles host placeholder art
 * immediately and stops polling after the delayed retry when box art remains absent, eliminating
 * endless {@link PcGridAdapter} rebuild loops.
 */
package com.limelight.grid;

import android.app.Application;
import android.content.Context;
import android.os.Looper;
import android.widget.ImageView;

import com.limelight.nvstream.http.NvApp;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.Shadows;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowSystemClock;
import org.robolectric.util.ReflectionHelpers;

import java.io.File;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.time.Duration;
import java.util.Map;
import java.util.Set;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 28, application = Application.class)
public class PcCoverSettleTest {
    private static void deleteTree(File f) {
        File[] children = f.listFiles();
        if (children != null) {
            for (File c : children) deleteTree(c);
        }
        f.delete();
    }

    @After
    public void cleanup() {
        TileBackdrops.setWorker(null);
        TileBackdrops.clear();
        deleteTree(new File(RuntimeEnvironment.getApplication().getCacheDir(), "boxart"));
    }

    @Test
    public void missingCoverSettlesAfterOneDelayedRetryInsteadOfLoopingForever() {
        Context app = RuntimeEnvironment.getApplication();
        TileBackdrops.setWorker(Runnable::run);
        TileBackdrops backdrops = new TileBackdrops(app);
        ImageView view = new ImageView(app);
        NvApp nvApp = new NvApp("MissingGame", 777, false);
        String uuid = "host-missing-art";
        String key = TileBackdrops.key(uuid, nvApp, TileBackdrops.Cut.SCREEN);

        // First lookup sees missing cover -> records initial Miss.
        backdrops.show(view, uuid, nvApp, PcGridAdapter.RowState.RUNNING, TileBackdrops.Cut.SCREEN);
        Shadows.shadowOf(Looper.getMainLooper()).idle();

        Map<?, ?> missing = ReflectionHelpers.getField(backdrops, "missing");
        Set<?> settledNoArt = ReflectionHelpers.getField(backdrops, "settledNoArt");
        assertTrue(missing.containsKey(key));
        assertFalse(settledNoArt.contains(key));
        assertFalse(backdrops.missed(uuid, nvApp));

        // Before RETRY_MS passes, retry is not yet due.
        ShadowSystemClock.advanceBy(Duration.ofMillis(TileBackdrops.RETRY_MS - 10));
        assertFalse(backdrops.missed(uuid, nvApp));

        // Once RETRY_MS elapses, exactly one retry runs; re-probing missing art settles it permanently.
        ShadowSystemClock.advanceBy(Duration.ofMillis(20));
        assertTrue(backdrops.missed(uuid, nvApp));

        backdrops.show(view, uuid, nvApp, PcGridAdapter.RowState.RUNNING, TileBackdrops.Cut.SCREEN);
        Shadows.shadowOf(Looper.getMainLooper()).idle();

        assertFalse("Missing cover must settle out of missing map after retry", missing.containsKey(key));
        assertTrue("Missing cover must be marked settled to stop infinite rebuilds", settledNoArt.contains(key));
        assertFalse(backdrops.missed(uuid, nvApp));
    }

    @Test
    public void hostPlaceholderArtSettlesImmediatelyWithoutRetry() throws Exception {
        Context app = RuntimeEnvironment.getApplication();
        TileBackdrops.setWorker(Runnable::run);
        File artDir = new File(app.getCacheDir(), "boxart/host-placeholder");
        assertTrue(artDir.mkdirs() || artDir.isDirectory());
        Path fixture = Paths.get("../protocol/client/tests/fixtures/box-placeholder.png");
        assertTrue("Expected box-placeholder.png fixture at " + fixture, Files.exists(fixture));
        Files.write(new File(artDir, "888.png").toPath(), Files.readAllBytes(fixture));

        TileBackdrops backdrops = new TileBackdrops(app);
        ImageView view = new ImageView(app);
        NvApp nvApp = new NvApp("PlaceholderGame", 888, false);
        String key = TileBackdrops.key("host-placeholder", nvApp, TileBackdrops.Cut.SCREEN);

        backdrops.show(view, "host-placeholder", nvApp, PcGridAdapter.RowState.RUNNING, TileBackdrops.Cut.SCREEN);
        Shadows.shadowOf(Looper.getMainLooper()).idle();

        Map<?, ?> missing = ReflectionHelpers.getField(backdrops, "missing");
        Set<?> settledNoArt = ReflectionHelpers.getField(backdrops, "settledNoArt");
        assertFalse("Placeholder art must not schedule a retry", missing.containsKey(key));
        assertTrue("Placeholder art must settle immediately", settledNoArt.contains(key));
        assertFalse(backdrops.missed("host-placeholder", nvApp));
    }
}
