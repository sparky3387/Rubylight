/**
 * Pure-JVM tests for {@link ColorLutStore} covering canonical ID validation, bounded stream reads,
 * atomic {@code NJLUT1} asset writes, corruption/missing-file detection, garbage collection, and
 * JNI {@code .cube} compilation/decoding via {@link NightjarJni}.
 */
package com.limelight.utils;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import com.limelight.nvstream.jni.NightjarJni;

import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

import java.io.ByteArrayInputStream;
import java.io.File;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.Collections;

public class ColorLutStoreTest {
    @Rule
    public final TemporaryFolder temp = new TemporaryFolder();

    private static byte[] identityCube2() {
        String cube = "TITLE \"Identity 2\"\n"
                + "LUT_3D_SIZE 2\n"
                + "0.0 0.0 0.0\n"
                + "1.0 0.0 0.0\n"
                + "0.0 1.0 0.0\n"
                + "1.0 1.0 0.0\n"
                + "0.0 0.0 1.0\n"
                + "1.0 0.0 1.0\n"
                + "0.0 1.0 1.0\n"
                + "1.0 1.0 1.0\n";
        return cube.getBytes(StandardCharsets.UTF_8);
    }

    @Test
    public void canonicalFileIdValidationRejectsPathsAndNonHex() {
        assertTrue(ColorLutStore.isValidFileId("0123456789abcdef0123456789abcdef"));
        assertFalse(ColorLutStore.isValidFileId("0123456789ABCDEF0123456789abcdef"));
        assertFalse(ColorLutStore.isValidFileId("../escape"));
        assertFalse(ColorLutStore.isValidFileId("0123456789abcdef"));
        assertFalse(ColorLutStore.isValidFileId(null));
    }

    @Test
    public void boundedReadRejectsOversizedInputs() throws Exception {
        byte[] ok = ColorLutStore.readBounded(new ByteArrayInputStream(new byte[16]), 16);
        assertNotNull(ok);
        assertEquals(16, ok.length);

        byte[] tooBig = ColorLutStore.readBounded(new ByteArrayInputStream(new byte[17]), 16);
        assertNull(tooBig);
    }

    @Test
    public void compileAtomicWriteLoadCorruptAndGcRoundTrip() throws Exception {
        String[] meta = new String[3];
        byte[] njlut = NightjarJni.colorLutCompileCube(identityCube2(), meta);
        assertNotNull("expected compiled NJLUT1 bytes", njlut);
        assertNull(meta[0]);
        assertEquals("Identity 2", meta[1]);
        assertEquals("2", meta[2]);

        File dir = temp.newFolder("color-luts");
        String id = "0123456789abcdef0123456789abcdef";
        String orphanId = "fedcba9876543210fedcba9876543210";

        File saved = ColorLutStore.writeAssetAtomic(dir, id, njlut);
        assertTrue(saved.isFile());
        File orphan = ColorLutStore.writeAssetAtomic(dir, orphanId, njlut);
        assertTrue(orphan.isFile());

        ColorLutStore.LoadResult loaded = ColorLutStore.loadAssetFromDir(dir, id);
        assertEquals(ColorLutStore.AssetStatus.OK, loaded.status);
        assertNotNull(loaded.lut);
        assertEquals(2, loaded.lut.size);
        assertEquals(2 * 2 * 2 * 8, loaded.lut.rgba16f.length);

        // Missing file after backup restore reports MISSING_FILE cleanly.
        ColorLutStore.LoadResult missing = ColorLutStore.loadAssetFromDir(dir, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assertEquals(ColorLutStore.AssetStatus.MISSING_FILE, missing.status);
        assertNull(missing.lut);

        // Corrupting one byte is caught by CRC-32 -> CORRUPT.
        byte[] corrupt = njlut.clone();
        corrupt[corrupt.length - 1] ^= 0x01;
        Files.write(orphan.toPath(), corrupt);
        ColorLutStore.LoadResult bad = ColorLutStore.loadAssetFromDir(dir, orphanId);
        assertEquals(ColorLutStore.AssetStatus.CORRUPT, bad.status);

        // GC removes unreferenced canonical asset and preserves referenced asset + unrelated files.
        File unrelated = new File(dir, "keep-me.njlut");
        Files.write(unrelated.toPath(), new byte[] {1, 2, 3});
        ColorLutStore.gcUnreferenced(dir, Collections.singleton(id));
        assertTrue(saved.exists());
        assertFalse(orphan.exists());
        assertTrue("GC must not delete non-canonical filenames", unrelated.exists());
    }

    @Test
    public void invalidCubeReportsSpecificRustError() {
        String[] meta = new String[3];
        byte[] out = NightjarJni.colorLutCompileCube("LUT_1D_SIZE 32\n".getBytes(StandardCharsets.UTF_8), meta);
        assertNull(out);
        assertNotNull(meta[0]);
        assertTrue("expected 1D rejection error, got: " + meta[0], meta[0].contains("1D"));
    }

    @Test
    public void unreadableOrNewerVersionStoreRefusesMutationsAndSanitizesLabels() {
        // Corrupt or newer-version JSON must return store_unreadable instead of wiping existing assignments.
        String corruptReply = NightjarJni.colorLutCall("{\"op\":\"store_set_slot\",\"json\":\"{broken\",\"display_id\":\"builtin\",\"display_name\":\"Built-in\",\"kind\":\"sdr\",\"file_id\":\"0123456789abcdef0123456789abcdef\",\"label\":\"Test\",\"size\":2,\"enabled\":true}");
        assertNotNull(corruptReply);
        assertTrue("corrupt JSON must be refused: " + corruptReply, corruptReply.contains("store_unreadable"));

        String newerReply = NightjarJni.colorLutCall("{\"op\":\"store_remove_slot\",\"json\":\"{\\\"version\\\":99,\\\"displays\\\":{}}\",\"display_id\":\"builtin\",\"kind\":\"sdr\"}");
        assertNotNull(newerReply);
        assertTrue("newer schema version must be refused: " + newerReply, newerReply.contains("store_unreadable"));

        // Partially corrupt index (valid SDR slot + invalid HDR slot) must also be rejected on all
        // mutations rather than silently dropping the corrupt slot and allowing GC.
        String partialCorruptJson = "{\\\"version\\\":1,\\\"displays\\\":{\\\"builtin\\\":{\\\"display_name\\\":\\\"Built-in\\\",\\\"sdr\\\":{\\\"file_id\\\":\\\"0123456789abcdef0123456789abcdef\\\",\\\"label\\\":\\\"Good\\\",\\\"size\\\":17,\\\"enabled\\\":true},\\\"hdr\\\":{\\\"file_id\\\":\\\"bad\\\",\\\"label\\\":\\\"Corrupt\\\",\\\"size\\\":99,\\\"enabled\\\":true}}}}";
        String partialSet = NightjarJni.colorLutCall("{\"op\":\"store_set_slot\",\"json\":\"" + partialCorruptJson + "\",\"display_id\":\"builtin\",\"display_name\":\"Built-in\",\"kind\":\"sdr\",\"file_id\":\"fedcba9876543210fedcba9876543210\",\"label\":\"New\",\"size\":2,\"enabled\":true}");
        assertNotNull(partialSet);
        assertTrue("partial corrupt index must refuse store_set_slot: " + partialSet, partialSet.contains("store_unreadable"));

        String partialToggle = NightjarJni.colorLutCall("{\"op\":\"store_set_enabled\",\"json\":\"" + partialCorruptJson + "\",\"display_id\":\"builtin\",\"kind\":\"sdr\",\"enabled\":false}");
        assertNotNull(partialToggle);
        assertTrue("partial corrupt index must refuse store_set_enabled: " + partialToggle, partialToggle.contains("store_unreadable"));

        String partialRemove = NightjarJni.colorLutCall("{\"op\":\"store_remove_slot\",\"json\":\"" + partialCorruptJson + "\",\"display_id\":\"builtin\",\"kind\":\"sdr\"}");
        assertNotNull(partialRemove);
        assertTrue("partial corrupt index must refuse store_remove_slot: " + partialRemove, partialRemove.contains("store_unreadable"));

        // Duplicate JSON display keys and misspelled top-level `displays` field must also be rejected.
        String dupKeyJson = "{\\\"version\\\":1,\\\"displays\\\":{\\\"builtin\\\":{\\\"display_id\\\":\\\"builtin\\\",\\\"display_name\\\":\\\"A\\\",\\\"sdr\\\":{\\\"file_id\\\":\\\"0123456789abcdef0123456789abcdef\\\",\\\"label\\\":\\\"A\\\",\\\"size\\\":17,\\\"enabled\\\":true}},\\\"builtin\\\":{\\\"display_id\\\":\\\"builtin\\\",\\\"display_name\\\":\\\"B\\\",\\\"sdr\\\":{\\\"file_id\\\":\\\"fedcba9876543210fedcba9876543210\\\",\\\"label\\\":\\\"B\\\",\\\"size\\\":17,\\\"enabled\\\":true}}}}";
        String dupReply = NightjarJni.colorLutCall("{\"op\":\"store_set_slot\",\"json\":\"" + dupKeyJson + "\",\"display_id\":\"hdmi:1\",\"display_name\":\"TV\",\"kind\":\"sdr\",\"file_id\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"label\":\"TV\",\"size\":2,\"enabled\":true}");
        assertNotNull(dupReply);
        assertTrue("duplicate display key must refuse mutation: " + dupReply, dupReply.contains("store_unreadable"));

        String misspelledJson = "{\\\"version\\\":1,\\\"display\\\":{\\\"builtin\\\":{\\\"display_id\\\":\\\"builtin\\\",\\\"display_name\\\":\\\"A\\\",\\\"sdr\\\":{\\\"file_id\\\":\\\"0123456789abcdef0123456789abcdef\\\",\\\"label\\\":\\\"A\\\",\\\"size\\\":17,\\\"enabled\\\":true}}}}";
        String misspelledReply = NightjarJni.colorLutCall("{\"op\":\"store_set_slot\",\"json\":\"" + misspelledJson + "\",\"display_id\":\"hdmi:1\",\"display_name\":\"TV\",\"kind\":\"sdr\",\"file_id\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"label\":\"TV\",\"size\":2,\"enabled\":true}");
        assertNotNull(misspelledReply);
        assertTrue("misspelled displays field must refuse mutation: " + misspelledReply, misspelledReply.contains("store_unreadable"));

        // store_set_slot must return the canonical sanitized label (stripping control/bidi characters).
        String setReply = NightjarJni.colorLutCall("{\"op\":\"store_set_slot\",\"json\":\"\",\"display_id\":\"builtin\",\"display_name\":\"Built-in\",\"kind\":\"sdr\",\"file_id\":\"0123456789abcdef0123456789abcdef\",\"label\":\"  Clean\\u202e\\nLabel  \",\"size\":2,\"enabled\":true}");
        assertNotNull(setReply);
        assertTrue("expected canonical slot in reply: " + setReply, setReply.contains("\"slot\":"));
        assertTrue("expected sanitized label: " + setReply, setReply.contains("\"label\":\"Clean Label\""));
    }
}
