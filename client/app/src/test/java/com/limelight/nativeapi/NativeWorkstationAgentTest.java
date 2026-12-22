/** Unit tests for {@link NativeWorkstationAgent} parsing, capability gating and {@link NativeApiClient} calls. */
package com.limelight.nativeapi;

import static com.limelight.nativeapi.NativeApiFixtures.nativeHost;
import static com.limelight.nativeapi.NativeApiFixtures.ok;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.fail;

import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.Json;

import org.junit.After;
import org.junit.Test;

import java.util.ArrayList;
import java.util.List;

/** Verifies wire DTO decoding, capability gating, all five actions, and API errors. */
public class NativeWorkstationAgentTest {
    private static final String ACTIVE_STATUS_JSON = "{"
            + "\"available\":true,"
            + "\"state\":\"active\","
            + "\"active\":true,"
            + "\"paused\":false,"
            + "\"awaiting_approval\":false,"
            + "\"killed\":false,"
            + "\"control_session_id\":\"spectator-1\","
            + "\"agent_name\":\"MCP Computer Use\","
            + "\"reason\":\"Inspecting desktop layout\","
            + "\"actions_per_sec\":3,"
            + "\"max_actions_per_sec\":10,"
            + "\"panic_hotkey\":\"Ctrl+Alt+Esc\","
            + "\"panic_hotkey_registered\":true,"
            + "\"spectator_isolated\":true,"
            + "\"cooldown_remaining_ms\":0,"
            + "\"audit_tail\":["
            + "{\"timestamp_ms\":1795221890100,\"tool\":\"screen_capture\",\"outcome\":\"allowed\",\"summary\":\"1280x720 webp\"},"
            + "{\"timestamp_ms\":1795221890450,\"tool\":\"clipboard_set\",\"outcome\":\"allowed\",\"summary\":\"<redacted 18 bytes>\"}"
            + "]}";

    @After
    public void tearDown() {
        KnownCapabilities.clear();
    }

    @Test
    public void parsesStatusFixtureAndIgnoresUnknownFutureFieldsAndStates() {
        NativeWorkstationAgent.Status status =
                NativeWorkstationAgent.Status.parse(Json.parseObject(ACTIVE_STATUS_JSON));
        assertTrue(status.available);
        assertEquals(NativeWorkstationAgent.State.ACTIVE, status.state);
        assertTrue(status.active);
        assertFalse(status.paused);
        assertFalse(status.awaitingApproval);
        assertFalse(status.killed);
        assertEquals("spectator-1", status.controlSessionId);
        assertNull(status.pendingRequestId);
        assertEquals("MCP Computer Use", status.agentName);
        assertEquals("Inspecting desktop layout", status.reason);
        assertEquals(3, status.actionsPerSec);
        assertEquals(10, status.maxActionsPerSec);
        assertEquals("Ctrl+Alt+Esc", status.panicHotkey);
        assertTrue(status.panicHotkeyRegistered);
        assertTrue(status.spectatorIsolated);
        assertEquals(2, status.auditTail.size());
        assertEquals("<redacted 18 bytes>", status.auditTail.get(1).summary);
        assertTrue(status.requiresAttentionBanner());

        NativeWorkstationAgent.Status newer = NativeWorkstationAgent.Status.parse(Json.parseObject(
                "{\"available\":true,\"state\":\"supervising\",\"active\":false,\"paused\":true,"
                        + "\"awaiting_approval\":false,\"killed\":false,\"future_flag\":true}"));
        assertEquals(NativeWorkstationAgent.State.UNKNOWN, newer.state);
        assertTrue(newer.paused);
        assertTrue(newer.requiresAttentionBanner());
        assertNull(newer.controlSessionId);
        assertNull(newer.pendingRequestId);

        // pending_request_id is retained ONLY when awaiting_approval is true.
        NativeWorkstationAgent.Status awaiting = NativeWorkstationAgent.Status.parse(Json.parseObject(
                "{\"available\":true,\"state\":\"awaiting_approval\",\"active\":false,\"paused\":false,"
                        + "\"awaiting_approval\":true,\"killed\":false,\"pending_request_id\":\" req-42 \"}"));
        assertEquals("req-42", awaiting.pendingRequestId);
        assertTrue(awaiting.requiresAttentionBanner());

        NativeWorkstationAgent.Status activeWithStaleId = NativeWorkstationAgent.Status.parse(Json.parseObject(
                "{\"available\":true,\"state\":\"active\",\"active\":true,\"paused\":false,"
                        + "\"awaiting_approval\":false,\"killed\":false,\"pending_request_id\":\"req-42\"}"));
        assertNull(activeWithStaleId.pendingRequestId);
    }

    @Test
    public void hostOffersRequiresWorkstationAgentCapability() {
        ComputerDetails host = nativeHost("agent-pc", "Agent PC", true);
        assertFalse(NativeWorkstationAgent.hostOffers(host));
        assertFalse(NativeWorkstationAgent.hostUuidOffers("agent-pc"));

        String capsJson = "{\"api_version\":1,\"host\":{\"name\":\"Agent PC\",\"version\":\"8.0.0\","
                + "\"unique_id\":\"agent-pc\"},\"features\":[\"workstation_agent\"],"
                + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":true}}";
        KnownCapabilities.Read read = KnownCapabilities.begin("agent-pc");
        KnownCapabilities.finish("agent-pc", read, capsJson);

        assertTrue(NativeWorkstationAgent.hostOffers(host));
        assertTrue(NativeWorkstationAgent.hostUuidOffers("agent-pc"));
    }

    @Test
    public void clientReadsStatusDispatchesAllFiveActionsAndPropagatesErrors() throws Exception {
        List<String> calls = new ArrayList<>();
        NativeApiTransport transport = (host, op, argument) -> {
            calls.add(op + ":" + argument);
            if ("workstation.agent".equals(op)) {
                return ok(ACTIVE_STATUS_JSON);
            }
            if ("workstation.agent.action".equals(op)) {
                Json.Obj req = Json.parseObject(argument);
                String action = req.getString("action");
                if ("approve".equals(action)) {
                    String reqId = req.optString("request_id", "");
                    if ("req-stale".equals(reqId)) {
                        return "{\"error\":{\"kind\":\"api\",\"code\":\"revision_conflict\","
                                + "\"http_status\":409,\"message\":\"stale approval request_id\"}}";
                    }
                    if ("req-forbidden".equals(reqId)) {
                        return "{\"error\":{\"kind\":\"api\",\"code\":\"host_control_required\","
                                + "\"http_status\":403,\"message\":\"Turn on Host control for this device in the Rubylight console.\"}}";
                    }
                    return ok(ACTIVE_STATUS_JSON);
                }
                if ("takeover".equals(action)) {
                    return ok("{\"available\":true,\"state\":\"killed\",\"active\":false,"
                            + "\"paused\":false,\"awaiting_approval\":false,\"killed\":true,"
                            + "\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"audit_tail\":[]}");
                }
                if ("pause".equals(action)) {
                    return ok("{\"available\":true,\"state\":\"paused\",\"active\":false,"
                            + "\"paused\":true,\"awaiting_approval\":false,\"killed\":false,"
                            + "\"cooldown_remaining_ms\":4500,\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"audit_tail\":[]}");
                }
                if ("reset".equals(action)) {
                    return "{\"error\":{\"kind\":\"api\",\"code\":\"temporarily_unavailable\","
                            + "\"http_status\":503,\"message\":\"Host AI agent control is disabled.\"}}";
                }
                return ok("{\"available\":true,\"state\":\"idle\",\"active\":false,"
                        + "\"paused\":false,\"awaiting_approval\":false,\"killed\":false,"
                        + "\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"audit_tail\":[]}");
            }
            throw new AssertionError("unexpected op " + op);
        };
        ComputerDetails host = nativeHost("agent-pc", "Agent PC", true);
        NativeApiClient client = new NativeApiClient(
                transport, NativeApiFixtures.endpoint(host, "unique", NativeApiFixtures.crypto()));

        NativeWorkstationAgent.Status initial = client.workstationAgentStatus();
        assertEquals(NativeWorkstationAgent.State.ACTIVE, initial.state);

        NativeWorkstationAgent.Status paused =
                client.workstationAgentAction(NativeWorkstationAgent.Action.PAUSE);
        assertEquals(NativeWorkstationAgent.State.PAUSED, paused.state);
        assertEquals(4500L, paused.cooldownRemainingMs);

        NativeWorkstationAgent.Status killed =
                client.workstationAgentAction(NativeWorkstationAgent.Action.TAKEOVER);
        assertEquals(NativeWorkstationAgent.State.KILLED, killed.state);
        assertTrue(killed.killed);

        try {
            client.workstationAgentAction(NativeWorkstationAgent.Action.RESET);
            fail("expected 503 temporarily_unavailable");
        } catch (NativeApiException e) {
            assertEquals("temporarily_unavailable", e.getCode());
            assertEquals(503, e.getHttpStatus());
        }

        NativeWorkstationAgent.Status denied =
                client.workstationAgentAction(NativeWorkstationAgent.Action.DENY);
        assertEquals(NativeWorkstationAgent.State.IDLE, denied.state);

        NativeWorkstationAgent.Status approved =
                client.workstationAgentAction(NativeWorkstationAgent.Action.APPROVE, " req-7 ");
        assertEquals(NativeWorkstationAgent.State.ACTIVE, approved.state);
        assertNull(approved.pendingRequestId);

        try {
            client.workstationAgentAction(NativeWorkstationAgent.Action.APPROVE, "req-stale");
            fail("expected 409 revision_conflict");
        } catch (NativeApiException e) {
            assertEquals("revision_conflict", e.getCode());
            assertEquals(409, e.getHttpStatus());
        }

        try {
            client.workstationAgentAction(NativeWorkstationAgent.Action.APPROVE, "req-forbidden");
            fail("expected 403 host_control_required");
        } catch (NativeApiException e) {
            assertEquals("host_control_required", e.getCode());
            assertEquals(403, e.getHttpStatus());
        }

        // Unbound approve (null/blank request_id) fails locally before touching transport.
        for (String missing : new String[]{null, "", "   "}) {
            try {
                client.workstationAgentAction(NativeWorkstationAgent.Action.APPROVE, missing);
                fail("expected invalid argument for missing approve request_id");
            } catch (NativeApiException e) {
                assertEquals(NativeApiException.Kind.INVALID_ARGUMENT, e.getKind());
            }
        }
        try {
            client.workstationAgentAction(NativeWorkstationAgent.Action.APPROVE);
            fail("expected invalid argument for 1-arg approve without request_id");
        } catch (NativeApiException e) {
            assertEquals(NativeApiException.Kind.INVALID_ARGUMENT, e.getKind());
        }

        try {
            client.workstationAgentAction(null);
            fail("expected invalid argument for null action");
        } catch (NativeApiException e) {
            assertEquals(NativeApiException.Kind.INVALID_ARGUMENT, e.getKind());
        }

        assertEquals(8, calls.size());
        assertEquals("workstation.agent:", calls.get(0));
        assertTrue(calls.get(1).contains("\"pause\""));
        assertTrue(calls.get(2).contains("\"takeover\""));
        assertTrue(calls.get(3).contains("\"reset\""));
        assertTrue(calls.get(4).contains("\"deny\""));
        assertTrue(calls.get(5).contains("\"approve\""));
        assertTrue(calls.get(5).contains("\"request_id\":\"req-7\""));
        assertTrue(calls.get(6).contains("\"request_id\":\"req-stale\""));
        assertTrue(calls.get(7).contains("\"request_id\":\"req-forbidden\""));
    }
}
