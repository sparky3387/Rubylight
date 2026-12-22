/** Offline tests for the Work WebAuthn prompt/approval/abort state machine. */
package com.limelight.workstation;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.app.Activity;
import android.app.Application;
import android.content.ContextWrapper;
import android.util.Base64;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;

import org.json.JSONObject;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;

import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Map;

/** Covers explicit approval, zero silent signing, and every cancellation path. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class WorkWebAuthnBridgeTest {
    private static final byte[] CEREMONY_A = filled(16, (byte) 0x6b);
    private static final byte[] CEREMONY_B = filled(16, (byte) 0x7c);
    private static final byte[] REQUEST_CBOR = getAssertionCbor("github.com", null);
    private static final byte[] RESPONSE_CBOR = new byte[]{0x00, (byte) 0xa1, 0x02, 0x41, 0x09};

    private static byte[] getAssertionCbor(String rpId, @Nullable String clientDataJson) {
        java.io.ByteArrayOutputStream out = new java.io.ByteArrayOutputStream();
        out.write(0x02);
        java.util.LinkedHashMap<Object, Object> map = new java.util.LinkedHashMap<>();
        if (rpId != null) map.put(1, rpId);
        map.put(2, filled(32, (byte) 0x33));
        if (clientDataJson != null) {
            java.util.LinkedHashMap<Object, Object> ext = new java.util.LinkedHashMap<>();
            ext.put("clientDataJson", clientDataJson.getBytes(java.nio.charset.StandardCharsets.UTF_8));
            map.put(4, ext);
        }
        WorkWebAuthnPlatformAuthenticator.Cbor.encode(out, map);
        return out.toByteArray();
    }

    private static byte[] makeCredentialCbor(String rpId, @Nullable String clientDataJson) {
        java.io.ByteArrayOutputStream out = new java.io.ByteArrayOutputStream();
        out.write(0x01);
        java.util.LinkedHashMap<Object, Object> map = new java.util.LinkedHashMap<>();
        map.put(1, filled(32, (byte) 0x44));
        if (rpId != null) {
            java.util.LinkedHashMap<Object, Object> rp = new java.util.LinkedHashMap<>();
            rp.put("id", rpId);
            rp.put("name", rpId);
            map.put(2, rp);
        }
        java.util.LinkedHashMap<Object, Object> user = new java.util.LinkedHashMap<>();
        user.put("id", new byte[]{1, 2, 3});
        user.put("name", "alice");
        user.put("displayName", "Alice");
        map.put(3, user);
        if (clientDataJson != null) {
            java.util.LinkedHashMap<Object, Object> ext = new java.util.LinkedHashMap<>();
            ext.put("clientDataJson", clientDataJson.getBytes(java.nio.charset.StandardCharsets.UTF_8));
            map.put(6, ext);
        }
        WorkWebAuthnPlatformAuthenticator.Cbor.encode(out, map);
        return out.toByteArray();
    }

    private static byte[] filled(int length, byte value) {
        byte[] bytes = new byte[length];
        Arrays.fill(bytes, value);
        return bytes;
    }

    private static class FakeTransport extends WorkTestBridge {
        final ArrayDeque<WorkSessionBridge.WebAuthnMessage> messages = new ArrayDeque<>();
        final List<byte[]> cancelled = new ArrayList<>();
        boolean respondResult = true;
        byte[] respondedId;
        byte[] respondedCbor;

        FakeTransport() {
            connected = true;
        }

        void enqueueRequest(byte[] ceremonyId, String rpId, int timeoutMs, byte[] cbor) {
            messages.addLast(WorkSessionBridge.WebAuthnMessage.request(
                    ceremonyId, rpId, timeoutMs, cbor));
        }

        void enqueueHostCancel(byte[] ceremonyId, String reason) {
            messages.addLast(WorkSessionBridge.WebAuthnMessage.cancel(ceremonyId, reason));
        }

        @Nullable
        @Override
        public WebAuthnMessage pollWebAuthn() {
            return messages.pollFirst();
        }

        @Override
        public boolean respondWebAuthn(@NonNull byte[] ceremonyId, @NonNull byte[] cborResponse) {
            respondedId = ceremonyId.clone();
            respondedCbor = cborResponse.clone();
            return respondResult;
        }

        @Override
        public boolean cancelWebAuthn(@NonNull byte[] ceremonyId) {
            cancelled.add(ceremonyId.clone());
            return true;
        }
    }

    private static class FakeAuthenticator implements WorkWebAuthnBridge.Authenticator {
        int performCount;
        int cancelCount;
        @Nullable WorkWebAuthnBridge.Request lastRequest;
        @Nullable Callback lastCallback;

        @Override
        public void perform(@NonNull WorkWebAuthnBridge.Request request,
                            @NonNull Callback callback) {
            performCount++;
            lastRequest = request;
            lastCallback = callback;
        }

        @Override
        public void cancel() {
            cancelCount++;
        }
    }

    private static final class Fixture {
        final FakeTransport transport = new FakeTransport();
        final FakeAuthenticator authenticator = new FakeAuthenticator();
        final List<String> events = new ArrayList<>();
        final WorkWebAuthnBridge bridge = new WorkWebAuthnBridge(
                transport, authenticator, "Studio PC", ignored -> events.add("changed"));

        Fixture() {
            bridge.setEnabled(true);
        }

        void receiveRequest() {
            transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
            bridge.poll();
        }

        void approveInFlight() {
            bridge.approve();
            assertNotNull(authenticator.lastCallback);
        }
    }

    @Test
    public void incomingRequestShowsBannerAndNeverSignsBeforeExplicitApproval() {
        Fixture f = new Fixture();
        f.receiveRequest();

        WorkWebAuthnBridge.Prompt prompt = f.bridge.prompt();
        assertNotNull(prompt);
        assertEquals("Studio PC is asking for a security key for github.com", prompt.message());
        assertEquals("github.com", prompt.rpId);
        assertEquals(30_000, prompt.timeoutMs);
        assertTrue(prompt.awaitingApproval);
        assertTrue(prompt.detail().contains("Confirm to use a security key"));
        assertTrue(f.bridge.isAwaitingApproval());
        assertEquals(0, f.authenticator.performCount);
        assertTrue(f.transport.cancelled.isEmpty());
        assertFalse(f.events.isEmpty());
        assertFalse(f.bridge.toString().contains("6b6b6b"));

        // Duplicate polling of the same pending ceremony is idempotent.
        f.transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
        f.bridge.poll();
        assertTrue(f.bridge.isAwaitingApproval());
        assertEquals(0, f.authenticator.performCount);

        f.bridge.approve();
        assertEquals(1, f.authenticator.performCount);
        assertTrue(f.bridge.isInFlight());
        WorkWebAuthnBridge.Prompt inFlight = f.bridge.prompt();
        assertNotNull(inFlight);
        assertFalse(inFlight.awaitingApproval);
        assertTrue(inFlight.detail().contains("Touch your security key"));
        assertNotNull(f.authenticator.lastRequest);
        assertEquals("github.com", f.authenticator.lastRequest.rpId());
        assertEquals(30_000, f.authenticator.lastRequest.timeoutMs());
        assertArrayEquals(CEREMONY_A, f.authenticator.lastRequest.ceremonyId());
        assertArrayEquals(REQUEST_CBOR, f.authenticator.lastRequest.cbor());
        assertFalse(f.authenticator.lastRequest.toString().contains("a2"));

        assertNotNull(f.authenticator.lastCallback);
        f.authenticator.lastCallback.onResponse(RESPONSE_CBOR.clone());
        assertNull(f.bridge.prompt());
        assertEquals(WorkWebAuthnBridge.State.IDLE, f.bridge.state());
        assertArrayEquals(CEREMONY_A, f.transport.respondedId);
        assertArrayEquals(RESPONSE_CBOR, f.transport.respondedCbor);
        assertTrue(f.transport.cancelled.isEmpty());
    }

    @Test
    public void approveThenAuthenticatorErrorCancelsAndLateCallbacksAreIgnored() {
        Fixture f = new Fixture();
        f.receiveRequest();
        f.approveInFlight();
        f.authenticator.lastCallback.onResponse(new byte[0]);
        assertEquals(WorkWebAuthnBridge.State.IDLE, f.bridge.state());
        assertNull(f.bridge.prompt());
        assertEquals(1, f.transport.cancelled.size());
        assertArrayEquals(CEREMONY_A, f.transport.cancelled.get(0));
        assertNull(f.transport.respondedId);

        // Oversized response is refused as well.
        Fixture large = new Fixture();
        large.receiveRequest();
        large.approveInFlight();
        large.authenticator.lastCallback.onResponse(
                new byte[WorkWebAuthnBridge.MAX_PAYLOAD_BYTES + 1]);
        assertEquals(WorkWebAuthnBridge.State.IDLE, large.bridge.state());
        assertEquals(1, large.transport.cancelled.size());

        // Error callback cancels.
        Fixture error = new Fixture();
        error.receiveRequest();
        error.approveInFlight();
        error.authenticator.lastCallback.onError("no key");
        assertEquals(WorkWebAuthnBridge.State.IDLE, error.bridge.state());
        assertEquals(1, error.transport.cancelled.size());
    }

    @Test
    public void failedResponseSendStillClearsPromptAndRequestsCancel() {
        Fixture f = new Fixture();
        f.receiveRequest();
        f.transport.respondResult = false;
        f.approveInFlight();
        f.authenticator.lastCallback.onResponse(RESPONSE_CBOR.clone());
        assertNull(f.bridge.prompt());
        assertEquals(WorkWebAuthnBridge.State.IDLE, f.bridge.state());
        assertEquals(1, f.transport.cancelled.size());
        assertArrayEquals(CEREMONY_A, f.transport.cancelled.get(0));
    }

    @Test
    public void lateAuthenticatorCallbackAfterUserCancelIsDropped() {
        Fixture f = new Fixture();
        f.receiveRequest();
        f.approveInFlight();
        WorkWebAuthnBridge.Authenticator.Callback stale = f.authenticator.lastCallback;
        f.bridge.cancel();
        assertEquals(WorkWebAuthnBridge.State.IDLE, f.bridge.state());
        assertEquals(1, f.authenticator.cancelCount);
        assertEquals(1, f.transport.cancelled.size());
        stale.onResponse(RESPONSE_CBOR.clone());
        stale.onError("late");
        assertNull(f.transport.respondedId);
        assertEquals(WorkWebAuthnBridge.State.IDLE, f.bridge.state());
        assertEquals(1, f.transport.cancelled.size());
    }

    private interface AbortAction {
        void run(WorkWebAuthnBridge bridge);
    }

    private static void assertAbortsAwaitingAndInFlight(String label, AbortAction action) {
        // Awaiting approval: no authenticator.cancel needed, but banner clears and host cancelled.
        Fixture awaiting = new Fixture();
        awaiting.receiveRequest();
        action.run(awaiting.bridge);
        assertEquals(label, WorkWebAuthnBridge.State.IDLE, awaiting.bridge.state());
        assertNull(label, awaiting.bridge.prompt());
        assertEquals(label, 0, awaiting.authenticator.performCount);
        assertEquals(label, 1, awaiting.transport.cancelled.size());
        assertArrayEquals(label, CEREMONY_A, awaiting.transport.cancelled.get(0));

        // In flight: platform authenticator is cancelled too.
        Fixture inFlight = new Fixture();
        inFlight.receiveRequest();
        inFlight.approveInFlight();
        action.run(inFlight.bridge);
        assertEquals(label, WorkWebAuthnBridge.State.IDLE, inFlight.bridge.state());
        assertNull(label, inFlight.bridge.prompt());
        assertEquals(label, 1, inFlight.authenticator.cancelCount);
        assertEquals(label, 1, inFlight.transport.cancelled.size());
        assertArrayEquals(label, CEREMONY_A, inFlight.transport.cancelled.get(0));
    }

    @Test
    public void cancelBackgroundFocusHandoffConnectionRevocationIsolationAndDetachAbortImmediately() {
        assertAbortsAwaitingAndInFlight("user cancel", WorkWebAuthnBridge::cancel);
        assertAbortsAwaitingAndInFlight("background", WorkWebAuthnBridge::onBackground);
        assertAbortsAwaitingAndInFlight("focus lost", WorkWebAuthnBridge::onFocusLost);
        assertAbortsAwaitingAndInFlight("handoff", WorkWebAuthnBridge::onHandoff);
        assertAbortsAwaitingAndInFlight("connection lost", WorkWebAuthnBridge::onConnectionLost);
        assertAbortsAwaitingAndInFlight("grant revoked", WorkWebAuthnBridge::onGrantRevoked);
        assertAbortsAwaitingAndInFlight("isolation lost", WorkWebAuthnBridge::onIsolationLost);
        assertAbortsAwaitingAndInFlight("detach", WorkWebAuthnBridge::detach);
        assertAbortsAwaitingAndInFlight("disabled", bridge -> bridge.setEnabled(false));

        Fixture detached = new Fixture();
        detached.bridge.detach();
        assertFalse(detached.bridge.isEnabled());
        detached.transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
        detached.bridge.poll();
        assertNull(detached.bridge.prompt());
        assertEquals(0, detached.authenticator.performCount);
    }

    @Test
    public void hostCancelMatchesExactCeremonyDismissesBannerAndDoesNotEchoCancel() {
        Fixture f = new Fixture();
        f.receiveRequest();
        f.transport.enqueueHostCancel(CEREMONY_B, "timeout");
        f.bridge.poll();
        assertTrue(f.bridge.isAwaitingApproval());
        assertTrue(f.transport.cancelled.isEmpty());

        f.transport.enqueueHostCancel(CEREMONY_A, "timeout");
        f.bridge.poll();
        assertNull(f.bridge.prompt());
        assertEquals(WorkWebAuthnBridge.State.IDLE, f.bridge.state());
        assertTrue(f.transport.cancelled.isEmpty());
        assertEquals(0, f.authenticator.cancelCount);

        // Host cancel during an approved in-flight ceremony cancels the authenticator.
        Fixture inFlight = new Fixture();
        inFlight.receiveRequest();
        inFlight.approveInFlight();
        inFlight.transport.enqueueHostCancel(CEREMONY_A, "timeout");
        inFlight.bridge.poll();
        assertNull(inFlight.bridge.prompt());
        assertEquals(1, inFlight.authenticator.cancelCount);
        assertTrue(inFlight.transport.cancelled.isEmpty());
    }

    @Test
    public void invalidAndConcurrentRequestsNeverPromptOrSign() {
        Fixture f = new Fixture();
        f.bridge.setEnabled(false);
        f.transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
        f.bridge.poll();
        assertNull(f.bridge.prompt());
        assertTrue(f.transport.cancelled.isEmpty());

        Fixture invalid = new Fixture();
        invalid.transport.enqueueRequest(new byte[16], "github.com", 30_000, REQUEST_CBOR);
        invalid.transport.enqueueRequest(new byte[]{1, 2}, "github.com", 30_000, REQUEST_CBOR);
        invalid.transport.enqueueRequest(CEREMONY_A, "bad rp", 30_000, REQUEST_CBOR);
        invalid.transport.enqueueRequest(CEREMONY_A, "git/hub.com", 30_000, REQUEST_CBOR);
        invalid.transport.enqueueRequest(CEREMONY_A, "github.com", 0, REQUEST_CBOR);
        invalid.transport.enqueueRequest(CEREMONY_A, "github.com", 120_001, REQUEST_CBOR);
        invalid.transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, new byte[0]);
        invalid.transport.enqueueRequest(CEREMONY_A, "github.com", 30_000,
                new byte[WorkWebAuthnBridge.MAX_PAYLOAD_BYTES + 1]);
        for (int i = 0; i < 8; i++) invalid.bridge.poll();
        assertNull(invalid.bridge.prompt());
        assertEquals(0, invalid.authenticator.performCount);
        assertFalse(invalid.transport.cancelled.isEmpty());
        for (byte[] id : invalid.transport.cancelled) {
            assertArrayEquals(CEREMONY_A, id);
        }

        Fixture concurrent = new Fixture();
        concurrent.receiveRequest();
        concurrent.transport.enqueueRequest(CEREMONY_B, "gitlab.com", 20_000,
                getAssertionCbor("gitlab.com", null));
        concurrent.bridge.poll();
        assertNotNull(concurrent.bridge.prompt());
        assertEquals("github.com", concurrent.bridge.prompt().rpId);
        assertEquals(1, concurrent.transport.cancelled.size());
        assertArrayEquals(CEREMONY_B, concurrent.transport.cancelled.get(0));
        assertEquals(0, concurrent.authenticator.performCount);
    }

    @Test
    public void pollRejectsMissingMalformedOrMismatchedCborRpIdBeforePrompting() {
        Fixture f = new Fixture();
        // Mismatched RP ID in GetAssertion key 1.
        f.transport.enqueueRequest(CEREMONY_A, "github.com", 30_000,
                getAssertionCbor("evil.example", null));
        // Missing RP ID in GetAssertion key 1.
        f.transport.enqueueRequest(CEREMONY_A, "github.com", 30_000,
                getAssertionCbor(null, null));
        // Mismatched RP ID in MakeCredential key 2["id"].
        f.transport.enqueueRequest(CEREMONY_A, "github.com", 30_000,
                makeCredentialCbor("evil.example", null));
        // Malformed CBOR payload.
        f.transport.enqueueRequest(CEREMONY_A, "github.com", 30_000,
                new byte[]{0x02, (byte) 0xa2, 0x01});
        // Unsupported command byte.
        f.transport.enqueueRequest(CEREMONY_A, "github.com", 30_000,
                new byte[]{0x04, (byte) 0xa1, 0x01, 0x6a, 'g', 'i', 't', 'h', 'u', 'b', '.', 'c', 'o', 'm'});

        for (int i = 0; i < 5; i++) {
            f.bridge.poll();
            assertEquals(WorkWebAuthnBridge.State.IDLE, f.bridge.state());
            assertNull(f.bridge.prompt());
        }
        assertEquals(5, f.transport.cancelled.size());
        assertEquals(0, f.authenticator.performCount);

        // Matching MakeCredential key 2["id"] enters AWAITING_APPROVAL cleanly.
        f.transport.enqueueRequest(CEREMONY_B, "github.com", 30_000,
                makeCredentialCbor("github.com", null));
        f.bridge.poll();
        assertTrue(f.bridge.isAwaitingApproval());
        assertNotNull(f.bridge.prompt());
        assertEquals("github.com", f.bridge.prompt().rpId);
    }

    @Test
    public void platformAuthenticatorResolvesCborRpIdAndFailsClosedWithoutRawClientDataJson()
            throws Exception {
        byte[] getNoJson = getAssertionCbor("login.example.com", null);
        assertEquals("login.example.com", WorkWebAuthnPlatformAuthenticator.extractCborRpId(getNoJson));
        Map<Object, Object> getParams = WorkWebAuthnPlatformAuthenticator.Cbor.decodeMap(getNoJson, 1);
        assertEquals("login.example.com", WorkWebAuthnPlatformAuthenticator.resolveRpId(0x02, getParams));

        byte[] makeNoJson = makeCredentialCbor("register.example.com", null);
        assertEquals("register.example.com", WorkWebAuthnPlatformAuthenticator.extractCborRpId(makeNoJson));
        Map<Object, Object> makeParams = WorkWebAuthnPlatformAuthenticator.Cbor.decodeMap(makeNoJson, 1);
        assertEquals("register.example.com", WorkWebAuthnPlatformAuthenticator.resolveRpId(0x01, makeParams));

        // Pre-hashed clientDataHash alone MUST fail closed (never stuffed into CredentialManager "challenge").
        boolean getFailed = false;
        try {
            WorkWebAuthnPlatformAuthenticator.buildWebAuthnRequestJson(0x02, getParams, "login.example.com", 30_000);
        } catch (org.json.JSONException expected) {
            getFailed = true;
        }
        assertTrue("GetAssertion without raw clientDataJSON must fail closed", getFailed);

        boolean makeFailed = false;
        try {
            WorkWebAuthnPlatformAuthenticator.buildWebAuthnRequestJson(0x01, makeParams, "register.example.com", 30_000);
        } catch (org.json.JSONException expected) {
            makeFailed = true;
        }
        assertTrue("MakeCredential without raw clientDataJSON must fail closed", makeFailed);

        // When raw clientDataJSON IS provided, its raw challenge is used (never clientDataHash).
        String clientData = "{\"type\":\"webauthn.get\",\"challenge\":\"raw-b64url-challenge\",\"origin\":\"https://login.example.com\"}";
        byte[] getWithJson = getAssertionCbor("login.example.com", clientData);
        Map<Object, Object> getWithJsonParams = WorkWebAuthnPlatformAuthenticator.Cbor.decodeMap(getWithJson, 1);
        JSONObject getReq = new JSONObject(WorkWebAuthnPlatformAuthenticator.buildWebAuthnRequestJson(
                0x02, getWithJsonParams, "login.example.com", 30_000));
        assertEquals("login.example.com", getReq.getString("rpId"));
        assertEquals("raw-b64url-challenge", getReq.getString("challenge"));

        String createData = "{\"type\":\"webauthn.create\",\"challenge\":\"create-raw-challenge\",\"origin\":\"https://register.example.com\"}";
        byte[] makeWithJson = makeCredentialCbor("register.example.com", createData);
        Map<Object, Object> makeWithJsonParams = WorkWebAuthnPlatformAuthenticator.Cbor.decodeMap(makeWithJson, 1);
        JSONObject makeReq = new JSONObject(WorkWebAuthnPlatformAuthenticator.buildWebAuthnRequestJson(
                0x01, makeWithJsonParams, "register.example.com", 30_000));
        assertEquals("register.example.com", makeReq.getJSONObject("rp").getString("id"));
        assertEquals("create-raw-challenge", makeReq.getString("challenge"));
    }

    @Test
    public void cancelAbortAndSetPcNameInvokeExternalCallbacksOutsideBridgeMonitor() {
        final WorkWebAuthnBridge[] holder = new WorkWebAuthnBridge[1];
        final List<String> lockViolations = new ArrayList<>();
        FakeTransport transport = new FakeTransport() {
            @Override
            public boolean cancelWebAuthn(@NonNull byte[] ceremonyId) {
                if (holder[0] != null && Thread.holdsLock(holder[0])) {
                    lockViolations.add("cancelWebAuthn held bridge monitor");
                }
                return super.cancelWebAuthn(ceremonyId);
            }
        };
        FakeAuthenticator auth = new FakeAuthenticator() {
            @Override
            public void cancel() {
                if (holder[0] != null && Thread.holdsLock(holder[0])) {
                    lockViolations.add("authenticator.cancel held bridge monitor");
                }
                super.cancel();
            }
        };
        WorkWebAuthnBridge bridge = new WorkWebAuthnBridge(transport, auth, "Studio PC", b -> {
            if (Thread.holdsLock(b)) {
                lockViolations.add("listener.onWebAuthnChanged held bridge monitor");
            }
        });
        holder[0] = bridge;
        bridge.setEnabled(true);

        // setPcName while active must notify outside synchronized(this).
        transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
        bridge.poll();
        bridge.setPcName("Workstation 2");
        assertEquals("Workstation 2 is asking for a security key for github.com",
                bridge.prompt().message());

        // cancel() while IN_FLIGHT must call authenticator.cancel(), transport.cancelWebAuthn(), and listener outside lock.
        bridge.approve();
        bridge.cancel();
        assertEquals(1, auth.cancelCount);

        // Host cancel in poll() while IN_FLIGHT must call authenticator.cancel() and listener outside lock.
        transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
        bridge.poll();
        bridge.approve();
        transport.enqueueHostCancel(CEREMONY_A, "host");
        bridge.poll();
        assertEquals(2, auth.cancelCount);

        // Invalid response in complete() and error in fail() must also abort outside lock.
        transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
        bridge.poll();
        bridge.approve();
        auth.lastCallback.onResponse(new byte[0]);

        transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
        bridge.poll();
        bridge.approve();
        auth.lastCallback.onError("boom");

        // setEnabled(false) and detach() while IN_FLIGHT must abort outside lock.
        transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
        bridge.poll();
        bridge.approve();
        bridge.setEnabled(false);

        bridge.setEnabled(true);
        transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
        bridge.poll();
        bridge.approve();
        bridge.detach();

        assertTrue("Expected zero lock violations, got: " + lockViolations, lockViolations.isEmpty());
    }

    @Test
    public void androidAuthenticatorDegradesGracefullyWithoutPlatformContext() {
        FakeTransport transport = new FakeTransport();
        WorkWebAuthnBridge bridge = new WorkWebAuthnBridge(
                transport, new WorkWebAuthnBridge.AndroidAuthenticator(null), "Studio PC");
        bridge.setEnabled(true);
        transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
        bridge.poll();
        assertTrue(bridge.isAwaitingApproval());
        bridge.approve();
        assertEquals(WorkWebAuthnBridge.State.IDLE, bridge.state());
        assertNull(bridge.prompt());
        assertEquals(1, transport.cancelled.size());
        assertArrayEquals(CEREMONY_A, transport.cancelled.get(0));
    }

    @Test
    public void pcNameIsSanitizedForBannerCopy() {
        FakeTransport fallbackTransport = new FakeTransport();
        WorkWebAuthnBridge fallback = new WorkWebAuthnBridge(
                fallbackTransport, new FakeAuthenticator(), " \n\t ");
        fallback.setEnabled(true);
        fallbackTransport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
        fallback.poll();
        assertNotNull(fallback.prompt());
        assertEquals("This PC is asking for a security key for github.com",
                fallback.prompt().message());

        FakeTransport transport = new FakeTransport();
        WorkWebAuthnBridge sanitized = new WorkWebAuthnBridge(
                transport, new FakeAuthenticator(), "\u0001Studio\r\nPC\u0002");
        sanitized.setEnabled(true);
        transport.enqueueRequest(CEREMONY_A, "github.com", 30_000, REQUEST_CBOR);
        sanitized.poll();
        assertNotNull(sanitized.prompt());
        assertEquals("StudioPC is asking for a security key for github.com",
                fallbackOrSanitizedMessage(sanitized));
    }

    private static String fallbackOrSanitizedMessage(WorkWebAuthnBridge bridge) {
        WorkWebAuthnBridge.Prompt p = bridge.prompt();
        assertNotNull(p);
        return p.message();
    }

    @Test
    public void buildCtap2ResponseStoresRawAuthDataWithoutClientDataHashConcatenation()
            throws Exception {
        byte[] credId = new byte[]{0x11, 0x22, 0x33, 0x44};
        byte[] rawAuthData = filled(37, (byte) 0x5A);
        byte[] signature = filled(64, (byte) 0x7E);
        byte[] clientDataJson = "{\"type\":\"webauthn.get\",\"challenge\":\"abc\"}"
                .getBytes(java.nio.charset.StandardCharsets.UTF_8);

        JSONObject inner = new JSONObject();
        inner.put("authenticatorData", Base64.encodeToString(
                rawAuthData, Base64.URL_SAFE | Base64.NO_WRAP | Base64.NO_PADDING));
        inner.put("clientDataJSON", Base64.encodeToString(
                clientDataJson, Base64.URL_SAFE | Base64.NO_WRAP | Base64.NO_PADDING));
        inner.put("signature", Base64.encodeToString(
                signature, Base64.URL_SAFE | Base64.NO_WRAP | Base64.NO_PADDING));
        JSONObject outer = new JSONObject();
        outer.put("rawId", Base64.encodeToString(
                credId, Base64.URL_SAFE | Base64.NO_WRAP | Base64.NO_PADDING));
        outer.put("response", inner);

        byte[] ctap2 = WorkWebAuthnPlatformAuthenticator.buildCtap2Response(0x02, outer.toString());
        assertEquals(0x00, ctap2[0] & 0xFF);
        Map<Object, Object> map = WorkWebAuthnPlatformAuthenticator.Cbor.decodeMap(ctap2, 1);
        Object authDataObj = map.get(2L);
        assertTrue("CTAP2 key 2 must be byte[] authData", authDataObj instanceof byte[]);
        assertArrayEquals(
                "CTAP2 key 2 must be exact raw authData without appended sha256(clientDataJSON)",
                rawAuthData, (byte[]) authDataObj);
        assertArrayEquals(signature, (byte[]) map.get(3L));
    }

    @Test
    public void androidAuthenticatorRetainsWeakActivityReferenceNotApplicationContext() {
        WorkWebAuthnBridge.AndroidAuthenticator appOnly =
                new WorkWebAuthnBridge.AndroidAuthenticator(RuntimeEnvironment.getApplication());
        assertNull("ApplicationContext must not be retained for CredentialManager UI",
                appOnly.activity());

        try (ActivityController<Activity> controller =
                     Robolectric.buildActivity(Activity.class).setup()) {
            Activity activity = controller.get();
            WorkWebAuthnBridge.AndroidAuthenticator direct =
                    new WorkWebAuthnBridge.AndroidAuthenticator(activity);
            assertEquals(activity, direct.activity());

            WorkWebAuthnBridge.AndroidAuthenticator wrapped =
                    new WorkWebAuthnBridge.AndroidAuthenticator(new ContextWrapper(activity));
            assertEquals(activity, wrapped.activity());

            activity.finish();
            assertNull("Finishing activity must not be returned", direct.activity());
        }
    }

    @Test
    public void cborReaderHandlesMajorType7FloatsAndSimpleValuesWithoutCorruptingMap() throws Exception {
        // Map with 5 entries:
        // 1 -> float16 (0xF9 3C 00 = 1.0)
        // 2 -> float32 (0xFA 3F 80 00 00 = 1.0f)
        // 3 -> negative float64 (0xFB BF F0 00 00 00 00 00 00 = -1.0d; sign bit set!)
        // 4 -> simple(32) (0xF8 20)
        // 5 -> "ok" (text string verifying reader alignment remained exact)
        byte[] payload = new byte[]{
                (byte) 0xA5,
                0x01, (byte) 0xF9, 0x3C, 0x00,
                0x02, (byte) 0xFA, 0x3F, (byte) 0x80, 0x00, 0x00,
                0x03, (byte) 0xFB, (byte) 0xBF, (byte) 0xF0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x04, (byte) 0xF8, 0x20,
                0x05, 0x62, 'o', 'k'
        };
        Map<Object, Object> decoded = WorkWebAuthnPlatformAuthenticator.Cbor.decodeMap(payload, 0);
        assertEquals(5, decoded.size());
        assertEquals("ok", decoded.get(5L));
    }
}
