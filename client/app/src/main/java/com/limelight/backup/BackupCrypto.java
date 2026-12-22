/**
 * Versioned AES-256-GCM + PBKDF2-HMAC-SHA256 authenticated encryption envelope for Nightjar
 * full-client configuration backups.
 *
 * Designed after Moonlight V+'s encrypted backup model
 * (https://github.com/qiin2333/moonlight-vplus, BACKUP_AND_MIGRATION_EN.md, GPL-3.0).
 */
package com.limelight.backup;

import org.json.JSONException;
import org.json.JSONObject;

import java.nio.ByteBuffer;
import java.nio.CharBuffer;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.CharsetEncoder;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.SecureRandom;
import java.util.Arrays;
import android.util.Base64;

import javax.crypto.AEADBadTagException;
import javax.crypto.Cipher;
import javax.crypto.Mac;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.SecretKeySpec;

/**
 * Encrypts and decrypts Nightjar backup payloads using PBKDF2-HMAC-SHA256 (random 128-bit salt)
 * and AES-256-GCM (random 96-bit IV, 128-bit authentication tag) with header metadata bound via
 * GCM AAD so any tampering or wrong password is rejected deterministically.
 */
public final class BackupCrypto {
    public static final String FORMAT_ID = "nightjar-backup-v1";
    public static final int ENVELOPE_VERSION = 1;
    public static final String KDF_ALGORITHM = "PBKDF2-HMAC-SHA256";
    public static final String CIPHER_ALGORITHM = "AES-256-GCM";
    public static final int DEFAULT_ITERATIONS = 210_000;
    public static final int MIN_ITERATIONS = 10_000;
    public static final int MAX_ITERATIONS = 2_000_000;
    public static final int SALT_BYTES = 16;
    public static final int IV_BYTES = 12;
    public static final int KEY_BYTES = 32;
    public static final int GCM_TAG_BITS = 128;

    private static final SecureRandom SECURE_RANDOM = new SecureRandom();

    private BackupCrypto() {
    }

    /** Thrown when an input blob is not a valid Nightjar encrypted backup envelope. */
    public static final class InvalidBackupFormatException extends Exception {
        public InvalidBackupFormatException(String message) {
            super(message);
        }

        public InvalidBackupFormatException(String message, Throwable cause) {
            super(message, cause);
        }
    }

    /** Thrown when decryption fails due to an incorrect password or tampered ciphertext/header. */
    public static final class BackupDecryptionException extends Exception {
        public BackupDecryptionException(String message, Throwable cause) {
            super(message, cause);
        }
    }

    /** Encrypts {@code plaintext} with {@code password} using {@link #DEFAULT_ITERATIONS}. */
    public static String encrypt(byte[] plaintext, char[] password) throws GeneralSecurityException {
        return encrypt(plaintext, password, DEFAULT_ITERATIONS);
    }

    /**
     * Encrypts {@code plaintext} with {@code password} and {@code iterations} PBKDF2 rounds.
     * Callers should wipe their password array after use; derived key material is zeroed internally.
     */
    public static String encrypt(byte[] plaintext, char[] password, int iterations)
            throws GeneralSecurityException {
        if (plaintext == null) {
            throw new IllegalArgumentException("Plaintext must not be null");
        }
        if (password == null || password.length == 0) {
            throw new IllegalArgumentException("Backup password must not be empty");
        }
        if (iterations < MIN_ITERATIONS || iterations > MAX_ITERATIONS) {
            throw new IllegalArgumentException("Iterations out of safe bounds: " + iterations);
        }

        byte[] salt = new byte[SALT_BYTES];
        byte[] iv = new byte[IV_BYTES];
        SECURE_RANDOM.nextBytes(salt);
        SECURE_RANDOM.nextBytes(iv);

        String saltB64 = Base64.encodeToString(salt, Base64.NO_WRAP);
        String ivB64 = Base64.encodeToString(iv, Base64.NO_WRAP);
        byte[] aad = buildAad(ENVELOPE_VERSION, iterations, saltB64, ivB64);

        byte[] keyBytes = deriveKey(password, salt, iterations, KEY_BYTES);
        try {
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.ENCRYPT_MODE, new SecretKeySpec(keyBytes, "AES"),
                    new GCMParameterSpec(GCM_TAG_BITS, iv));
            cipher.updateAAD(aad);
            byte[] ciphertext = cipher.doFinal(plaintext);

            JSONObject envelope = new JSONObject();
            envelope.put("format", FORMAT_ID);
            envelope.put("version", ENVELOPE_VERSION);
            envelope.put("kdf", KDF_ALGORITHM);
            envelope.put("iterations", iterations);
            envelope.put("cipher", CIPHER_ALGORITHM);
            envelope.put("salt", saltB64);
            envelope.put("iv", ivB64);
            envelope.put("ciphertext", Base64.encodeToString(ciphertext, Base64.NO_WRAP));
            return envelope.toString();
        } catch (JSONException e) {
            throw new IllegalStateException("Failed to serialize backup envelope", e);
        } finally {
            Arrays.fill(keyBytes, (byte) 0);
        }
    }

    /** Returns true when {@code raw} parses as a supported Nightjar encrypted backup envelope. */
    public static boolean isEncryptedEnvelope(String raw) {
        if (raw == null || raw.isEmpty()) {
            return false;
        }
        try {
            JSONObject obj = new JSONObject(raw);
            return FORMAT_ID.equals(obj.optString("format", ""))
                    && obj.optInt("version", -1) == ENVELOPE_VERSION
                    && obj.has("ciphertext");
        } catch (JSONException ignored) {
            return false;
        }
    }

    /**
     * Validates and decrypts an encrypted Nightjar backup envelope.
     *
     * @throws InvalidBackupFormatException if the JSON structure, version, or algorithms are invalid
     * @throws BackupDecryptionException if the password is wrong or any byte was tampered with
     */
    public static byte[] decrypt(String envelopeJson, char[] password)
            throws InvalidBackupFormatException, BackupDecryptionException {
        if (envelopeJson == null || envelopeJson.trim().isEmpty()) {
            throw new InvalidBackupFormatException("Backup file is empty");
        }
        if (password == null || password.length == 0) {
            throw new BackupDecryptionException("Password is required", null);
        }

        final JSONObject envelope;
        try {
            envelope = new JSONObject(envelopeJson);
        } catch (JSONException e) {
            throw new InvalidBackupFormatException("Backup is not valid JSON", e);
        }

        String format = envelope.optString("format", "");
        if (!FORMAT_ID.equals(format)) {
            throw new InvalidBackupFormatException("Unsupported backup format: " + format);
        }
        int version = envelope.optInt("version", -1);
        if (version != ENVELOPE_VERSION) {
            throw new InvalidBackupFormatException("Unsupported backup envelope version: " + version);
        }
        if (!KDF_ALGORITHM.equals(envelope.optString("kdf", ""))) {
            throw new InvalidBackupFormatException("Unsupported KDF algorithm");
        }
        if (!CIPHER_ALGORITHM.equals(envelope.optString("cipher", ""))) {
            throw new InvalidBackupFormatException("Unsupported cipher algorithm");
        }
        int iterations = envelope.optInt("iterations", -1);
        if (iterations < MIN_ITERATIONS || iterations > MAX_ITERATIONS) {
            throw new InvalidBackupFormatException("Invalid KDF iteration count: " + iterations);
        }

        String saltB64 = envelope.optString("salt", "");
        String ivB64 = envelope.optString("iv", "");
        String ciphertextB64 = envelope.optString("ciphertext", "");
        if (saltB64.isEmpty() || ivB64.isEmpty() || ciphertextB64.isEmpty()) {
            throw new InvalidBackupFormatException("Backup envelope is missing required fields");
        }

        final byte[] salt;
        final byte[] iv;
        final byte[] ciphertext;
        try {
            salt = Base64.decode(saltB64, Base64.DEFAULT);
            iv = Base64.decode(ivB64, Base64.DEFAULT);
            ciphertext = Base64.decode(ciphertextB64, Base64.DEFAULT);
        } catch (IllegalArgumentException e) {
            throw new InvalidBackupFormatException("Invalid Base64 field in backup envelope", e);
        }

        if (salt.length != SALT_BYTES || iv.length != IV_BYTES || ciphertext.length < (GCM_TAG_BITS / 8)) {
            throw new InvalidBackupFormatException("Invalid salt, IV, or ciphertext length");
        }

        byte[] aad = buildAad(version, iterations, saltB64, ivB64);
        byte[] keyBytes;
        try {
            keyBytes = deriveKey(password, salt, iterations, KEY_BYTES);
        } catch (GeneralSecurityException e) {
            throw new BackupDecryptionException("Key derivation failed", e);
        }

        try {
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.DECRYPT_MODE, new SecretKeySpec(keyBytes, "AES"),
                    new GCMParameterSpec(GCM_TAG_BITS, iv));
            cipher.updateAAD(aad);
            return cipher.doFinal(ciphertext);
        } catch (AEADBadTagException e) {
            throw new BackupDecryptionException("Incorrect password or corrupted backup", e);
        } catch (GeneralSecurityException e) {
            throw new BackupDecryptionException("Backup decryption failed", e);
        } finally {
            Arrays.fill(keyBytes, (byte) 0);
        }
    }

    private static byte[] buildAad(int version, int iterations, String saltB64, String ivB64) {
        return (FORMAT_ID + ":" + version + ":" + KDF_ALGORITHM + ":" + iterations + ":"
                + CIPHER_ALGORITHM + ":" + saltB64 + ":" + ivB64)
                .getBytes(StandardCharsets.UTF_8);
    }

    /**
     * RFC 2898 PBKDF2-HMAC-SHA256 using JCA {@code HmacSHA256}, ensuring identical behavior on
     * Android API 25 (which lacks {@code PBKDF2WithHmacSHA256} in SecretKeyFactory) through API 37+.
     */
    static byte[] deriveKey(char[] password, byte[] salt, int iterations, int dkLen)
            throws GeneralSecurityException {
        byte[] passwordBytes = encodeCharsToUtf8(password);
        try {
            Mac hmac = Mac.getInstance("HmacSHA256");
            hmac.init(new SecretKeySpec(passwordBytes, "HmacSHA256"));
            int hLen = hmac.getMacLength();
            int blocks = (dkLen + hLen - 1) / hLen;
            byte[] derived = new byte[blocks * hLen];
            byte[] blockIndex = new byte[4];
            byte[] u = new byte[hLen];
            byte[] t = new byte[hLen];

            for (int block = 1; block <= blocks; block++) {
                blockIndex[0] = (byte) (block >>> 24);
                blockIndex[1] = (byte) (block >>> 16);
                blockIndex[2] = (byte) (block >>> 8);
                blockIndex[3] = (byte) block;

                hmac.reset();
                hmac.update(salt);
                hmac.update(blockIndex);
                hmac.doFinal(u, 0);
                System.arraycopy(u, 0, t, 0, hLen);

                for (int iter = 2; iter <= iterations; iter++) {
                    hmac.reset();
                    hmac.update(u);
                    hmac.doFinal(u, 0);
                    for (int j = 0; j < hLen; j++) {
                        t[j] ^= u[j];
                    }
                }
                System.arraycopy(t, 0, derived, (block - 1) * hLen, hLen);
            }
            Arrays.fill(u, (byte) 0);
            Arrays.fill(t, (byte) 0);
            if (derived.length == dkLen) {
                return derived;
            }
            byte[] truncated = Arrays.copyOf(derived, dkLen);
            Arrays.fill(derived, (byte) 0);
            return truncated;
        } finally {
            Arrays.fill(passwordBytes, (byte) 0);
        }
    }

    private static byte[] encodeCharsToUtf8(char[] chars) {
        if (chars == null || chars.length == 0) {
            return new byte[0];
        }
        CharBuffer charBuf = CharBuffer.wrap(chars);
        CharsetEncoder encoder = StandardCharsets.UTF_8.newEncoder()
                .onMalformedInput(CodingErrorAction.REPLACE)
                .onUnmappableCharacter(CodingErrorAction.REPLACE);
        ByteBuffer byteBuf;
        try {
            byteBuf = encoder.encode(charBuf);
        } catch (CharacterCodingException e) {
            throw new IllegalStateException("UTF-8 encoding failed", e);
        }
        byte[] out = new byte[byteBuf.remaining()];
        byteBuf.get(out);
        if (byteBuf.hasArray()) {
            Arrays.fill(byteBuf.array(), (byte) 0);
        }
        return out;
    }
}
