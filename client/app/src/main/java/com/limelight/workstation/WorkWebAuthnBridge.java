/** Session-isolated WebAuthn / FIDO2 bridge for Nightjar Workstation Mode on Android. */
package com.limelight.workstation;

import android.app.Activity;
import android.content.Context;
import android.content.ContextWrapper;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;

import java.lang.ref.WeakReference;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;

/**
 * Bridges authenticated host WebAuthn ceremonies (sanitized CTAP2 bytes over the Work session's
 * {@code RWWA} v1 channel) to an injectable {@link Authenticator}. Zero silent background signing
 * is enforced: every incoming ceremony is shown as an opaque RP ID confirmation banner and the
 * platform authenticator runs only after an explicit {@link #approve()} call.
 *
 * <p>Exactly one ceremony may be active. Any user cancel, Activity pause/background, focus loss,
 * detach, handoff, connection loss, grant revocation, isolation loss, or host cancel immediately
 * cancels the platform authenticator, sends {@code RWWA::Cancel}, clears the prompt and zeroizes
 * the retained request payload. CBOR request/response bytes and credentials are never logged or
 * included in {@link #toString()}.
 */
public final class WorkWebAuthnBridge {
    /** Maximum CBOR/CTAP2 payload accepted from either side (64 KiB). */
    public static final int MAX_PAYLOAD_BYTES = 65_536;
    /** Maximum ceremony timeout accepted from the host (120 seconds). */
    public static final int MAX_TIMEOUT_MS = 120_000;
    /** Maximum UTF-8 byte length of a relying party ID. */
    public static final int MAX_RP_ID_BYTES = 255;
    /** Maximum visible PC name length in the banner. */
    public static final int MAX_PC_NAME_CHARS = 64;
    /** Default banner host label when the destination has no PC name. */
    public static final String DEFAULT_PC_NAME = "This PC";

    /** One incoming sanitized CTAP2 request awaiting user approval or authenticator execution. */
    public static final class Request {
        private final byte[] ceremonyId;
        @NonNull private final String rpId;
        private final int timeoutMs;
        private final byte[] cbor;

        public Request(@NonNull byte[] ceremonyId, @NonNull String rpId, int timeoutMs,
                       @NonNull byte[] cbor) {
            this.ceremonyId = ceremonyId.clone();
            this.rpId = rpId;
            this.timeoutMs = timeoutMs;
            this.cbor = cbor.clone();
        }

        /** Opaque 16-byte host ceremony identifier. */
        public byte[] ceremonyId() { return ceremonyId.clone(); }

        @NonNull public String rpId() { return rpId; }

        public int timeoutMs() { return timeoutMs; }

        /** Sanitized CTAP2 command byte plus CBOR parameter map. Never logged. */
        public byte[] cbor() { return cbor.clone(); }

        @Override
        public String toString() {
            return "WorkWebAuthn.Request{rpId=" + rpId + ",timeoutMs=" + timeoutMs
                    + ",payloadLen=" + cbor.length + "}";
        }
    }

    /** Injectable platform authenticator seam so JVM tests never touch hardware or credentials. */
    public interface Authenticator {
        /** Result callback; implementations invoke exactly one method for the active request. */
        interface Callback {
            /** Clean CTAP2 response bytes (status byte plus CBOR) for the host. Never logged. */
            void onResponse(@NonNull byte[] cborResponse);

            /** Authenticator unavailable, refused, or timed out; the bridge cancels the ceremony. */
            default void onError(@Nullable String reason) { }
        }

        /** Starts one approved ceremony. Must not run before explicit user approval. */
        void perform(@NonNull Request request, @NonNull Callback callback);

        /** Cancels any in-flight platform prompt immediately; safe to call when idle. */
        void cancel();
    }

    /** Observes prompt/state transitions on the calling thread for banner rendering. */
    public interface Listener {
        void onWebAuthnChanged(@NonNull WorkWebAuthnBridge bridge);
    }

    /** Visible ceremony state projected into the opaque RP ID confirmation banner. */
    public enum State {
        IDLE,
        AWAITING_APPROVAL,
        IN_FLIGHT
    }

    /** Snapshot of the single active ceremony shown in the confirmation banner. */
    public static final class Prompt {
        private final byte[] ceremonyId;
        @NonNull public final String pcName;
        @NonNull public final String rpId;
        public final int timeoutMs;
        public final boolean awaitingApproval;

        Prompt(byte[] ceremonyId, @NonNull String pcName, @NonNull String rpId, int timeoutMs,
               boolean awaitingApproval) {
            this.ceremonyId = ceremonyId.clone();
            this.pcName = pcName;
            this.rpId = rpId;
            this.timeoutMs = timeoutMs;
            this.awaitingApproval = awaitingApproval;
        }

        public byte[] ceremonyId() { return ceremonyId.clone(); }

        /** Required plain-language banner copy: {@code "<PC> is asking for a security key for <rp>"}. */
        @NonNull public String message() {
            return pcName + " is asking for a security key for " + rpId;
        }

        @NonNull public String detail() {
            return awaitingApproval
                    ? "Confirm to use a security key or passkey on this device, or cancel to refuse."
                    : "Touch your security key or complete the prompt on this device to continue.";
        }
    }

    private final WorkSessionBridge transport;
    private final Authenticator authenticator;
    private final List<Listener> listeners = new CopyOnWriteArrayList<>();
    @NonNull private String pcName = DEFAULT_PC_NAME;
    private boolean enabled;
    private State state = State.IDLE;
    @Nullable private byte[] ceremonyId;
    @Nullable private String rpId;
    private int timeoutMs;
    @Nullable private byte[] requestCbor;
    private long callbackToken;

    public WorkWebAuthnBridge(@NonNull WorkSessionBridge transport,
                              @NonNull Authenticator authenticator) {
        this(transport, authenticator, DEFAULT_PC_NAME, null);
    }

    public WorkWebAuthnBridge(@NonNull WorkSessionBridge transport,
                              @NonNull Authenticator authenticator,
                              @Nullable String pcName) {
        this(transport, authenticator, pcName, null);
    }

    public WorkWebAuthnBridge(@NonNull WorkSessionBridge transport,
                              @NonNull Authenticator authenticator,
                              @Nullable String pcName,
                              @Nullable Listener listener) {
        if (transport == null) throw new IllegalArgumentException("transport");
        if (authenticator == null) throw new IllegalArgumentException("authenticator");
        this.transport = transport;
        this.authenticator = authenticator;
        this.pcName = sanitizePcName(pcName);
        if (listener != null) listeners.add(listener);
    }

    private static String sanitizePcName(@Nullable String raw) {
        if (raw == null) return DEFAULT_PC_NAME;
        StringBuilder cleaned = new StringBuilder();
        for (int i = 0; i < raw.length() && cleaned.length() < MAX_PC_NAME_CHARS; i++) {
            char c = raw.charAt(i);
            if (!Character.isISOControl(c)) cleaned.append(c);
        }
        String trimmed = cleaned.toString().trim();
        return trimmed.isEmpty() ? DEFAULT_PC_NAME : trimmed;
    }

    public void addListener(@NonNull Listener listener) {
        if (listener != null && !listeners.contains(listener)) listeners.add(listener);
    }

    public void removeListener(@NonNull Listener listener) {
        listeners.remove(listener);
    }

    public void setListener(@Nullable Listener listener) {
        listeners.clear();
        if (listener != null) listeners.add(listener);
    }

    public void setPcName(@Nullable String pcName) {
        boolean notify;
        synchronized (this) {
            String next = sanitizePcName(pcName);
            if (next.equals(this.pcName)) return;
            this.pcName = next;
            notify = state != State.IDLE;
        }
        if (notify) notifyChanged();
    }

    /**
     * Enables or disables security-key support for the current live session. Disabling immediately
     * cancels the active ceremony, dismisses the banner and tells the host via {@code RWWA::Cancel}.
     */
    public void setEnabled(boolean enabled) {
        boolean changed = false;
        AbortEffects abort = null;
        synchronized (this) {
            if (this.enabled == enabled) return;
            this.enabled = enabled;
            if (!enabled && state != State.IDLE) {
                abort = abortActiveLocked(true, false);
                changed = true;
            }
        }
        executeAbort(abort);
        if (changed) notifyChanged();
    }

    public synchronized boolean isEnabled() {
        return enabled;
    }

    public synchronized State state() {
        return state;
    }

    public synchronized boolean isAwaitingApproval() {
        return state == State.AWAITING_APPROVAL;
    }

    public synchronized boolean isInFlight() {
        return state == State.IN_FLIGHT;
    }

    /** Returns the current visible banner snapshot, or null while idle. */
    @Nullable
    public synchronized Prompt prompt() {
        if (state == State.IDLE || ceremonyId == null || rpId == null) return null;
        return new Prompt(ceremonyId, pcName, rpId, timeoutMs, state == State.AWAITING_APPROVAL);
    }

    /**
     * Drains one message from the native Work transport. A host request only produces a visible
     * prompt; it never starts the platform authenticator without {@link #approve()}.
     */
    public void poll() {
        boolean changed = false;
        AbortEffects abort = null;
        byte[] rejectId = null;
        synchronized (this) {
            if (!enabled) return;
            WorkSessionBridge.WebAuthnMessage message = transport.pollWebAuthn();
            if (message == null) return;
            if (message.kind == WorkSessionBridge.WebAuthnMessage.Kind.CANCEL) {
                if (state != State.IDLE && ceremonyId != null
                        && Arrays.equals(ceremonyId, message.ceremonyId())) {
                    abort = abortActiveLocked(false, true);
                    changed = true;
                }
            } else {
                byte[] incomingId = message.ceremonyId();
                String incomingRp = message.rpId;
                byte[] incomingCbor = message.cbor();
                int incomingTimeout = message.timeoutMs;
                String cborRpId = (incomingCbor.length > 0 && incomingCbor.length <= MAX_PAYLOAD_BYTES)
                        ? WorkWebAuthnPlatformAuthenticator.extractCborRpId(incomingCbor)
                        : null;
                boolean rpMatches = cborRpId != null && !cborRpId.isEmpty()
                        && cborRpId.equals(incomingRp);
                if (!validCeremonyId(incomingId) || !validRpId(incomingRp) || !rpMatches
                        || incomingTimeout <= 0 || incomingTimeout > MAX_TIMEOUT_MS
                        || incomingCbor.length == 0 || incomingCbor.length > MAX_PAYLOAD_BYTES) {
                    if (validCeremonyId(incomingId)) rejectId = incomingId;
                } else if (state != State.IDLE) {
                    if (ceremonyId == null || !Arrays.equals(ceremonyId, incomingId)) {
                        rejectId = incomingId;
                    }
                } else {
                    ceremonyId = incomingId;
                    rpId = incomingRp;
                    timeoutMs = incomingTimeout;
                    requestCbor = incomingCbor;
                    callbackToken++;
                    state = State.AWAITING_APPROVAL;
                    changed = true;
                }
            }
        }
        executeAbort(abort);
        if (rejectId != null) {
            try {
                transport.cancelWebAuthn(rejectId);
            } catch (RuntimeException ignored) {
                // Best-effort refusal; the host also enforces its own timeout and busy state.
            }
        }
        if (changed) notifyChanged();
    }

    /**
     * Explicit user approval from the RP ID banner. Runs the platform authenticator only for the
     * currently prompted ceremony and only while still enabled.
     */
    public void approve() {
        Request request;
        byte[] id;
        long token;
        synchronized (this) {
            if (state != State.AWAITING_APPROVAL || !enabled || ceremonyId == null || rpId == null
                    || requestCbor == null) {
                return;
            }
            state = State.IN_FLIGHT;
            token = ++callbackToken;
            id = ceremonyId.clone();
            request = new Request(id, rpId, timeoutMs, requestCbor);
        }
        notifyChanged();
        try {
            authenticator.perform(request, new Authenticator.Callback() {
                @Override
                public void onResponse(@NonNull byte[] cborResponse) {
                    complete(token, id, cborResponse);
                }

                @Override
                public void onError(@Nullable String reason) {
                    fail(token, id);
                }
            });
        } catch (RuntimeException failure) {
            fail(token, id);
        }
    }

    private void complete(long token, byte[] id, @Nullable byte[] response) {
        boolean respond = false;
        byte[] sendId = null;
        byte[] sendResponse = null;
        AbortEffects abort = null;
        synchronized (this) {
            if (state != State.IN_FLIGHT || callbackToken != token || !enabled
                    || ceremonyId == null || !Arrays.equals(ceremonyId, id)) {
                return;
            }
            if (response == null || response.length == 0 || response.length > MAX_PAYLOAD_BYTES) {
                abort = abortActiveLocked(true, false);
            } else {
                byte[] currentId = ceremonyId.clone();
                clearActiveLocked();
                respond = true;
                sendId = currentId;
                sendResponse = response.clone();
            }
        }
        if (respond) {
            boolean sent;
            try {
                sent = transport.respondWebAuthn(sendId, sendResponse);
            } catch (RuntimeException failure) {
                sent = false;
            }
            if (!sent) {
                try {
                    transport.cancelWebAuthn(sendId);
                } catch (RuntimeException ignored) {
                    // The route or session is already gone; the prompt stays dismissed.
                }
            }
            Arrays.fill(sendResponse, (byte) 0);
            notifyChanged();
        } else {
            executeAbort(abort);
            notifyChanged();
        }
    }

    private void fail(long token, byte[] id) {
        boolean changed = false;
        AbortEffects abort = null;
        synchronized (this) {
            if (state == State.IN_FLIGHT && callbackToken == token && ceremonyId != null
                    && Arrays.equals(ceremonyId, id)) {
                abort = abortActiveLocked(true, false);
                changed = true;
            }
        }
        executeAbort(abort);
        if (changed) notifyChanged();
    }

    /** Explicit user cancellation from the RP ID banner. */
    public void cancel() {
        boolean changed = false;
        AbortEffects abort = null;
        synchronized (this) {
            if (state != State.IDLE) {
                abort = abortActiveLocked(true, false);
                changed = true;
            }
        }
        executeAbort(abort);
        if (changed) notifyChanged();
    }

    /** Activity pause/background: immediately cancels and dismisses any ceremony. */
    public void onBackground() {
        abortAll();
    }

    /** Focus loss: immediately cancels and dismisses any ceremony. */
    public void onFocusLost() {
        abortAll();
    }

    /** Detach or session teardown: cancels any outstanding ceremony. */
    public void detach() {
        boolean changed = false;
        AbortEffects abort = null;
        synchronized (this) {
            enabled = false;
            if (state != State.IDLE) {
                abort = abortActiveLocked(true, false);
                changed = true;
            }
        }
        executeAbort(abort);
        if (changed) notifyChanged();
    }

    /** Controller handoff / disconnect: immediately cancels and dismisses any ceremony. */
    public void onHandoff() {
        abortAll();
    }

    /** Connection loss: cancels any outstanding ceremony. */
    public void onConnectionLost() {
        abortAll();
    }

    /** Live {@code grant.security_key} revoked: immediately cancels and dismisses any ceremony. */
    public void onGrantRevoked() {
        abortAll();
    }

    /** Host isolation lost: immediately cancels and dismisses any ceremony. */
    public void onIsolationLost() {
        abortAll();
    }

    private void abortAll() {
        boolean changed = false;
        AbortEffects abort = null;
        synchronized (this) {
            if (state != State.IDLE) {
                abort = abortActiveLocked(true, false);
                changed = true;
            }
        }
        executeAbort(abort);
        if (changed) notifyChanged();
    }

    /** Side effects returned by {@link #abortActiveLocked} to execute outside the bridge monitor. */
    private static final class AbortEffects {
        final boolean cancelAuth;
        @Nullable final byte[] cancelId;

        AbortEffects(boolean cancelAuth, @Nullable byte[] cancelId) {
            this.cancelAuth = cancelAuth;
            this.cancelId = cancelId;
        }
    }

    /** Must be called with the bridge lock held. Mutates/zeroizes state only; no external calls. */
    private AbortEffects abortActiveLocked(boolean sendCancel, boolean hostInitiated) {
        byte[] id = ceremonyId;
        boolean inFlight = state == State.IN_FLIGHT;
        callbackToken++;
        clearActiveLocked();
        byte[] cancelId = (sendCancel && id != null && !hostInitiated) ? id : null;
        return new AbortEffects(inFlight, cancelId);
    }

    /** Executes authenticator and transport cancellation strictly outside {@code synchronized (this)}. */
    private void executeAbort(@Nullable AbortEffects effects) {
        if (effects == null) return;
        if (effects.cancelAuth) {
            try {
                authenticator.cancel();
            } catch (RuntimeException ignored) {
                // A failing platform canceller never leaves the prompt active.
            }
        }
        if (effects.cancelId != null) {
            try {
                transport.cancelWebAuthn(effects.cancelId);
            } catch (RuntimeException ignored) {
                // Best-effort cancel notification; local state is already cleared.
            }
        }
    }

    /** Must be called with the bridge lock held. Zeroizes retained request bytes. */
    private void clearActiveLocked() {
        if (requestCbor != null) {
            Arrays.fill(requestCbor, (byte) 0);
            requestCbor = null;
        }
        ceremonyId = null;
        rpId = null;
        timeoutMs = 0;
        state = State.IDLE;
    }

    private static boolean validCeremonyId(@Nullable byte[] id) {
        if (id == null || id.length != 16) return false;
        for (byte b : id) {
            if (b != 0) return true;
        }
        return false;
    }

    private static boolean validRpId(@Nullable String rpId) {
        if (rpId == null || rpId.isEmpty() || rpId.length() > MAX_RP_ID_BYTES) return false;
        for (int i = 0; i < rpId.length(); i++) {
            char c = rpId.charAt(i);
            if (Character.isISOControl(c) || Character.isWhitespace(c)
                    || c == '/' || c == '\\' || c == '\0') {
                return false;
            }
        }
        return true;
    }

    private void notifyChanged() {
        List<Listener> snapshot = new ArrayList<>(listeners);
        for (Listener listener : snapshot) {
            if (listener != null) listener.onWebAuthnChanged(this);
        }
    }

    @Override
    public String toString() {
        return "WorkWebAuthnBridge{state=" + state + ",enabled=" + enabled
                + ",rpId=" + rpId + "}";
    }

    /**
     * Real Android authenticator. Uses the platform {@code CredentialManager} FIDO2 / passkey
     * provider on Android 14+ when available (including USB-C and NFC security keys routed by the
     * platform provider) and degrades gracefully with an {@link Authenticator.Callback#onError}
     * result on older API levels, emulators without a provider, or unsupported CTAP2 payloads.
     * It never logs payloads or credentials and never signs without the user's banner approval.
     */
    public static final class AndroidAuthenticator implements Authenticator {
        @Nullable private final WeakReference<Activity> activityRef;

        public AndroidAuthenticator(@Nullable Context context) {
            Activity activity = unwrapActivity(context);
            this.activityRef = activity == null ? null : new WeakReference<>(activity);
        }

        @Nullable
        private static Activity unwrapActivity(@Nullable Context context) {
            Context current = context;
            while (current instanceof ContextWrapper) {
                if (current instanceof Activity) return (Activity) current;
                current = ((ContextWrapper) current).getBaseContext();
            }
            return null;
        }

        @Nullable
        Activity activity() {
            Activity activity = activityRef == null ? null : activityRef.get();
            if (activity == null || activity.isFinishing() || activity.isDestroyed()) return null;
            return activity;
        }

        @Override
        public void perform(@NonNull Request request, @NonNull Callback callback) {
            WorkWebAuthnPlatformAuthenticator.perform(activity(), request, callback);
        }

        @Override
        public void cancel() {
            WorkWebAuthnPlatformAuthenticator.cancel();
        }
    }
}
