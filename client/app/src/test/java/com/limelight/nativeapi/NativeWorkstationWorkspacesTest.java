/** Paired Work catalog transport and capability regression tests. */
package com.limelight.nativeapi;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.fail;

import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.Json;

import org.json.JSONObject;
import org.junit.Test;

/** Paired Work controller workspace sync transport and v1 capability-gate tests. */
public class NativeWorkstationWorkspacesTest {
    private final NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();

    private NativeApiClient client() {
        ComputerDetails host = NativeApiFixtures.nativeHost("pc", "PC", true);
        return new NativeApiClient(transport, NativeApiFixtures.endpoint(host, "unique", NativeApiFixtures.crypto()));
    }

    @Test
    public void pairedV1ViewNeedsTheCurrentListingAndLiveViewPermission() {
        assertTrue(NativeCapabilities.parse(Json.parseObject(
                "{\"api_version\":1,\"features\":[\"workstation.workspaces.v1\"],"
                        + "\"permissions\":{\"list\":true,\"view\":true}}"))
                .offersWorkstationWorkspaces());
        assertFalse(NativeCapabilities.parse(Json.parseObject(
                "{\"api_version\":1,\"features\":[\"library\",\"workstation.workspaces.v1\"],"
                        + "\"permissions\":{\"list\":true,\"view\":false,\"launch\":true,\"host_control\":true}}"))
                .offersWorkstationWorkspaces());
        assertFalse(NativeCapabilities.parse(Json.parseObject(
                "{\"api_version\":1,\"features\":[\"library\"],"
                        + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":true}}"))
                .offersWorkstationWorkspaces());
    }

    @Test
    public void aListRequestCarriesTheAttachmentOnlyInTheBoundedBody() throws Exception {
        transport.reply("pc", "workstation.workspaces", NativeApiFixtures.ok(
                "{\"generation\":2,\"request_id\":3,\"revision\":4,\"extra\":true,"
                        + "\"entries\":[{\"id\":9,\"workspace\":{\"name\":\"Office\","
                        + "\"template\":\"office\",\"applications\":[]},\"layout\":null}]}"));
        NativeWorkstationWorkspaces.Request request =
                NativeWorkstationWorkspaces.Request.list("opaque-private-id", 2, 3);
        assertFalse(request.toString().contains("opaque-private-id"));
        NativeWorkstationWorkspaces.Response response = client().workstationWorkspaces(request);
        assertEquals(2, response.generation);
        assertEquals(3, response.requestId);
        assertEquals(4, response.revision);
        assertEquals(1, response.entries.size());
        assertEquals(9, response.entries.get(0).id);
        assertEquals("Office", response.entries.get(0).workspace.getString("name"));
        assertNull(response.entries.get(0).layout);

        assertEquals("pc|workstation.workspaces", transport.calls.get(0));
        JSONObject sent = new JSONObject(transport.arguments.get(0));
        assertEquals("opaque-private-id", sent.getString("attachment"));
        assertEquals(2, sent.getLong("generation"));
        assertEquals(3, sent.getLong("request_id"));
        assertEquals("list", sent.getJSONObject("operation").getString("op"));
        assertTrue(transport.arguments.get(0).getBytes(java.nio.charset.StandardCharsets.UTF_8).length
                <= NativeWorkstationWorkspaces.MAX_REQUEST_BYTES);
    }

    @Test
    public void unsignedIdsRoundTripExactlyAndOversizedIdsFail() throws Exception {
        String max = "18446744073709551615";
        String workspace = "{\"name\":\"Desk\",\"template\":\"office\",\"applications\":[{\"id\":"
                + max + ",\"reopen\":9223372036854775808}]}";
        String layout = "{\"displays\":[{\"id\":" + max + ",\"x\":-640}]}";
        transport.reply("pc", "workstation.workspaces",
                "{\"ok\":{\"generation\":1,\"request_id\":2,\"revision\":" + max
                        + ",\"entries\":[{\"id\":" + max + ",\"workspace\":" + workspace
                        + ",\"layout\":" + layout + "}]}}");
        NativeWorkstationWorkspaces.Response response = client().workstationWorkspaces(
                NativeWorkstationWorkspaces.Request.list("opaque", 1, 2));
        NativeWorkstationWorkspaces.Entry entry = response.entries.get(0);
        assertEquals(-1L, entry.id);
        Json.Obj operation = NativeWorkstationWorkspaces.Request.save("opaque", 1, 3,
                response.revision, entry.id, entry.workspace.toString(), entry.layout.toString())
                .toJson().getObject("operation");
        assertEquals(workspace, operation.getObject("workspace").toString());
        assertEquals(layout, operation.getObject("layout").toString());
        assertTrue(operation.toString().contains("\"expected_revision\":" + max));
        assertTrue(operation.toString().contains("\"id\":" + max));
        for (String invalid : new String[] {"18446744073709551616", "-1", "1.5", "\"3\""}) {
            try {
                Json.parseObjectWithUnsignedLongs("{\"id\":" + invalid + "}").getUnsignedLong("id");
                fail();
            } catch (Json.SyntaxException expected) {
                // Never round or truncate an opaque identifier.
            }
        }
    }

    @Test
    public void aStaleRequestKeepsItsStructuredHostErrorAndOverLimitSendsNothing() throws Exception {
        transport.reply("pc", "workstation.workspaces",
                "{\"error\":{\"kind\":\"api\",\"message\":\"The attachment is stale.\","
                        + "\"http_status\":409,\"code\":\"revision_conflict\"}}");
        try {
            client().workstationWorkspaces(NativeWorkstationWorkspaces.Request.list("id", 2, 4));
            fail();
        } catch (NativeApiException e) {
            assertEquals(NativeApiException.Kind.API, e.getKind());
            assertEquals(409, e.getHttpStatus());
            assertEquals("revision_conflict", e.getCode());
            assertEquals("The attachment is stale.", e.getMessage());
        }
        assertEquals(1, transport.calls.size());

        StringBuilder tooLong = new StringBuilder();
        for (int i = 0; i <= NativeWorkstationWorkspaces.MAX_REQUEST_BYTES; i++) {
            tooLong.append('a');
        }
        try {
            client().workstationWorkspaces(
                    NativeWorkstationWorkspaces.Request.list(tooLong.toString(), 2, 5));
            fail();
        } catch (NativeApiException e) {
            assertEquals(NativeApiException.Kind.INVALID_ARGUMENT, e.getKind());
            assertFalse(e.getMessage().contains("aaaa"));
        }
        assertEquals(1, transport.calls.size());
    }
}
