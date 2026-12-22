/** Named touch layouts, their bindings and local version history. */
package com.limelight.binding.input.pad;

import android.content.Context;
import android.content.SharedPreferences;

import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.List;
import java.util.Locale;
import java.util.Map;

/**
 * Reusable named touch and controller layout presets stored in {@code SharedPreferences("osc_modern")}
 * (Nightjar #302). Keys live under disjoint prefixes ({@code preset:meta:<id>},
 * {@code preset:landscape:<id>}, {@code preset:portrait:<id>}, {@code gamepreset:<gameKey>},
 * {@code padgamepreset:<gameKey>:<model>}) so they never collide with {@link PadLayoutKeys#ours} or
 * {@link PadControllerLayouts}. Deleting a preset automatically clears any dangling game or
 * controller bindings pointing to it.
 */
public final class PadNamedPresets {
    static final String META_PREFIX = "preset:meta:";
    static final String LANDSCAPE_PREFIX = "preset:landscape:";
    static final String PORTRAIT_PREFIX = "preset:portrait:";
    static final String VERSION_PREFIX = "preset:ver:";
    static final String TRASH_PREFIX = "preset:trash:";
    static final String GAME_PRESET_PREFIX = "gamepreset:";
    static final String PAD_GAME_PRESET_PREFIX = "padgamepreset:";
    public static final int MAX_NAME_LENGTH = 48;
    /** Maximum number of previous layout snapshots kept per preset (#402). */
    public static final int MAX_HISTORY_VERSIONS = 5;

    /** Summary metadata for one saved preset. */
    public static final class Entry {
        public final String id;
        public final String name;
        public final long updatedAtMs;
        public final boolean hasLandscape;
        public final boolean hasPortrait;

        Entry(String id, String name, long updatedAtMs, boolean hasLandscape, boolean hasPortrait) {
            this.id = id;
            this.name = name;
            this.updatedAtMs = updatedAtMs;
            this.hasLandscape = hasLandscape;
            this.hasPortrait = hasPortrait;
        }
    }

    /** A previous version snapshot recorded before overwriting or restoring a preset (#402). */
    public static final class Version {
        public final int index;
        public final long savedAtMs;
        public final boolean landscape;
        public final String serialized;

        Version(int index, long savedAtMs, boolean landscape, String serialized) {
            this.index = index;
            this.savedAtMs = savedAtMs;
            this.landscape = landscape;
            this.serialized = serialized;
        }
    }

    /** Metadata for the most recently deleted preset that can be restored with Undo (#402). */
    public static final class DeletedEntry {
        public final String id;
        public final String name;
        public final long deletedAtMs;

        DeletedEntry(String id, String name, long deletedAtMs) {
            this.id = id;
            this.name = name;
            this.deletedAtMs = deletedAtMs;
        }
    }

    private PadNamedPresets() {
    }

    public static String metaKey(String id) {
        return META_PREFIX + sanitizeId(id);
    }

    public static String layoutKey(String id, boolean landscape) {
        return (landscape ? LANDSCAPE_PREFIX : PORTRAIT_PREFIX) + sanitizeId(id);
    }

    public static String gamePresetKey(String gameKey) {
        return GAME_PRESET_PREFIX + gameKey;
    }

    public static String padGamePresetKey(String gameKey, String model) {
        return PAD_GAME_PRESET_PREFIX + gameKey + ':' + model;
    }

    public static String versionKey(String id, int index) {
        return VERSION_PREFIX + sanitizeId(id) + ':' + index;
    }

    /** Returns true if {@code key} belongs to named preset storage. */
    public static boolean isPresetKey(String key) {
        return key != null && (key.startsWith(META_PREFIX) || key.startsWith(LANDSCAPE_PREFIX)
                || key.startsWith(PORTRAIT_PREFIX) || key.startsWith(VERSION_PREFIX)
                || key.startsWith(TRASH_PREFIX) || key.startsWith(GAME_PRESET_PREFIX)
                || key.startsWith(PAD_GAME_PRESET_PREFIX));
    }

    public static SharedPreferences store(Context context) {
        return context.getSharedPreferences(ModernController.PREFS, Context.MODE_PRIVATE);
    }

    /** Convenience check using the app's {@code osc_modern} store. */
    public static boolean hasAny(Context context) {
        if (context == null) return false;
        return !list(store(context)).isEmpty();
    }

    /** Creates a new named preset from {@code layout} for the active orientation and returns its {@link Entry}. */
    public static Entry create(SharedPreferences store, String name, boolean landscape, PadLayout layout) {
        return create(store, name, landscape, layout, null);
    }

    /**
     * Creates a new named preset storing {@code primary} for {@code landscape} and optionally
     * {@code otherOrientation} for the opposite orientation.
     */
    public static Entry create(SharedPreferences store, String name, boolean landscape,
                               PadLayout primary, PadLayout otherOrientation) {
        if (store == null || primary == null) return null;
        String cleanName = sanitizeName(name);
        if (cleanName.isEmpty()) return null;
        String id = uniqueId(store, cleanName);
        long now = System.currentTimeMillis();
        SharedPreferences.Editor edit = store.edit();
        edit.putString(metaKey(id), formatMeta(now, cleanName));
        edit.putString(layoutKey(id, landscape), primary.serialize());
        if (otherOrientation != null) {
            edit.putString(layoutKey(id, !landscape), otherOrientation.serialize());
        }
        edit.apply();
        return new Entry(id, cleanName, now,
                landscape || otherOrientation != null,
                !landscape || otherOrientation != null);
    }

    /**
     * Saves or updates {@code id} for {@code landscape} without discarding the opposite orientation
     * if already saved. Creates metadata if absent.
     */
    public static Entry save(SharedPreferences store, String id, String name, boolean landscape, PadLayout layout) {
        if (store == null || layout == null) return null;
        String cleanId = sanitizeId(id);
        if (cleanId.isEmpty()) return create(store, name, landscape, layout);
        Entry existing = meta(store, cleanId);
        String cleanName = sanitizeName(name);
        if (cleanName.isEmpty()) {
            cleanName = existing != null ? existing.name : cleanId;
        }
        long now = System.currentTimeMillis();
        SharedPreferences.Editor edit = store.edit();
        edit.putString(metaKey(cleanId), formatMeta(now, cleanName));
        edit.putString(layoutKey(cleanId, landscape), layout.serialize());
        edit.apply();
        boolean hasLand = landscape || store.contains(layoutKey(cleanId, true));
        boolean hasPort = !landscape || store.contains(layoutKey(cleanId, false));
        return new Entry(cleanId, cleanName, now, hasLand, hasPort);
    }

    /**
     * Overwrites an existing preset {@code id} for {@code landscape} with {@code layout},
     * archiving the prior layout snapshot for that orientation into bounded version history
     * ({@link #MAX_HISTORY_VERSIONS}) so overwrites can be undone (#401, #402).
     * Returns null if {@code id} does not exist.
     */
    public static Entry overwrite(SharedPreferences store, String id, boolean landscape, PadLayout layout) {
        if (store == null || layout == null) return null;
        String cleanId = sanitizeId(id);
        if (cleanId.isEmpty()) return null;
        Entry existing = meta(store, cleanId);
        if (existing == null) return null;
        long now = System.currentTimeMillis();
        String next = layout.serialize();
        String prev = store.getString(layoutKey(cleanId, landscape), null);
        SharedPreferences.Editor edit = store.edit();
        if (prev != null && !prev.equals(next)) {
            List<Version> history = listVersions(store, cleanId);
            long prevTs = existing.updatedAtMs > 0L ? existing.updatedAtMs : now;
            List<Version> updated = new ArrayList<>(Math.min(MAX_HISTORY_VERSIONS, history.size() + 1));
            updated.add(new Version(0, prevTs, landscape, prev));
            for (int i = 0; i < history.size() && updated.size() < MAX_HISTORY_VERSIONS; i++) {
                updated.add(history.get(i));
            }
            writeVersions(edit, cleanId, updated);
        }
        edit.putString(metaKey(cleanId), formatMeta(now, existing.name));
        edit.putString(layoutKey(cleanId, landscape), next);
        edit.apply();
        boolean hasLand = landscape || store.contains(layoutKey(cleanId, true));
        boolean hasPort = !landscape || store.contains(layoutKey(cleanId, false));
        return new Entry(cleanId, existing.name, now, hasLand, hasPort);
    }

    /** Looks up a saved preset by exact case-insensitive name, or null if none matches. */
    public static Entry findByName(SharedPreferences store, String name) {
        String cleanName = sanitizeName(name);
        if (store == null || cleanName.isEmpty()) return null;
        for (Entry entry : list(store)) {
            if (entry.name.equalsIgnoreCase(cleanName)) return entry;
        }
        return null;
    }

    /** Returns recorded previous versions for {@code id}, newest first. */
    public static List<Version> listVersions(SharedPreferences store, String id) {
        if (store == null) return Collections.emptyList();
        String cleanId = sanitizeId(id);
        if (cleanId.isEmpty() || !exists(store, cleanId)) return Collections.emptyList();
        List<Version> versions = new ArrayList<>();
        for (int i = 0; i < MAX_HISTORY_VERSIONS; i++) {
            String raw = store.getString(versionKey(cleanId, i), null);
            Version parsed = parseVersion(versions.size(), raw);
            if (parsed != null) versions.add(parsed);
        }
        return versions;
    }

    /**
     * Restores the saved version at {@code versionIndex} (0 = most recent previous version) for
     * preset {@code id}, pushing the current layout onto history so the restore itself is undoable (#402).
     * Returns the restored {@link Version}, or null if invalid.
     */
    public static Version restoreVersion(SharedPreferences store, String id, int versionIndex) {
        if (store == null || versionIndex < 0) return null;
        String cleanId = sanitizeId(id);
        if (cleanId.isEmpty()) return null;
        Entry existing = meta(store, cleanId);
        if (existing == null) return null;
        List<Version> history = listVersions(store, cleanId);
        if (versionIndex >= history.size()) return null;
        Version target = history.get(versionIndex);
        long now = System.currentTimeMillis();
        String current = store.getString(layoutKey(cleanId, target.landscape), null);
        List<Version> remaining = new ArrayList<>(MAX_HISTORY_VERSIONS);
        if (current != null && !current.equals(target.serialized)) {
            long currentTs = existing.updatedAtMs > 0L ? existing.updatedAtMs : now;
            remaining.add(new Version(0, currentTs, target.landscape, current));
        }
        for (int i = 0; i < history.size() && remaining.size() < MAX_HISTORY_VERSIONS; i++) {
            if (i != versionIndex) remaining.add(history.get(i));
        }
        SharedPreferences.Editor edit = store.edit();
        writeVersions(edit, cleanId, remaining);
        edit.putString(metaKey(cleanId), formatMeta(now, existing.name));
        edit.putString(layoutKey(cleanId, target.landscape), target.serialized);
        edit.apply();
        return target;
    }

    /** Returns all saved presets sorted case-insensitively by name. */
    public static List<Entry> list(SharedPreferences store) {
        if (store == null) return Collections.emptyList();
        return listSnapshot(store.getAll());
    }

    /** Lets export read metadata and exact orientations from the same snapshot. */
    public static List<Entry> listSnapshot(Map<String, ?> all) {
        List<Entry> entries = new ArrayList<>();
        for (Map.Entry<String, ?> item : all.entrySet()) {
            String key = item.getKey();
            if (key == null || !key.startsWith(META_PREFIX)) continue;
            String id = sanitizeId(key.substring(META_PREFIX.length()));
            if (id.isEmpty()) continue;
            boolean hasLand = all.get(layoutKey(id, true)) instanceof String;
            boolean hasPort = all.get(layoutKey(id, false)) instanceof String;
            if (!hasLand && !hasPort) continue;
            String raw = item.getValue() instanceof String ? (String) item.getValue() : null;
            Entry parsed = parseMeta(id, raw, hasLand, hasPort);
            if (parsed != null) entries.add(parsed);
        }
        entries.sort(Comparator.comparing((Entry e) -> e.name, String.CASE_INSENSITIVE_ORDER)
                .thenComparing(e -> e.id));
        return entries;
    }

    /** Looks up metadata for a single preset id, or null if absent or missing layout data. */
    public static Entry meta(SharedPreferences store, String id) {
        if (store == null) return null;
        String cleanId = sanitizeId(id);
        if (cleanId.isEmpty()) return null;
        String raw = store.getString(metaKey(cleanId), null);
        if (raw == null) return null;
        boolean hasLand = store.contains(layoutKey(cleanId, true));
        boolean hasPort = store.contains(layoutKey(cleanId, false));
        if (!hasLand && !hasPort) return null;
        return parseMeta(cleanId, raw, hasLand, hasPort);
    }

    public static boolean exists(SharedPreferences store, String id) {
        return meta(store, id) != null;
    }

    /**
     * Reads the serialized layout for {@code id} in {@code landscape}, gracefully falling back to
     * the opposite orientation when only one orientation was saved. Returns null if not found.
     */
    public static String read(SharedPreferences store, String id, boolean landscape) {
        if (store == null) return null;
        String cleanId = sanitizeId(id);
        if (cleanId.isEmpty() || !store.contains(metaKey(cleanId))) return null;
        String exact = store.getString(layoutKey(cleanId, landscape), null);
        if (exact != null) return exact;
        return store.getString(layoutKey(cleanId, !landscape), null);
    }

    /** Parses {@link #read(SharedPreferences, String, boolean)} into a {@link PadLayout}, or null if missing. */
    public static PadLayout readLayout(SharedPreferences store, String id, boolean landscape) {
        String text = read(store, id, landscape);
        return text == null ? null : PadLayout.parse(text);
    }

    /** Renames an existing preset while preserving all layouts and game/controller bindings. */
    public static boolean rename(SharedPreferences store, String id, String newName) {
        if (store == null) return false;
        String cleanId = sanitizeId(id);
        String cleanName = sanitizeName(newName);
        if (cleanId.isEmpty() || cleanName.isEmpty() || !exists(store, cleanId)) return false;
        store.edit().putString(metaKey(cleanId), formatMeta(System.currentTimeMillis(), cleanName)).apply();
        return true;
    }

    /**
     * Deletes {@code id} (metadata, landscape/portrait layouts, and version history), removes every
     * dangling {@code gamepreset:*} and {@code padgamepreset:*} binding referencing it, and saves a
     * single undoable snapshot so the user can restore an accidental delete (#402).
     */
    public static boolean delete(SharedPreferences store, String id) {
        if (store == null) return false;
        String cleanId = sanitizeId(id);
        if (cleanId.isEmpty()) return false;
        Entry existing = meta(store, cleanId);
        String land = store.getString(layoutKey(cleanId, true), null);
        String port = store.getString(layoutKey(cleanId, false), null);
        boolean existed = store.contains(metaKey(cleanId)) || land != null || port != null;
        SharedPreferences.Editor edit = store.edit();
        List<String> savedBindings = new ArrayList<>();
        List<String> savedSnapshots = new ArrayList<>();
        for (Map.Entry<String, ?> item : store.getAll().entrySet()) {
            String key = item.getKey();
            if (key == null) continue;
            if ((key.startsWith(GAME_PRESET_PREFIX) || key.startsWith(PAD_GAME_PRESET_PREFIX))
                    && cleanId.equals(item.getValue())) {
                savedBindings.add(key);
                savedSnapshots.add(explicitLayoutSnapshot(store, key));
                edit.remove(key);
            }
        }
        if (existing != null && (land != null || port != null)) {
            clearTrash(store, edit);
            edit.putString(TRASH_PREFIX + "meta", System.currentTimeMillis() + "|" + cleanId + "|" + existing.name);
            if (land != null) edit.putString(TRASH_PREFIX + "landscape", land);
            if (port != null) edit.putString(TRASH_PREFIX + "portrait", port);
            if (!savedBindings.isEmpty()) {
                edit.putInt(TRASH_PREFIX + "bindcount", savedBindings.size());
                for (int i = 0; i < savedBindings.size(); i++) {
                    edit.putString(TRASH_PREFIX + "bind:" + i, savedBindings.get(i));
                    edit.putString(TRASH_PREFIX + "bindsnap:" + i, savedSnapshots.get(i));
                }
            }
            for (int i = 0; i < MAX_HISTORY_VERSIONS; i++) {
                String ver = store.getString(versionKey(cleanId, i), null);
                if (ver != null) edit.putString(TRASH_PREFIX + "ver:" + i, ver);
            }
        }
        edit.remove(metaKey(cleanId))
                .remove(layoutKey(cleanId, true))
                .remove(layoutKey(cleanId, false));
        for (int i = 0; i < MAX_HISTORY_VERSIONS; i++) {
            edit.remove(versionKey(cleanId, i));
        }
        edit.apply();
        return existed;
    }

    /** Returns metadata for the most recently deleted preset, or null if none can be undone (#402). */
    public static DeletedEntry lastDeleted(SharedPreferences store) {
        if (store == null) return null;
        String raw = store.getString(TRASH_PREFIX + "meta", null);
        if (raw == null) return null;
        boolean hasLand = store.contains(TRASH_PREFIX + "landscape");
        boolean hasPort = store.contains(TRASH_PREFIX + "portrait");
        if (!hasLand && !hasPort) return null;
        int first = raw.indexOf('|');
        if (first <= 0) return null;
        int second = raw.indexOf('|', first + 1);
        if (second <= first + 1) return null;
        long deletedAt = 0L;
        try {
            deletedAt = Long.parseLong(raw.substring(0, first));
        } catch (NumberFormatException ignored) {
            deletedAt = 0L;
        }
        String id = sanitizeId(raw.substring(first + 1, second));
        String name = sanitizeName(raw.substring(second + 1));
        if (id.isEmpty() || name.isEmpty()) return null;
        return new DeletedEntry(id, name, deletedAt);
    }

    /**
     * Restores the most recently deleted preset, its version history, and any still-unbound
     * game/controller bindings, clearing the undo snapshot (#402). Returns null if none is stored.
     */
    public static Entry restoreLastDeleted(SharedPreferences store) {
        DeletedEntry trash = lastDeleted(store);
        if (trash == null) return null;
        String land = store.getString(TRASH_PREFIX + "landscape", null);
        String port = store.getString(TRASH_PREFIX + "portrait", null);
        if (land == null && port == null) return null;
        String targetId = (exists(store, trash.id) || store.contains(metaKey(trash.id)))
                ? uniqueId(store, trash.name) : trash.id;
        long now = System.currentTimeMillis();
        SharedPreferences.Editor edit = store.edit();
        edit.putString(metaKey(targetId), formatMeta(now, trash.name));
        if (land != null) edit.putString(layoutKey(targetId, true), land);
        if (port != null) edit.putString(layoutKey(targetId, false), port);
        for (int i = 0; i < MAX_HISTORY_VERSIONS; i++) {
            String ver = store.getString(TRASH_PREFIX + "ver:" + i, null);
            if (ver != null) edit.putString(versionKey(targetId, i), ver);
        }
        int bindCount = store.getInt(TRASH_PREFIX + "bindcount", 0);
        for (int i = 0; i < bindCount; i++) {
            String key = store.getString(TRASH_PREFIX + "bind:" + i, null);
            if (key == null || store.contains(key)) continue;
            if (!key.startsWith(GAME_PRESET_PREFIX) && !key.startsWith(PAD_GAME_PRESET_PREFIX)) continue;
            String beforeSnap = store.getString(TRASH_PREFIX + "bindsnap:" + i, "");
            String currentSnap = explicitLayoutSnapshot(store, key);
            if (!currentSnap.isEmpty() && !currentSnap.equals(beforeSnap)) {
                // A newer explicit custom layout was saved after deletion; do not hide it behind the restored binding.
                continue;
            }
            edit.putString(key, targetId);
        }
        clearTrash(store, edit);
        edit.apply();
        return new Entry(targetId, trash.name, now, land != null, port != null);
    }

    /** Captures any explicit per-game or per-(game, controller) layout strings associated with a binding key. */
    private static String explicitLayoutSnapshot(SharedPreferences store, String bindingKey) {
        if (bindingKey.startsWith(GAME_PRESET_PREFIX)) {
            String gameKey = bindingKey.substring(GAME_PRESET_PREFIX.length());
            String land = store.getString(PadLayoutKeys.key(true, gameKey), null);
            String port = store.getString(PadLayoutKeys.key(false, gameKey), null);
            String legacy = store.getString(PadLayoutKeys.legacyKey(gameKey), null);
            if (land == null && port == null && legacy == null) return "";
            return (land == null ? "" : land) + '\u0000' + (port == null ? "" : port)
                    + '\u0000' + (legacy == null ? "" : legacy);
        }
        if (bindingKey.startsWith(PAD_GAME_PRESET_PREFIX)) {
            String suffix = bindingKey.substring(PAD_GAME_PRESET_PREFIX.length());
            String land = null;
            String port = null;
            for (Map.Entry<String, ?> item : store.getAll().entrySet()) {
                String k = item.getKey();
                if (k == null || !k.startsWith(PadControllerLayouts.GAME_ROOT + ':')) continue;
                String rest = k.substring(PadControllerLayouts.GAME_ROOT.length() + 1);
                boolean isLand = rest.startsWith(PadLayoutKeys.LANDSCAPE + ':');
                boolean isPort = rest.startsWith(PadLayoutKeys.PORTRAIT + ':');
                if (!isLand && !isPort) continue;
                int lenStart = rest.indexOf(':') + 1;
                int lenEnd = rest.indexOf(':', lenStart);
                if (lenEnd <= lenStart) continue;
                int gameLen;
                try {
                    gameLen = Integer.parseInt(rest.substring(lenStart, lenEnd));
                } catch (NumberFormatException ignored) {
                    continue;
                }
                int gameStart = lenEnd + 1;
                if (gameLen <= 0 || gameStart + gameLen + 1 >= rest.length()
                        || rest.charAt(gameStart + gameLen) != ':') continue;
                if (rest.substring(gameStart).equals(suffix) && item.getValue() instanceof String) {
                    if (isLand) land = (String) item.getValue();
                    else port = (String) item.getValue();
                }
            }
            if (land == null && port == null) return "";
            return (land == null ? "" : land) + '\u0000' + (port == null ? "" : port);
        }
        return "";
    }

    /** Binds {@code presetId} as the default preset for {@code gameKey} (returns false if preset does not exist). */
    public static boolean bindToGame(SharedPreferences store, String gameKey, String presetId) {
        if (store == null || gameKey == null || gameKey.isEmpty()) return false;
        String cleanId = sanitizeId(presetId);
        if (!exists(store, cleanId)) return false;
        store.edit().putString(gamePresetKey(gameKey), cleanId).apply();
        return true;
    }

    /** Clears any named preset binding for {@code gameKey}. */
    public static void unbindGame(SharedPreferences store, String gameKey) {
        if (store == null || gameKey == null || gameKey.isEmpty()) return;
        store.edit().remove(gamePresetKey(gameKey)).apply();
    }

    /** Returns the bound preset id for {@code gameKey} if it still exists, or null. */
    public static String boundPresetForGame(SharedPreferences store, String gameKey) {
        if (store == null || gameKey == null || gameKey.isEmpty()) return null;
        String id = store.getString(gamePresetKey(gameKey), null);
        return id != null && exists(store, id) ? id : null;
    }

    /** Binds {@code presetId} for a specific {@code (gameKey, controllerModel)} pair. */
    public static boolean bindToGameController(SharedPreferences store, String gameKey, String model, String presetId) {
        if (store == null || gameKey == null || gameKey.isEmpty() || model == null || model.isEmpty()) return false;
        String cleanId = sanitizeId(presetId);
        if (!exists(store, cleanId)) return false;
        store.edit().putString(padGamePresetKey(gameKey, model), cleanId).apply();
        return true;
    }

    /** Returns the bound preset id for {@code (gameKey, controllerModel)} if it still exists, or null. */
    public static String boundPresetForGameController(SharedPreferences store, String gameKey, String model) {
        if (store == null || gameKey == null || gameKey.isEmpty() || model == null || model.isEmpty()) return null;
        String id = store.getString(padGamePresetKey(gameKey, model), null);
        return id != null && exists(store, id) ? id : null;
    }

    /** Sanitizes a preset id to lowercase ASCII letters, digits, underscores, and hyphens (max 32 chars). */
    public static String sanitizeId(String raw) {
        if (raw == null) return "";
        String trimmed = raw.trim().toLowerCase(Locale.ROOT);
        StringBuilder out = new StringBuilder(Math.min(32, trimmed.length()));
        for (int i = 0; i < trimmed.length() && out.length() < 32; i++) {
            char c = trimmed.charAt(i);
            if ((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '_' || c == '-') {
                out.append(c);
            }
        }
        return out.toString();
    }

    /** Sanitizes a human-readable preset name, trimming control chars and clamping length. */
    public static String sanitizeName(String raw) {
        if (raw == null) return "";
        StringBuilder out = new StringBuilder(Math.min(MAX_NAME_LENGTH, raw.length()));
        for (int i = 0; i < raw.length(); i++) {
            char c = raw.charAt(i);
            if (!Character.isISOControl(c)) out.append(c);
        }
        String trimmed = out.toString().trim();
        return trimmed.length() <= MAX_NAME_LENGTH ? trimmed : trimmed.substring(0, MAX_NAME_LENGTH);
    }

    private static String uniqueId(SharedPreferences store, String name) {
        StringBuilder slug = new StringBuilder(24);
        String lower = name.toLowerCase(Locale.ROOT);
        boolean lastDash = false;
        for (int i = 0; i < lower.length() && slug.length() < 24; i++) {
            char c = lower.charAt(i);
            if ((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9')) {
                slug.append(c);
                lastDash = false;
            } else if (!lastDash && slug.length() > 0) {
                slug.append('-');
                lastDash = true;
            }
        }
        while (slug.length() > 0 && slug.charAt(slug.length() - 1) == '-') {
            slug.setLength(slug.length() - 1);
        }
        String base = slug.length() > 0 ? slug.toString() : "preset";
        if (!store.contains(metaKey(base))) return base;
        for (int n = 2; n < 10000; n++) {
            String candidate = base + '-' + n;
            if (!store.contains(metaKey(candidate))) return candidate;
        }
        return base + '-' + (System.currentTimeMillis() & 0xFFFF);
    }

    private static void writeVersions(SharedPreferences.Editor edit, String cleanId, List<Version> versions) {
        int count = Math.min(MAX_HISTORY_VERSIONS, versions.size());
        for (int i = 0; i < count; i++) {
            Version v = versions.get(i);
            edit.putString(versionKey(cleanId, i), formatVersion(v.savedAtMs, v.landscape, v.serialized));
        }
        for (int i = count; i < MAX_HISTORY_VERSIONS; i++) {
            edit.remove(versionKey(cleanId, i));
        }
    }

    private static void clearTrash(SharedPreferences store, SharedPreferences.Editor edit) {
        for (String key : store.getAll().keySet()) {
            if (key != null && key.startsWith(TRASH_PREFIX)) {
                edit.remove(key);
            }
        }
    }

    private static String formatVersion(long savedAtMs, boolean landscape, String serialized) {
        return savedAtMs + "\n" + (landscape ? "L" : "P") + "\n" + serialized;
    }

    private static Version parseVersion(int index, String raw) {
        if (raw == null) return null;
        int first = raw.indexOf('\n');
        if (first <= 0) return null;
        int second = raw.indexOf('\n', first + 1);
        if (second <= first + 1 || second + 1 >= raw.length()) return null;
        long savedAt = 0L;
        try {
            savedAt = Long.parseLong(raw.substring(0, first));
        } catch (NumberFormatException ignored) {
            savedAt = 0L;
        }
        String orient = raw.substring(first + 1, second);
        if (!"L".equals(orient) && !"P".equals(orient)) return null;
        String serialized = raw.substring(second + 1);
        if (serialized.isEmpty()) return null;
        return new Version(index, savedAt, "L".equals(orient), serialized);
    }

    public static String formatMeta(long updatedAtMs, String name) {
        return updatedAtMs + "|" + name;
    }

    private static Entry parseMeta(String id, String raw, boolean hasLand, boolean hasPort) {
        if (raw == null) return null;
        int sep = raw.indexOf('|');
        long updatedAt = 0L;
        String name;
        if (sep > 0) {
            try {
                updatedAt = Long.parseLong(raw.substring(0, sep));
            } catch (NumberFormatException ignored) {
                updatedAt = 0L;
            }
            name = sanitizeName(raw.substring(sep + 1));
        } else {
            name = sanitizeName(raw);
        }
        if (name.isEmpty()) name = id;
        return new Entry(id, name, updatedAt, hasLand, hasPort);
    }
}
