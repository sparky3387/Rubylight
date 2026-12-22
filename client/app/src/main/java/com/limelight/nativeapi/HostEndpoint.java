package com.limelight.nativeapi;

import android.util.Base64;

import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.LimelightCryptoProvider;

import java.lang.ref.WeakReference;
import java.security.PrivateKey;
import java.security.cert.CertificateEncodingException;
import java.security.cert.X509Certificate;

/** What the Rust client needs to reach one paired host: where it is, who it is, and who we are. */
public final class HostEndpoint {
    private static final int SERVER_PEM_CACHE_SIZE = 16;

    private static final class CachedBytes {
        final WeakReference<Object> owner;
        final byte[] bytes;

        CachedBytes(Object owner, byte[] bytes) {
            this.owner = new WeakReference<>(owner);
            this.bytes = bytes;
        }
    }

    private static final class CachedPem {
        final WeakReference<X509Certificate> cert;
        final String pem;

        CachedPem(X509Certificate cert, String pem) {
            this.cert = new WeakReference<>(cert);
            this.pem = pem;
        }
    }

    private static volatile CachedBytes cachedClientCert;
    private static volatile CachedBytes cachedClientKey;
    private static final Object SERVER_PEM_LOCK = new Object();
    private static final CachedPem[] SERVER_PEM_CACHE = new CachedPem[SERVER_PEM_CACHE_SIZE];
    private static int serverPemCursor;
    public final String hostUuid;
    public final String address;
    public final int httpPort;
    /** 0 when unknown; the client then asks the host's serverinfo. */
    public final int httpsPort;
    public final String serverCertificatePem;
    public final String uniqueId;
    public final byte[] clientCertificateDer;
    public final byte[] clientPrivateKeyPkcs8;

    public HostEndpoint(String hostUuid, String address, int httpPort, int httpsPort,
                        String serverCertificatePem, String uniqueId,
                        byte[] clientCertificateDer, byte[] clientPrivateKeyPkcs8) {
        this.hostUuid = hostUuid;
        this.address = address;
        this.httpPort = httpPort;
        this.httpsPort = httpsPort;
        this.serverCertificatePem = serverCertificatePem;
        this.uniqueId = uniqueId;
        this.clientCertificateDer = clientCertificateDer;
        this.clientPrivateKeyPkcs8 = clientPrivateKeyPkcs8;
    }

    /** The endpoint of a host we are connected to, or null when it has no address or pinned certificate. */
    public static HostEndpoint of(ComputerDetails computer, String uniqueId, LimelightCryptoProvider crypto) {
        return of(computer.uuid, computer.activeAddress, computer.httpsPort, computer.serverCert, uniqueId, crypto);
    }

    /** The endpoint of a host at the address, or null when the address or the pinned certificate is missing. */
    public static HostEndpoint of(String hostUuid, ComputerDetails.AddressTuple address, int httpsPort,
                                  X509Certificate serverCert, String uniqueId, LimelightCryptoProvider crypto) {
        if (address == null || serverCert == null || crypto == null) {
            return null;
        }
        X509Certificate clientCert = crypto.getClientCertificate();
        PrivateKey clientKey = crypto.getClientPrivateKey();
        if (clientCert == null || clientKey == null) {
            return null;
        }
        try {
            return new HostEndpoint(hostUuid, address.address, address.port, Math.max(httpsPort, 0),
                    cachedPem(serverCert), uniqueId, cachedClientCertDer(clientCert),
                    cachedClientKeyDer(clientKey));
        } catch (CertificateEncodingException e) {
            return null;
        }
    }

    private static byte[] cachedClientCertDer(X509Certificate clientCert) throws CertificateEncodingException {
        CachedBytes cached = cachedClientCert;
        if (cached != null && cached.owner.get() == clientCert) {
            return cached.bytes;
        }
        byte[] encoded = clientCert.getEncoded();
        cachedClientCert = new CachedBytes(clientCert, encoded);
        return encoded;
    }

    private static byte[] cachedClientKeyDer(PrivateKey clientKey) {
        CachedBytes cached = cachedClientKey;
        if (cached != null && cached.owner.get() == clientKey) {
            return cached.bytes;
        }
        byte[] encoded = clientKey.getEncoded();
        cachedClientKey = new CachedBytes(clientKey, encoded);
        return encoded;
    }

    private static String cachedPem(X509Certificate certificate) throws CertificateEncodingException {
        synchronized (SERVER_PEM_LOCK) {
            int free = -1;
            for (int i = 0; i < SERVER_PEM_CACHE.length; i++) {
                CachedPem entry = SERVER_PEM_CACHE[i];
                if (entry == null) {
                    if (free < 0) free = i;
                    continue;
                }
                X509Certificate cached = entry.cert.get();
                if (cached == certificate) {
                    return entry.pem;
                }
                if (cached == null && free < 0) {
                    free = i;
                }
            }
            String encoded = pem(certificate);
            int slot = free >= 0 ? free : serverPemCursor;
            if (free < 0) {
                serverPemCursor = (serverPemCursor + 1) % SERVER_PEM_CACHE.length;
            }
            SERVER_PEM_CACHE[slot] = new CachedPem(certificate, encoded);
            return encoded;
        }
    }

    static String pem(X509Certificate certificate) throws CertificateEncodingException {
        String base64 = Base64.encodeToString(certificate.getEncoded(), Base64.NO_WRAP);
        StringBuilder pem = new StringBuilder("-----BEGIN CERTIFICATE-----\n");
        for (int i = 0; i < base64.length(); i += 64) {
            pem.append(base64, i, Math.min(i + 64, base64.length())).append('\n');
        }
        return pem.append("-----END CERTIFICATE-----\n").toString();
    }

    /** True when another endpoint points at the same host address, ports, and pinned certificate. */
    public boolean sameAddress(HostEndpoint other) {
        return other != null
                && java.util.Objects.equals(hostUuid, other.hostUuid)
                && java.util.Objects.equals(address, other.address)
                && httpPort == other.httpPort
                && httpsPort == other.httpsPort
                && java.util.Objects.equals(serverCertificatePem, other.serverCertificatePem);
    }

    /** True when the active host endpoint, HTTPS port, or pinned certificate changed between polls. */
    public static boolean endpointChanged(ComputerDetails previous, ComputerDetails details) {
        return previous == null
                || details == null
                || !java.util.Objects.equals(previous.activeAddress, details.activeAddress)
                || previous.httpsPort != details.httpsPort
                || !java.util.Objects.equals(previous.serverCert, details.serverCert);
    }
}
