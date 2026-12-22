package com.limelight.nativeapi;

import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.http.LimelightCryptoProvider;
import com.limelight.nvstream.http.PairingManager;
import com.limelight.nvstream.http.TestHosts;

import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.security.KeyFactory;
import java.security.KeyPair;
import java.security.PrivateKey;
import java.security.cert.CertificateEncodingException;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import java.security.spec.PKCS8EncodedKeySpec;
import java.util.ArrayList;
import java.util.Base64;
import java.util.Collections;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/** Hosts, a client identity and a scripted transport for the native API tests. */
public final class NativeApiFixtures {
    private NativeApiFixtures() {
    }

    private static final String RUBYLIGHT_PAIRED = "<RustHostVersion>3.0.0</RustHostVersion><PairStatus>1</PairStatus>";

    public static final HostCapabilities NATIVE_CAPS =
            TestHosts.caps("<root status_code=\"200\">" + RUBYLIGHT_PAIRED
                    + "<NativeApiVersion>1</NativeApiVersion></root>");

    /** A static RSA-2048 identity loaded from {@code client/protocol/client/tests/fixtures/tls}. */
    public static final class TlsIdentity {
        public final KeyPair keys;
        public final X509Certificate certificate;

        TlsIdentity(KeyPair keys, X509Certificate certificate) {
            this.keys = keys;
            this.certificate = certificate;
        }
    }

    private static TlsIdentity hostIdentity;
    private static TlsIdentity clientIdentity;
    private static TlsIdentity otherIdentity;

    /** Shared static host TLS identity ({@code host.pem}/{@code host.key}). */
    public static synchronized TlsIdentity hostIdentity() {
        if (hostIdentity == null) {
            hostIdentity = loadTlsIdentity("host");
        }
        return hostIdentity;
    }

    /** Shared static client TLS identity ({@code client.pem}/{@code client.key}). */
    public static synchronized TlsIdentity clientIdentity() {
        if (clientIdentity == null) {
            clientIdentity = loadTlsIdentity("client");
        }
        return clientIdentity;
    }

    /** Shared static secondary TLS identity ({@code other.pem}/{@code other.key}). */
    public static synchronized TlsIdentity otherIdentity() {
        if (otherIdentity == null) {
            otherIdentity = loadTlsIdentity("other");
        }
        return otherIdentity;
    }

    private static TlsIdentity loadTlsIdentity(String name) {
        String certResource = "/" + name + ".pem";
        String keyResource = "/" + name + ".key";
        try (InputStream certIn = NativeApiFixtures.class.getResourceAsStream(certResource);
             InputStream keyIn = NativeApiFixtures.class.getResourceAsStream(keyResource)) {
            if (certIn == null) {
                throw new IllegalStateException("Missing static TLS test fixture resource " + certResource);
            }
            if (keyIn == null) {
                throw new IllegalStateException("Missing static TLS test fixture resource " + keyResource);
            }
            X509Certificate cert = (X509Certificate) CertificateFactory.getInstance("X.509")
                    .generateCertificate(certIn);
            String keyPem = new String(keyIn.readAllBytes(), StandardCharsets.US_ASCII)
                    .replace("-----BEGIN PRIVATE KEY-----", "")
                    .replace("-----END PRIVATE KEY-----", "")
                    .replaceAll("\\s+", "");
            byte[] pkcs8 = Base64.getDecoder().decode(keyPem);
            PrivateKey privateKey = KeyFactory.getInstance("RSA")
                    .generatePrivate(new PKCS8EncodedKeySpec(pkcs8));
            return new TlsIdentity(new KeyPair(cert.getPublicKey(), privateKey), cert);
        } catch (IOException e) {
            throw new IllegalStateException("Failed to read static TLS test fixture " + name, e);
        } catch (Exception e) {
            throw new IllegalStateException("Failed to parse static TLS test fixture " + name, e);
        }
    }

    /** One static client RSA identity for the whole test run; distinct from {@link #hostIdentity()}. */
    public static X509Certificate certificate() {
        return clientIdentity().certificate;
    }

    public static LimelightCryptoProvider crypto() {
        TlsIdentity identity = clientIdentity();
        X509Certificate cert = identity.certificate;
        PrivateKey key = identity.keys.getPrivate();
        return new LimelightCryptoProvider() {
            @Override public X509Certificate getClientCertificate() { return cert; }
            @Override public PrivateKey getClientPrivateKey() { return key; }
            @Override public byte[] getPemEncodedClientCertificate() { return new byte[0]; }
            @Override public String encodeBase64String(byte[] data) { return ""; }
        };
    }

    /**
     * Pure-JVM {@link HostEndpoint} fixture matching {@link HostEndpoint#of} without calling
     * {@code android.util.Base64}, so native API unit tests run without Robolectric.
     */
    public static HostEndpoint endpoint(ComputerDetails host, String uniqueId, LimelightCryptoProvider crypto) {
        if (host == null || host.activeAddress == null || host.serverCert == null || crypto == null) {
            return null;
        }
        X509Certificate clientCert = crypto.getClientCertificate();
        PrivateKey clientKey = crypto.getClientPrivateKey();
        if (clientCert == null || clientKey == null) {
            return null;
        }
        try {
            String base64 = Base64.getEncoder().encodeToString(host.serverCert.getEncoded());
            StringBuilder pem = new StringBuilder("-----BEGIN CERTIFICATE-----\n");
            for (int i = 0; i < base64.length(); i += 64) {
                pem.append(base64, i, Math.min(i + 64, base64.length())).append('\n');
            }
            pem.append("-----END CERTIFICATE-----\n");
            return new HostEndpoint(host.uuid, host.activeAddress.address, host.activeAddress.port,
                    Math.max(host.httpsPort, 0), pem.toString(), uniqueId,
                    clientCert.getEncoded(), clientKey.getEncoded());
        } catch (CertificateEncodingException e) {
            return null;
        }
    }

    public static ComputerDetails host(String uuid, String name, HostCapabilities caps, boolean online) {
        ComputerDetails details = new ComputerDetails();
        details.uuid = uuid;
        details.name = name;
        details.caps = caps;
        details.state = online ? ComputerDetails.State.ONLINE : ComputerDetails.State.OFFLINE;
        details.pairState = PairingManager.PairState.PAIRED;
        details.activeAddress = new ComputerDetails.AddressTuple("10.0.0." + Math.abs(uuid.hashCode() % 200 + 1), 47989);
        details.httpsPort = 47984;
        details.serverCert = certificate();
        return details;
    }

    public static ComputerDetails nativeHost(String uuid, String name, boolean online) {
        return host(uuid, name, NATIVE_CAPS, online);
    }

    public static ComputerDetails classicHost(String uuid, String name) {
        return host(uuid, name, TestHosts.fixture("sunshine-serverinfo.xml"), true);
    }

    public static String game(String installId, int appId, String title, String gameId, boolean running) {
        return "{\"install_id\":\"" + installId + "\",\"app_id\":" + appId + ",\"title\":\"" + title + "\","
                + "\"game_id\":" + (gameId == null ? "null" : "\"" + gameId + "\"") + ","
                + "\"store\":{\"source\":\"steam\",\"id\":\"1\",\"name\":\"Steam\"},\"installed\":true,"
                + "\"running\":" + running + ",\"artwork\":{\"cover\":\"/api/native/v1/cover/" + installId
                + "\",\"version\":\"v1\"}}";
    }

    public static String library(String revision, String... games) {
        return "{\"revision\":\"" + revision + "\",\"games\":[" + String.join(",", games) + "]}";
    }

    public static String session(String state, String owner, String appJson, String actionsJson) {
        return "{\"revision\":7,\"state\":\"" + state + "\",\"owner\":\"" + owner + "\",\"app\":" + appJson
                + ",\"game_running\":true,\"since_unix_ms\":1000,\"actions\":" + actionsJson + "}";
    }

    public static final String IDLE = session("idle", "none", "null", "[]");

    public static String ok(String json) {
        return "{\"ok\":" + json + "}";
    }

    /** A host's {@code /wake} answer with these adapters and no broadcasts, as tests in other packages store it. */
    public static NativeWake wake(String... macs) {
        StringBuilder targets = new StringBuilder();
        for (String mac : macs) {
            targets.append(targets.length() == 0 ? "" : ",").append("{\"mac\":\"").append(mac)
                    .append("\",\"broadcasts\":[]}");
        }
        return NativeWake.parse(com.limelight.nvstream.jni.Json.parseObject(
                "{\"revision\":1,\"targets\":[" + targets + "]}"));
    }

    /**
     * A host's {@code /audio} answer during a stream: night mode on, headphone surround off; {@code surround} null
     * leaves headphone surround out, as a host on a build without it would.
     */
    public static String audioJson(boolean night, Boolean surround) {
        String settings = "{\"id\":\"audio.night_mode\",\"group\":\"sound\",\"kind\":\"toggle\","
                + "\"state\":\"configurable\",\"value\":" + night + "}";
        if (surround != null) {
            settings += ",{\"id\":\"audio.headphone_surround\",\"group\":\"sound\",\"kind\":\"toggle\","
                    + "\"state\":\"configurable\",\"value\":" + surround + "}";
        }
        return "{\"revision\":3,\"settings\":[" + settings + "]}";
    }

    /** The host's {@code /audio} answer without a stream: nothing to change yet. */
    public static final String AUDIO_WITHOUT_STREAM = "{\"revision\":0,\"settings\":["
            + "{\"id\":\"audio.night_mode\",\"group\":\"sound\",\"kind\":\"toggle\",\"state\":\"temporarily_unavailable\","
            + "\"reason\":\"no_session\",\"message\":\"Start a stream first.\"},"
            + "{\"id\":\"audio.headphone_surround\",\"group\":\"sound\",\"kind\":\"toggle\",\"state\":\"temporarily_unavailable\","
            + "\"reason\":\"no_session\",\"message\":\"Start a stream first.\"}]}";

    /** One of those answers parsed, as tests in other packages hand it to the stream menu. */
    public static NativeAudio audio(String json) {
        return NativeAudio.parse(com.limelight.nvstream.jni.Json.parseObject(json));
    }

    public static String error(String kind, String message) {
        return "{\"error\":{\"kind\":\"" + kind + "\",\"message\":\"" + message + "\"}}";
    }

    /** Answers by host and operation, and remembers every call. */
    public static final class FakeTransport implements NativeApiTransport {
        public final Map<String, String> replies = new HashMap<>();
        public final List<String> calls = Collections.synchronizedList(new ArrayList<>());
        public final List<String> arguments = Collections.synchronizedList(new ArrayList<>());

        public void reply(String hostUuid, String op, String envelope) {
            replies.put(hostUuid + "|" + op, envelope);
        }

        public void unreachable(String hostUuid) {
            replies.put(hostUuid + "|*", error("network", "connection refused"));
        }

        @Override
        public String request(HostEndpoint host, String op, String argument) throws NativeApiException {
            calls.add(host.hostUuid + "|" + op);
            arguments.add(argument);
            String reply = replies.get(host.hostUuid + "|" + op);
            if (reply == null) {
                reply = replies.get(host.hostUuid + "|*");
            }
            if (reply == null) {
                throw new NativeApiException(NativeApiException.Kind.UNAVAILABLE, "no scripted reply for " + op);
            }
            return reply;
        }
    }
}
