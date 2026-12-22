/** Nightjar's paired workspace catalog transport. */
package com.limelight.nativeapi;

import com.limelight.nvstream.jni.Json;

import java.math.BigInteger;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/**
 * Paired Work controller workspace sync ({@code POST /api/native/v1/workstation/workspaces}).
 * Gate on the host's current native {@code workstation.workspaces.v1} listing and live View streams
 * permission; other gaming grants alone never enable it. The opaque attachment travels only in the
 * bounded request body and is never put into a URL, log line or cache.
 */
public final class NativeWorkstationWorkspaces {
    /** The native feature string that advertises this endpoint. */
    public static final String FEATURE = "workstation.workspaces.v1";
    /** The client's request body bound, matching the host's 16 KiB limit. */
    public static final int MAX_REQUEST_BYTES = 16 * 1024;

    private NativeWorkstationWorkspaces() {
    }

    // Keep the full u64 bit pattern in Java longs. Emit an unsigned decimal
    // integer on the wire, including when Java's sign bit is set.
    private static Number unsigned(long bits) {
        if (bits >= 0) return bits;
        return BigInteger.valueOf(bits & Long.MAX_VALUE).setBit(Long.SIZE - 1);
    }

    /** One typed request for {@link NativeApiClient#workstationWorkspaces}. */
    public static final class Request {
        private final String attachment;
        private final long generation;
        private final long requestId;
        private final Json.Obj operation;

        private Request(String attachment, long generation, long requestId, Json.Obj operation) {
            this.attachment = attachment;
            this.generation = generation;
            this.requestId = requestId;
            this.operation = operation;
        }

        /** Lists this device's workspace entries ({@code {"op":"list"}}). */
        public static Request list(String attachment, long generation, long requestId) {
            return new Request(attachment, generation, requestId,
                    Json.obj().put("op", "list"));
        }

        /**
         * Saves a workspace ({@code {"op":"save"}}). {@code id} null creates one; {@code layoutJson}
         * is this device's geometry JSON object, or null to preserve it on edits.
         */
        public static Request save(String attachment, long generation, long requestId,
                                   long expectedRevision, Long id, String workspaceJson,
                                   String layoutJson) throws Json.SyntaxException {
            Json.Obj operation = Json.obj()
                    .put("op", "save")
                    .put("expected_revision", unsigned(expectedRevision))
                    .put("id", id == null ? null : unsigned(id))
                    .put("workspace", Json.parseObjectWithUnsignedLongs(workspaceJson))
                    .put("layout", layoutJson == null ? null : Json.parseObjectWithUnsignedLongs(layoutJson));
            return new Request(attachment, generation, requestId, operation);
        }

        /** Deletes one workspace entry ({@code {"op":"delete"}}). */
        public static Request delete(String attachment, long generation, long requestId,
                                     long expectedRevision, long id) {
            Json.Obj operation = Json.obj()
                    .put("op", "delete")
                    .put("expected_revision", unsigned(expectedRevision))
                    .put("id", unsigned(id));
            return new Request(attachment, generation, requestId, operation);
        }

        Json.Obj toJson() {
            Json.Obj root = Json.obj();
            if (attachment != null) {
                root.put("attachment", attachment);
            }
            root.put("generation", unsigned(generation))
                    .put("request_id", unsigned(requestId))
                    .put("operation", operation);
            return root;
        }

        @Override
        public String toString() {
            return "NativeWorkstationWorkspaces.Request{generation=" + generation
                    + ",requestId=" + requestId + "}";
        }
    }

    /** One workspace entry projected for this device. */
    public static final class Entry {
        public final long id;
        public final Json.Obj workspace;
        /** This device's layout geometry, or null when none is stored. */
        public final Json.Obj layout;

        Entry(long id, Json.Obj workspace, Json.Obj layout) {
            this.id = id;
            this.workspace = workspace;
            this.layout = layout;
        }
    }

    /** The host's typed answer for {@code POST /workstation/workspaces}. */
    public static final class Response {
        public final long generation;
        public final long requestId;
        public final long revision;
        public final List<Entry> entries;

        Response(long generation, long requestId, long revision, List<Entry> entries) {
            this.generation = generation;
            this.requestId = requestId;
            this.revision = revision;
            this.entries = Collections.unmodifiableList(entries);
        }

        static Response parse(Json.Obj json) {
            Json.Arr rawEntries = json.getArray("entries");
            List<Entry> entries = new ArrayList<>();
            for (int i = 0; i < rawEntries.length(); i++) {
                Json.Obj entry = rawEntries.getObject(i);
                Json.Obj layout = entry.isNull("layout") ? null : entry.getObject("layout");
                entries.add(new Entry(entry.getUnsignedLong("id"), entry.getObject("workspace"), layout));
            }
            return new Response(json.getUnsignedLong("generation"), json.getUnsignedLong("request_id"),
                    json.getUnsignedLong("revision"), entries);
        }

        @Override
        public String toString() {
            return "NativeWorkstationWorkspaces.Response{revision=" + revision
                    + ",entries=" + entries.size() + "}";
        }
    }
}
