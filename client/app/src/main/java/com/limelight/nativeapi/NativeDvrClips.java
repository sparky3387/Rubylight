/**
 * Stream DVR clip listing, download, and deletion models ({@code dvr.clips},
 * {@code dvr.clips.download}, {@code dvr.clips.delete}) gated strictly on
 * {@link HostCapabilities.Feature#STREAM_DVR} and {@link HostCapabilities.Feature#DVR_DOWNLOAD}.
 */
package com.limelight.nativeapi;

import com.limelight.LimeLog;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.jni.Json;

import org.json.JSONException;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Locale;

/** Typed models and capability helpers for the host DVR Clips Native API. */
public final class NativeDvrClips {
    private static final int MIN_CLIP_ID_LEN = 8;
    private static final int MAX_CLIP_ID_LEN = 64;

    private NativeDvrClips() { }

    /** Validates a clip identifier matching {@code [A-Za-z0-9_-]{8,64}} with no path separators. */
    public static boolean isValidClipId(String id) {
        if (id == null || id.length() < MIN_CLIP_ID_LEN || id.length() > MAX_CLIP_ID_LEN) {
            return false;
        }
        for (int i = 0; i < id.length(); i++) {
            char c = id.charAt(i);
            boolean ok = (c >= 'A' && c <= 'Z')
                    || (c >= 'a' && c <= 'z')
                    || (c >= '0' && c <= '9')
                    || c == '_' || c == '-';
            if (!ok) return false;
        }
        return true;
    }

    /** One saved replay or manual recording clip on the host. */
    public static final class Clip {
        public final String id;
        public final String appTitle;
        public final long createdUnixMs;
        public final long durationMs;
        public final int width;
        public final int height;
        public final double fps;
        public final String codec;
        public final boolean hdr;
        public final String container;
        public final long sizeBytes;
        public final String kind;
        public final boolean recovered;

        public Clip(String id, String appTitle, long createdUnixMs, long durationMs,
                    int width, int height, double fps, String codec, boolean hdr,
                    String container, long sizeBytes, String kind, boolean recovered) {
            this.id = id == null ? "" : id;
            this.appTitle = appTitle == null ? "" : appTitle;
            this.createdUnixMs = Math.max(0L, createdUnixMs);
            this.durationMs = Math.max(0L, durationMs);
            this.width = Math.max(0, width);
            this.height = Math.max(0, height);
            this.fps = Double.isFinite(fps) && fps > 0 ? fps : 0.0;
            this.codec = codec == null ? "" : codec;
            this.hdr = hdr;
            this.container = (container == null || container.trim().isEmpty()) ? "mp4" : container.trim();
            this.sizeBytes = Math.max(0L, sizeBytes);
            this.kind = kind == null ? "replay" : kind;
            this.recovered = recovered;
        }

        public boolean isManual() {
            return "manual".equalsIgnoreCase(kind);
        }

        /** Human-readable clip title, falling back to the clip id if app title is blank. */
        public String displayTitle() {
            String trimmed = appTitle.trim();
            return trimmed.isEmpty() ? id : trimmed;
        }

        /** Safe local filename such as {@code Hollow_Peaks_20261126-153012-replay-3f2a.mp4}. */
        public String suggestedFilename() {
            String sanitized = sanitizeTitle(appTitle);
            String ext = container.equalsIgnoreCase("mp4") ? "mp4" : "mp4";
            return sanitized.isEmpty() ? id + "." + ext : sanitized + "_" + id + "." + ext;
        }

        /** Formats {@link #durationMs} as {@code M:SS} or {@code H:MM:SS}. */
        public String formattedDuration() {
            long totalSecs = Math.max(0L, Math.round(durationMs / 1000.0));
            long hours = totalSecs / 3600L;
            long mins = (totalSecs % 3600L) / 60L;
            long secs = totalSecs % 60L;
            if (hours > 0) {
                return String.format(Locale.ROOT, "%d:%02d:%02d", hours, mins, secs);
            }
            return String.format(Locale.ROOT, "%d:%02d", mins, secs);
        }

        /** Compact stream spec summary such as {@code 1440p · 120 FPS · HEVC HDR}. */
        public String formattedSpec() {
            StringBuilder sb = new StringBuilder();
            if (height > 0) {
                sb.append(height).append('p');
            }
            if (fps > 0.0) {
                if (sb.length() > 0) sb.append(" · ");
                sb.append(Math.round(fps)).append(" FPS");
            }
            String upperCodec = formatCodec(codec);
            if (!upperCodec.isEmpty()) {
                if (sb.length() > 0) sb.append(" · ");
                sb.append(upperCodec);
                if (hdr) sb.append(" HDR");
            } else if (hdr) {
                if (sb.length() > 0) sb.append(" · ");
                sb.append("HDR");
            }
            return sb.toString();
        }

        public static Clip parse(Json.Obj obj) {
            String id = obj.getString("id");
            if (!isValidClipId(id)) {
                throw new Json.SyntaxException("Invalid clip id: " + id);
            }
            return new Clip(
                    id,
                    obj.optString("app_title", ""),
                    obj.optLong("created_unix_ms", 0L),
                    obj.optLong("duration_ms", 0L),
                    obj.optInt("width", 0),
                    obj.optInt("height", 0),
                    obj.optDouble("fps", 0.0),
                    obj.optString("codec", ""),
                    obj.optBoolean("hdr", false),
                    obj.optString("container", "mp4"),
                    obj.optLong("size_bytes", 0L),
                    obj.optString("kind", "replay"),
                    obj.optBoolean("recovered", false));
        }
    }

    /** One page of {@code GET /dvr/clips}. */
    public static final class ClipPage {
        public final List<Clip> clips;
        public final String nextCursor;
        public final long quotaUsedBytes;
        public final long quotaLimitBytes;

        public ClipPage(List<Clip> clips, String nextCursor, long quotaUsedBytes, long quotaLimitBytes) {
            this.clips = Collections.unmodifiableList(new ArrayList<>(clips));
            this.nextCursor = (nextCursor == null || nextCursor.isEmpty()) ? null : nextCursor;
            this.quotaUsedBytes = Math.max(0L, quotaUsedBytes);
            this.quotaLimitBytes = Math.max(0L, quotaLimitBytes);
        }

        public static ClipPage parse(Json.Obj obj) {
            List<Clip> out = new ArrayList<>();
            Json.Arr arr = obj.optArray("clips");
            if (arr != null) {
                for (int i = 0; i < arr.length(); i++) {
                    Json.Obj item = arr.optObject(i);
                    if (item != null) out.add(Clip.parse(item));
                }
            }
            String cursor = obj.isNull("next_cursor") ? null : obj.optString("next_cursor", null);
            return new ClipPage(
                    out,
                    cursor,
                    obj.optLong("quota_used_bytes", 0L),
                    obj.optLong("quota_limit_bytes", 0L));
        }
    }

    /** Answer of {@code dvr.clips.download}. */
    public static final class DownloadResult {
        public final String id;
        public final String path;
        public final long bytes;

        public DownloadResult(String id, String path, long bytes) {
            this.id = id;
            this.path = path;
            this.bytes = Math.max(0L, bytes);
        }

        public static DownloadResult parse(Json.Obj obj) {
            return new DownloadResult(
                    obj.getString("id"),
                    obj.getString("path"),
                    obj.optLong("bytes", 0L));
        }
    }

    /**
     * Whether {@code host} supports browsing and downloading saved DVR clips: requires both
     * {@link HostCapabilities.Feature#STREAM_DVR} and {@link HostCapabilities.Feature#DVR_DOWNLOAD}.
     */
    public static boolean hostOffers(ComputerDetails host) {
        if (host == null || host.caps == null) return false;
        HostCapabilities caps = host.caps;
        if (!caps.has(HostCapabilities.Feature.STREAM_DVR) || !caps.has(HostCapabilities.Feature.DVR_DOWNLOAD)) {
            String known = KnownCapabilities.of(host.uuid);
            if (known == null) return false;
            try {
                caps = caps.withNativeCapabilities(known);
            } catch (JSONException e) {
                LimeLog.warning("DVR clips: unreadable native capabilities: " + e.getMessage());
                return false;
            }
        }
        return caps.has(HostCapabilities.Feature.STREAM_DVR)
                && caps.has(HostCapabilities.Feature.DVR_DOWNLOAD);
    }

    static String sanitizeTitle(String title) {
        if (title == null) return "";
        StringBuilder sb = new StringBuilder();
        boolean lastUnderscore = false;
        for (int i = 0; i < title.length() && sb.length() < 40; i++) {
            char c = title.charAt(i);
            if ((c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') || c == '-') {
                sb.append(c);
                lastUnderscore = false;
            } else if (!lastUnderscore && sb.length() > 0) {
                sb.append('_');
                lastUnderscore = true;
            }
        }
        int end = sb.length();
        while (end > 0 && sb.charAt(end - 1) == '_') end--;
        return sb.substring(0, end);
    }

    private static String formatCodec(String raw) {
        if (raw == null || raw.trim().isEmpty()) return "";
        switch (raw.trim().toLowerCase(Locale.ROOT)) {
            case "h264":
            case "avc":
                return "H.264";
            case "hevc":
            case "h265":
                return "HEVC";
            case "av1":
                return "AV1";
            default:
                return raw.trim().toUpperCase(Locale.ROOT);
        }
    }
}
