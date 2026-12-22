/**
 * Per-display client-side 3D color LUT storage, bounded Adobe {@code .cube} import, atomic
 * {@code NJLUT1} asset persistence, and Rust policy bridge ({@code nightjar_policy::color_lut},
 * {@code nightjar#356}).
 */
package com.limelight.utils;

import android.content.Context;
import android.content.SharedPreferences;
import android.view.Display;

import com.limelight.LimeLog;
import com.limelight.R;
import com.limelight.nvstream.jni.Json;
import com.limelight.nvstream.jni.NightjarJni;
import com.limelight.preferences.StreamScreen;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.HashSet;
import java.util.Locale;
import java.util.Set;
import java.util.UUID;

public final class ColorLutStore {
    private static final String PREFS = "color_lut";
    private static final String KEY_JSON = "store_json";
    private static final String LUT_DIR = "color-luts";
    public static final int MAX_CUBE_BYTES = 16 * 1024 * 1024;
    private static final int MAX_NJLUT_BYTES = 40 + (65 * 65 * 65 * 8);
    // Process-wide lock serializing every read-modify-write, durable commit, asset write, and GC
    // across concurrent activities/workers so two writers can never clobber or delete each other's files.
    private static final Object STORE_LOCK = new Object();

    public enum Kind {
        SDR("sdr"),
        HDR("hdr");

        public final String wire;

        Kind(String wire) {
            this.wire = wire;
        }
    }

    public enum Transfer {
        SDR("sdr"),
        PQ("pq"),
        HLG("hlg"),
        DOLBY_VISION("dolby_vision");

        public final String wire;

        Transfer(String wire) {
            this.wire = wire;
        }
    }

    public enum Decision {
        NONE,
        APPLY_SDR,
        APPLY_HDR,
        BYPASS_HLG,
        BYPASS_DOLBY_VISION;

        static Decision parse(String raw) {
            if ("apply_sdr".equals(raw)) return APPLY_SDR;
            if ("apply_hdr".equals(raw)) return APPLY_HDR;
            if ("bypass_hlg".equals(raw)) return BYPASS_HLG;
            if ("bypass_dolby_vision".equals(raw)) return BYPASS_DOLBY_VISION;
            return NONE;
        }
    }

    public enum AssetStatus {
        OK,
        MISSING_FILE,
        CORRUPT
    }

    /** Metadata for one display's SDR or HDR10 LUT slot. */
    public static final class Slot {
        public final String fileId;
        public final String label;
        public final int size;
        public final boolean enabled;

        public Slot(String fileId, String label, int size, boolean enabled) {
            this.fileId = fileId;
            this.label = label == null ? "" : label;
            this.size = size;
            this.enabled = enabled;
        }

        public String gridSummary() {
            return size + "\u00D7" + size + "\u00D7" + size;
        }
    }

    /** Saved SDR and HDR10 assignments for one display identity. */
    public static final class DisplayEntry {
        public final String matchedKey;
        public final String displayName;
        public final boolean isFallback;
        public final Slot sdr;
        public final Slot hdr;

        DisplayEntry(String matchedKey, String displayName, boolean isFallback, Slot sdr, Slot hdr) {
            this.matchedKey = matchedKey;
            this.displayName = displayName;
            this.isFallback = isFallback;
            this.sdr = sdr;
            this.hdr = hdr;
        }

        public Slot slot(Kind kind) {
            return kind == Kind.HDR ? hdr : sdr;
        }
    }

    /** Stream-time LUT resolution result. */
    public static final class Resolution {
        public final Decision decision;
        public final Slot slot;
        public final String displayId;
        public final String displayName;

        Resolution(Decision decision, Slot slot, String displayId, String displayName) {
            this.decision = decision;
            this.slot = slot;
            this.displayId = displayId;
            this.displayName = displayName;
        }
    }

    /** Validated GPU-ready RGBA16F payload decoded from an {@code NJLUT1} asset. */
    public static final class DecodedLut {
        public final int size;
        public final float[] domainMin;
        public final float[] domainMax;
        public final byte[] rgba16f;

        DecodedLut(int size, float[] domainMin, float[] domainMax, byte[] rgba16f) {
            this.size = size;
            this.domainMin = domainMin;
            this.domainMax = domainMax;
            this.rgba16f = rgba16f;
        }
    }

    /** Result of loading an {@code NJLUT1} asset file from private storage. */
    public static final class LoadResult {
        public final AssetStatus status;
        public final DecodedLut lut;

        private LoadResult(AssetStatus status, DecodedLut lut) {
            this.status = status;
            this.lut = lut;
        }

        static LoadResult ok(DecodedLut lut) {
            return new LoadResult(AssetStatus.OK, lut);
        }

        static LoadResult missing() {
            return new LoadResult(AssetStatus.MISSING_FILE, null);
        }

        static LoadResult corrupt() {
            return new LoadResult(AssetStatus.CORRUPT, null);
        }
    }

    /** Result of importing a {@code .cube} stream. */
    public static final class ImportResult {
        public final Slot slot;
        public final String error;

        private ImportResult(Slot slot, String error) {
            this.slot = slot;
            this.error = error;
        }

        public boolean isOk() {
            return slot != null && error == null;
        }
    }

    private ColorLutStore() {}

    /** Strictly validates a canonical 32-char lowercase hex asset ID. */
    public static boolean isValidFileId(String id) {
        if (id == null || id.length() != 32) return false;
        for (int i = 0; i < id.length(); i++) {
            char c = id.charAt(i);
            boolean hex = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f');
            if (!hex) return false;
        }
        return true;
    }

    /** Returns the resolved LUT entry for {@code displayId} (including foldable {@code builtin} fallback). */
    public static DisplayEntry get(Context context, String displayId) {
        if (context == null || displayId == null || displayId.trim().isEmpty()) return null;
        String stored = prefs(context).getString(KEY_JSON, "");
        if (stored == null || stored.isEmpty()) return null;
        Json.Obj reply = call(Json.obj()
                .put("op", "store_get")
                .put("json", stored)
                .put("display_id", displayId));
        if (reply == null || reply.isNull("ok")) return null;
        Json.Obj ok = reply.optObject("ok");
        if (ok == null) return null;
        Json.Obj entry = ok.optObject("entry");
        if (entry == null) return null;
        return new DisplayEntry(
                ok.optString("matched_key", displayId),
                entry.optString("display_name", displayId),
                ok.optBoolean("is_fallback", false),
                slotFromObj(entry.optObject("sdr")),
                slotFromObj(entry.optObject("hdr")));
    }

    /** Resolves the active LUT slot for the actual {@link Display} presenting video. */
    public static Resolution resolveActive(Context context, Display display, boolean outputIsHdr, Transfer transfer) {
        StreamScreen screen = StreamScreen.forDisplay(context, display);
        if (screen == null) {
            // Unnamed external display: bypass calibration instead of falling back to built-in.
            return new Resolution(Decision.NONE, null, "", "");
        }
        return resolveActiveForId(context, screen.id, screen.name, outputIsHdr, transfer);
    }

    /** Resolves the active LUT slot for an explicit display identity. */
    public static Resolution resolveActiveForId(Context context, String displayId, String displayName,
                                                boolean outputIsHdr, Transfer transfer) {
        if (context == null || displayId == null || displayId.trim().isEmpty()) {
            return new Resolution(Decision.NONE, null, "", "");
        }
        String stored = prefs(context).getString(KEY_JSON, "");
        if (stored == null || stored.isEmpty()) {
            return new Resolution(Decision.NONE, null, displayId, displayName == null ? "" : displayName);
        }
        Json.Obj reply = call(Json.obj()
                .put("op", "store_resolve_active")
                .put("json", stored)
                .put("display_id", displayId)
                .put("output_is_hdr", outputIsHdr)
                .put("transfer", transfer == null ? Transfer.SDR.wire : transfer.wire));
        Json.Obj ok = reply == null ? null : reply.optObject("ok");
        if (ok == null) {
            return new Resolution(Decision.NONE, null, displayId, displayName == null ? "" : displayName);
        }
        Decision decision = Decision.parse(ok.optString("decision", "none"));
        Slot slot = slotFromObj(ok.optObject("slot"));
        return new Resolution(decision, slot, displayId, displayName == null ? "" : displayName);
    }

    /**
     * Imports a {@code .cube} stream into app-private {@code NJLUT1} storage, atomically persisting
     * the binary asset before publishing the updated store index and garbage-collecting orphaned files.
     */
    public static ImportResult importCube(Context context, String displayId, String displayName,
                                          Kind kind, InputStream input, String fallbackLabel) {
        if (context == null || displayId == null || displayId.trim().isEmpty() || kind == null || input == null) {
            return new ImportResult(null, "Invalid LUT import parameters");
        }
        byte[] cubeBytes;
        try {
            cubeBytes = readBounded(input, MAX_CUBE_BYTES);
        } catch (IOException e) {
            return new ImportResult(null, e.getMessage() != null ? e.getMessage() : "Could not read LUT file");
        }
        if (cubeBytes == null) {
            return new ImportResult(null, "LUT file exceeds the 16 MiB limit");
        }
        String[] meta = new String[3];
        byte[] njlut = NightjarJni.colorLutCompileCube(cubeBytes, meta);
        if (njlut == null) {
            String err = meta[0] != null && !meta[0].isEmpty() ? meta[0] : "Invalid .cube LUT file";
            return new ImportResult(null, err);
        }
        int size;
        try {
            size = Integer.parseInt(meta[2]);
        } catch (RuntimeException e) {
            return new ImportResult(null, "Invalid LUT grid size");
        }
        String label = fallbackLabel != null && !fallbackLabel.trim().isEmpty()
                ? fallbackLabel.trim()
                : (meta[1] != null && !meta[1].trim().isEmpty() ? meta[1].trim() : size + "x" + size + "x" + size + ".cube");
        String fileId = UUID.randomUUID().toString().replace("-", "").toLowerCase(Locale.ROOT);
        File dir = lutDir(context);
        synchronized (STORE_LOCK) {
            File assetFile;
            try {
                assetFile = writeAssetAtomic(dir, fileId, njlut);
            } catch (IOException e) {
                return new ImportResult(null, "Could not save LUT file: " + e.getMessage());
            }

            SharedPreferences p = prefs(context);
            String stored = p.getString(KEY_JSON, null);
            Json.Obj reply = call(Json.obj()
                    .put("op", "store_set_slot")
                    .put("json", stored == null ? "" : stored)
                    .put("display_id", displayId)
                    .put("display_name", displayName == null ? "" : displayName)
                    .put("kind", kind.wire)
                    .put("file_id", fileId)
                    .put("label", label)
                    .put("size", size)
                    .put("enabled", true));
            Json.Obj ok = reply == null ? null : reply.optObject("ok");
            String nextJson = ok == null ? null : ok.optString("json", null);
            if (ok == null || !ok.optBoolean("saved", false) || nextJson == null) {
                // Retain previous assignment; clean up only the unused newly written file and never GC.
                assetFile.delete();
                String err = reply != null
                        ? reply.optString("message", "Could not save LUT assignment")
                        : "Could not save LUT assignment";
                return new ImportResult(null, err);
            }
            if (!p.edit().putString(KEY_JSON, nextJson).commit()) {
                // Android updates SharedPreferences memory before disk write; restore the previous
                // in-memory index before deleting the newly written asset file.
                restorePreviousIndex(p, stored);
                assetFile.delete();
                return new ImportResult(null, "Could not commit LUT settings");
            }
            gcUnreferenced(dir, extractReferencedIds(ok));
            Slot canonical = slotFromObj(ok.optObject("slot"));
            if (canonical == null) {
                canonical = new Slot(fileId, label, size, true);
            }
            return new ImportResult(canonical, null);
        }
    }

    /** Toggles enabled state for an exact {@code (displayId, kind)} slot without removing the file. */
    public static boolean setEnabled(Context context, String displayId, Kind kind, boolean enabled) {
        if (context == null || displayId == null || displayId.trim().isEmpty() || kind == null) return false;
        synchronized (STORE_LOCK) {
            SharedPreferences p = prefs(context);
            String stored = p.getString(KEY_JSON, null);
            if (stored == null || stored.isEmpty()) return false;
            Json.Obj reply = call(Json.obj()
                    .put("op", "store_set_enabled")
                    .put("json", stored)
                    .put("display_id", displayId)
                    .put("kind", kind.wire)
                    .put("enabled", enabled));
            Json.Obj ok = reply == null ? null : reply.optObject("ok");
            String nextJson = ok == null ? null : ok.optString("json", null);
            if (ok == null || !ok.optBoolean("saved", false) || nextJson == null) return false;
            if (!p.edit().putString(KEY_JSON, nextJson).commit()) {
                restorePreviousIndex(p, stored);
                return false;
            }
            return true;
        }
    }

    /** Removes ONLY the exact {@code (displayId, kind)} slot and garbage-collects unreferenced assets. */
    public static boolean removeSlot(Context context, String displayId, Kind kind) {
        if (context == null || displayId == null || displayId.trim().isEmpty() || kind == null) return false;
        synchronized (STORE_LOCK) {
            SharedPreferences p = prefs(context);
            String stored = p.getString(KEY_JSON, null);
            if (stored == null || stored.isEmpty()) return false;
            Json.Obj reply = call(Json.obj()
                    .put("op", "store_remove_slot")
                    .put("json", stored)
                    .put("display_id", displayId)
                    .put("kind", kind.wire));
            Json.Obj ok = reply == null ? null : reply.optObject("ok");
            String nextJson = ok == null ? null : ok.optString("json", null);
            if (ok == null || !ok.optBoolean("removed", false) || nextJson == null) return false;
            if (!p.edit().putString(KEY_JSON, nextJson).commit()) {
                // Durable publication failed: roll back in-memory index and skip GC so referenced files stay intact.
                restorePreviousIndex(p, stored);
                return false;
            }
            gcUnreferenced(lutDir(context), extractReferencedIds(ok));
            return true;
        }
    }

    /** Checks whether the {@code NJLUT1} asset file backing {@code slot} is present on disk. */
    public static boolean assetExists(Context context, Slot slot) {
        if (context == null || slot == null || !isValidFileId(slot.fileId)) return false;
        File file = new File(lutDir(context), slot.fileId + ".njlut");
        return file.isFile() && file.length() >= 40;
    }

    /** Loads and strictly validates an {@code NJLUT1} asset from app-private storage for GPU upload. */
    public static LoadResult loadAsset(Context context, Slot slot) {
        if (context == null || slot == null || !isValidFileId(slot.fileId)) {
            return LoadResult.corrupt();
        }
        return loadAssetFromDir(lutDir(context), slot.fileId);
    }

    static LoadResult loadAssetFromDir(File dir, String fileId) {
        if (dir == null || !isValidFileId(fileId)) return LoadResult.corrupt();
        File file = new File(dir, fileId + ".njlut");
        if (!file.isFile()) return LoadResult.missing();
        byte[] bytes;
        try (InputStream in = new FileInputStream(file)) {
            bytes = readBounded(in, MAX_NJLUT_BYTES);
        } catch (IOException e) {
            LimeLog.warning("Could not read LUT asset " + fileId + ": " + e);
            return LoadResult.missing();
        }
        if (bytes == null) return LoadResult.corrupt();
        float[] header = new float[7];
        byte[] rgba16f = NightjarJni.colorLutDecodeNjlut(bytes, header);
        if (rgba16f == null) return LoadResult.corrupt();
        int size = Math.round(header[0]);
        float[] dMin = {header[1], header[2], header[3]};
        float[] dMax = {header[4], header[5], header[6]};
        return LoadResult.ok(new DecodedLut(size, dMin, dMax, rgba16f));
    }

    /** Short summary for the Settings row value line on the current display. */
    public static String summaryForCurrentDisplay(Context context) {
        StreamScreen screen = StreamScreen.of(context);
        if (screen == null) {
            return context.getString(R.string.color_lut_off);
        }
        DisplayEntry entry = get(context, screen.id);
        if (entry == null || (entry.sdr == null && entry.hdr == null)) {
            return context.getString(R.string.color_lut_off);
        }
        boolean sdrOn = entry.sdr != null && entry.sdr.enabled && assetExists(context, entry.sdr);
        boolean hdrOn = entry.hdr != null && entry.hdr.enabled && assetExists(context, entry.hdr);
        if (sdrOn && hdrOn) {
            return context.getString(R.string.color_lut_summary_both);
        }
        if (sdrOn) {
            return context.getString(R.string.color_lut_summary_sdr, entry.sdr.gridSummary());
        }
        if (hdrOn) {
            return context.getString(R.string.color_lut_summary_hdr, entry.hdr.gridSummary());
        }
        return context.getString(R.string.color_lut_disabled);
    }

    static byte[] readBounded(InputStream in, int maxBytes) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[16 * 1024];
        int total = 0;
        int n;
        while ((n = in.read(buf)) != -1) {
            total += n;
            if (total > maxBytes) return null;
            out.write(buf, 0, n);
        }
        return out.toByteArray();
    }

    static File writeAssetAtomic(File dir, String fileId, byte[] njlutBytes) throws IOException {
        if (!isValidFileId(fileId)) throw new IOException("Invalid LUT asset ID");
        if (!dir.exists() && !dir.mkdirs()) {
            throw new IOException("Could not create LUT directory");
        }
        File tmp = new File(dir, fileId + ".njlut.tmp");
        File target = new File(dir, fileId + ".njlut");
        try (FileOutputStream fos = new FileOutputStream(tmp)) {
            fos.write(njlutBytes);
            fos.flush();
            fos.getFD().sync();
        } catch (IOException e) {
            tmp.delete();
            throw e;
        }
        if (!tmp.renameTo(target)) {
            tmp.delete();
            throw new IOException("Could not finalize LUT asset file");
        }
        return target;
    }

    static void gcUnreferenced(File dir, Set<String> keepIds) {
        if (dir == null || !dir.isDirectory()) return;
        File[] files = dir.listFiles();
        if (files == null) return;
        for (File f : files) {
            String name = f.getName();
            if (name.endsWith(".njlut.tmp")) {
                f.delete();
            } else if (name.endsWith(".njlut")) {
                String id = name.substring(0, name.length() - ".njlut".length());
                if (isValidFileId(id) && !keepIds.contains(id)) {
                    f.delete();
                }
            }
        }
    }

    private static Set<String> extractReferencedIds(Json.Obj ok) {
        Set<String> keep = new HashSet<>();
        Json.Arr arr = ok == null ? null : ok.optArray("referenced_ids");
        if (arr != null) {
            for (int i = 0; i < arr.length(); i++) {
                String id = arr.optString(i, null);
                if (isValidFileId(id)) keep.add(id);
            }
        }
        return keep;
    }

    private static File lutDir(Context context) {
        return new File(context.getApplicationContext().getNoBackupFilesDir(), LUT_DIR);
    }

    private static SharedPreferences prefs(Context context) {
        return context.getApplicationContext().getSharedPreferences(PREFS, Context.MODE_PRIVATE);
    }

    private static void restorePreviousIndex(SharedPreferences p, String previous) {
        SharedPreferences.Editor editor = p.edit();
        if (previous == null || previous.isEmpty()) {
            editor.remove(KEY_JSON);
        } else {
            editor.putString(KEY_JSON, previous);
        }
        editor.commit();
    }

    private static Json.Obj call(Json.Obj request) {
        String raw = NightjarJni.colorLutCall(request.toString());
        if (raw == null || raw.isEmpty()) return null;
        try {
            return Json.parseObject(raw);
        } catch (Json.SyntaxException e) {
            return null;
        }
    }

    private static Slot slotFromObj(Json.Obj obj) {
        if (obj == null) return null;
        String fileId = obj.optString("file_id", null);
        int size = obj.optInt("size", 0);
        if (!isValidFileId(fileId) || size < 2 || size > 65) return null;
        return new Slot(
                fileId,
                obj.optString("label", ""),
                size,
                obj.optBoolean("enabled", false));
    }
}
