/**
 * Host AI agent safety HUD status and remote human-supervision controls
 * ({@code GET/POST /api/native/v1/workstation/agent}) gated strictly on
 * {@link HostCapabilities.Feature#WORKSTATION_AGENT}.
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
import java.util.Objects;

/** Typed representation of {@code GET/POST /workstation/agent} wire messages and capability gating. */
public final class NativeWorkstationAgent {
    private NativeWorkstationAgent() { }

    /** Maximum number of redacted audit rows projected into {@link Status#auditTail}. */
    public static final int MAX_AUDIT_TAIL = 5;

    /** Host AI agent lifecycle state. */
    public enum State {
        DISABLED("disabled"),
        IDLE("idle"),
        AWAITING_APPROVAL("awaiting_approval"),
        ACTIVE("active"),
        PAUSED("paused"),
        KILLED("killed"),
        UNKNOWN("unknown");

        public final String wire;

        State(String wire) {
            this.wire = wire;
        }

        public static State fromWire(String raw) {
            if (raw == null) return UNKNOWN;
            switch (raw.trim().toLowerCase(Locale.ROOT)) {
                case "disabled": return DISABLED;
                case "idle": return IDLE;
                case "awaiting_approval": return AWAITING_APPROVAL;
                case "active": return ACTIVE;
                case "paused": return PAUSED;
                case "killed": return KILLED;
                default: return UNKNOWN;
            }
        }
    }

    /** Remote human-supervision control action for {@code POST /workstation/agent}. */
    public enum Action {
        APPROVE("approve"),
        DENY("deny"),
        PAUSE("pause"),
        TAKEOVER("takeover"),
        RESET("reset");

        public final String wire;

        Action(String wire) {
            this.wire = wire;
        }
    }

    /** One redacted audit entry in {@link Status#auditTail}. */
    public static final class AuditRow {
        public final long timestampMs;
        public final String tool;
        public final String outcome;
        public final String summary;

        public AuditRow(long timestampMs, String tool, String outcome, String summary) {
            this.timestampMs = timestampMs;
            this.tool = tool == null ? "" : tool;
            this.outcome = outcome == null ? "" : outcome;
            this.summary = summary == null ? "" : summary;
        }

        public static AuditRow parse(Json.Obj obj) {
            return new AuditRow(
                    obj.optLong("timestamp_ms"),
                    obj.optString("tool", ""),
                    obj.optString("outcome", ""),
                    obj.optString("summary", ""));
        }

        @Override
        public boolean equals(Object other) {
            if (this == other) return true;
            if (!(other instanceof AuditRow)) return false;
            AuditRow that = (AuditRow) other;
            return timestampMs == that.timestampMs
                    && tool.equals(that.tool)
                    && outcome.equals(that.outcome)
                    && summary.equals(that.summary);
        }

        @Override
        public int hashCode() {
            return Objects.hash(timestampMs, tool, outcome, summary);
        }
    }

    /** Immutable snapshot of {@code GET/POST /api/native/v1/workstation/agent}. */
    public static final class Status {
        public static final Status UNAVAILABLE = new Status(
                false, State.DISABLED, false, false, false, false,
                null, null, null, null, 0, 0, "Ctrl+Alt+Esc", false, false, 0L,
                Collections.emptyList());

        public final boolean available;
        public final State state;
        public final boolean active;
        public final boolean paused;
        public final boolean awaitingApproval;
        public final boolean killed;
        public final String controlSessionId;
        public final String pendingRequestId;
        public final String agentName;
        public final String reason;
        public final int actionsPerSec;
        public final int maxActionsPerSec;
        public final String panicHotkey;
        public final boolean panicHotkeyRegistered;
        public final boolean spectatorIsolated;
        public final long cooldownRemainingMs;
        public final List<AuditRow> auditTail;

        public Status(boolean available, State state, boolean active, boolean paused,
                      boolean awaitingApproval, boolean killed, String controlSessionId,
                      String agentName, String reason, int actionsPerSec, int maxActionsPerSec,
                      String panicHotkey, boolean panicHotkeyRegistered, boolean spectatorIsolated,
                      long cooldownRemainingMs, List<AuditRow> auditTail) {
            this(available, state, active, paused, awaitingApproval, killed, controlSessionId,
                    null, agentName, reason, actionsPerSec, maxActionsPerSec, panicHotkey,
                    panicHotkeyRegistered, spectatorIsolated, cooldownRemainingMs, auditTail);
        }

        public Status(boolean available, State state, boolean active, boolean paused,
                      boolean awaitingApproval, boolean killed, String controlSessionId,
                      String pendingRequestId, String agentName, String reason,
                      int actionsPerSec, int maxActionsPerSec, String panicHotkey,
                      boolean panicHotkeyRegistered, boolean spectatorIsolated,
                      long cooldownRemainingMs, List<AuditRow> auditTail) {
            this.available = available;
            this.state = state == null ? State.UNKNOWN : state;
            this.active = active;
            this.paused = paused;
            this.awaitingApproval = awaitingApproval;
            this.killed = killed;
            this.controlSessionId = trimOrNull(controlSessionId);
            this.pendingRequestId = awaitingApproval ? trimOrNull(pendingRequestId) : null;
            this.agentName = trimOrNull(agentName);
            this.reason = trimOrNull(reason);
            this.actionsPerSec = Math.max(0, actionsPerSec);
            this.maxActionsPerSec = Math.max(0, maxActionsPerSec);
            this.panicHotkey = panicHotkey == null ? "" : panicHotkey;
            this.panicHotkeyRegistered = panicHotkeyRegistered;
            this.spectatorIsolated = spectatorIsolated;
            this.cooldownRemainingMs = Math.max(0L, cooldownRemainingMs);
            this.auditTail = capAudit(auditTail);
        }

        private static String trimOrNull(String value) {
            if (value == null) return null;
            String trimmed = value.trim();
            return trimmed.isEmpty() ? null : trimmed;
        }

        private static List<AuditRow> capAudit(List<AuditRow> source) {
            if (source == null || source.isEmpty()) return Collections.emptyList();
            List<AuditRow> clean = new ArrayList<>(source.size());
            for (AuditRow row : source) {
                if (row != null) clean.add(row);
            }
            if (clean.isEmpty()) return Collections.emptyList();
            int from = Math.max(0, clean.size() - MAX_AUDIT_TAIL);
            return Collections.unmodifiableList(new ArrayList<>(clean.subList(from, clean.size())));
        }

        /** True when the HUD should surface an active supervision banner. */
        public boolean requiresAttentionBanner() {
            return available && (active || paused || awaitingApproval || killed
                    || state == State.AWAITING_APPROVAL || state == State.ACTIVE
                    || state == State.PAUSED || state == State.KILLED);
        }

        public static Status parse(Json.Obj json) {
            State parsed = State.fromWire(json.optString("state", "unknown"));
            boolean available = json.optBoolean("available", false);
            boolean active = json.optBoolean("active", parsed == State.ACTIVE);
            boolean paused = json.optBoolean("paused", parsed == State.PAUSED);
            boolean awaiting = json.optBoolean("awaiting_approval", parsed == State.AWAITING_APPROVAL);
            boolean killed = json.optBoolean("killed", parsed == State.KILLED);
            List<AuditRow> rows = new ArrayList<>();
            Json.Arr tail = json.optArray("audit_tail");
            if (tail != null) {
                for (int i = 0; i < tail.length(); i++) {
                    Json.Obj row = tail.optObject(i);
                    if (row != null) rows.add(AuditRow.parse(row));
                }
            }
            return new Status(
                    available,
                    parsed,
                    active,
                    paused,
                    awaiting,
                    killed,
                    json.isNull("control_session_id") ? null : json.optString("control_session_id", null),
                    json.isNull("pending_request_id") ? null : json.optString("pending_request_id", null),
                    json.isNull("agent_name") ? null : json.optString("agent_name", null),
                    json.isNull("reason") ? null : json.optString("reason", null),
                    json.optInt("actions_per_sec", 0),
                    json.optInt("max_actions_per_sec", 0),
                    json.optString("panic_hotkey", "Ctrl+Alt+Esc"),
                    json.optBoolean("panic_hotkey_registered", false),
                    json.optBoolean("spectator_isolated", false),
                    json.optLong("cooldown_remaining_ms"),
                    rows);
        }

        @Override
        public boolean equals(Object other) {
            if (this == other) return true;
            if (!(other instanceof Status)) return false;
            Status that = (Status) other;
            return available == that.available
                    && state == that.state
                    && active == that.active
                    && paused == that.paused
                    && awaitingApproval == that.awaitingApproval
                    && killed == that.killed
                    && Objects.equals(controlSessionId, that.controlSessionId)
                    && Objects.equals(pendingRequestId, that.pendingRequestId)
                    && Objects.equals(agentName, that.agentName)
                    && Objects.equals(reason, that.reason)
                    && actionsPerSec == that.actionsPerSec
                    && maxActionsPerSec == that.maxActionsPerSec
                    && panicHotkey.equals(that.panicHotkey)
                    && panicHotkeyRegistered == that.panicHotkeyRegistered
                    && spectatorIsolated == that.spectatorIsolated
                    && cooldownRemainingMs == that.cooldownRemainingMs
                    && auditTail.equals(that.auditTail);
        }

        @Override
        public int hashCode() {
            return Objects.hash(available, state, active, paused, awaitingApproval, killed,
                    controlSessionId, pendingRequestId, agentName, reason, actionsPerSec,
                    maxActionsPerSec, panicHotkey, panicHotkeyRegistered, spectatorIsolated,
                    cooldownRemainingMs, auditTail);
        }
    }

    /** Whether {@code host} offers workstation agent supervision via {@link HostCapabilities#hasWorkstationAgent()}. */
    public static boolean hostOffers(ComputerDetails host) {
        if (host == null || host.caps == null) return false;
        if (host.caps.hasWorkstationAgent()) return true;
        String known = KnownCapabilities.of(host.uuid);
        if (known == null) return false;
        try {
            return host.caps.withNativeCapabilities(known).hasWorkstationAgent();
        } catch (JSONException e) {
            LimeLog.warning("Workstation agent: unreadable native capabilities: " + e.getMessage());
            return false;
        }
    }

    /** Whether the cached native capabilities for {@code hostUuid} advertise {@code workstation_agent}. */
    public static boolean hostUuidOffers(String hostUuid) {
        if (hostUuid == null || hostUuid.trim().isEmpty()) return false;
        String listing = KnownCapabilities.current(hostUuid);
        if (listing == null) listing = KnownCapabilities.of(hostUuid);
        if (listing == null) return false;
        NativeCapabilities caps = NativeCapabilities.parseOptional(listing);
        return caps != null && caps.offersWorkstationAgent();
    }
}
