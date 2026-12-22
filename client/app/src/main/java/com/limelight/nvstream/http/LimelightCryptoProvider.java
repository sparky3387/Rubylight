package com.limelight.nvstream.http;

import java.security.PrivateKey;
import java.security.cert.X509Certificate;

/**
 * Provider interface supplying the client's pairing X.509 certificate, private key, PEM bytes,
 * and Base64 encoding for host authentication.
 */
public interface LimelightCryptoProvider {
    X509Certificate getClientCertificate();
    PrivateKey getClientPrivateKey();
    byte[] getPemEncodedClientCertificate();
    String encodeBase64String(byte[] data);
}
