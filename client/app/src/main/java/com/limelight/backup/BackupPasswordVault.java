/**
 * Android Keystore AES-256-GCM vault sealing the optional SAF auto-sync backup passphrase so
 * plaintext passphrases are never persisted to disk.
 */
package com.limelight.backup;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyPermanentlyInvalidatedException;
import android.security.keystore.KeyProperties;

import com.limelight.LimeLog;

import java.nio.ByteBuffer;
import java.nio.CharBuffer;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.util.Arrays;
import android.util.Base64;

import javax.crypto.AEADBadTagException;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Seals and unseals the optional auto-sync passphrase using a non-exportable Android Keystore
 * AES-256-GCM key. Returns failure rather than ever falling back to plaintext storage.
 */
final class BackupPasswordVault {
    private static final String ANDROID_KEYSTORE = "AndroidKeyStore";
    private static final String KEY_ALIAS = "nightjar_backup_auto_sync_v1";
    private static final String CIPHER_TRANSFORMATION = "AES/GCM/NoPadding";
    private static final int GCM_TAG_BITS = 128;

    private static final String KEY_SEALED_IV = "auto_sync_vault_iv";
    private static final String KEY_SEALED_CT = "auto_sync_vault_ct";

    private BackupPasswordVault() {
    }

    /** Returns true when a Keystore-sealed auto-sync passphrase is present. */
    static boolean hasSealedPassphrase(Context context) {
        SharedPreferences prefs = vaultPrefs(context);
        String iv = prefs.getString(KEY_SEALED_IV, null);
        String ct = prefs.getString(KEY_SEALED_CT, null);
        return iv != null && !iv.isEmpty() && ct != null && !ct.isEmpty();
    }

    /**
     * Encrypts {@code passphrase} with a Keystore-backed AES-256-GCM key and persists only the
     * ciphertext + IV. Returns false if the device Keystore is unavailable.
     */
    static boolean storePassphrase(Context context, char[] passphrase) {
        if (context == null || passphrase == null || passphrase.length == 0) {
            return false;
        }
        byte[] utf8 = encodeCharsToUtf8(passphrase);
        try {
            SecretKey key = getOrCreateKey();
            Cipher cipher = Cipher.getInstance(CIPHER_TRANSFORMATION);
            cipher.init(Cipher.ENCRYPT_MODE, key);
            byte[] iv = cipher.getIV();
            byte[] ct = cipher.doFinal(utf8);
            if (iv == null || iv.length == 0 || ct == null || ct.length == 0) {
                return false;
            }
            vaultPrefs(context).edit()
                    .putString(KEY_SEALED_IV, Base64.encodeToString(iv, Base64.NO_WRAP))
                    .putString(KEY_SEALED_CT, Base64.encodeToString(ct, Base64.NO_WRAP))
                    .apply();
            return true;
        } catch (Exception e) {
            LimeLog.warning("BackupPasswordVault: unable to seal auto-sync passphrase: " + e.getMessage());
            clearPassphrase(context);
            return false;
        } finally {
            Arrays.fill(utf8, (byte) 0);
        }
    }

    /**
     * Unseals and returns the stored auto-sync passphrase, or null if absent or invalidated.
     * Callers MUST wipe the returned {@code char[]} after use.
     */
    static char[] loadPassphrase(Context context) {
        if (context == null) {
            return null;
        }
        SharedPreferences prefs = vaultPrefs(context);
        String ivB64 = prefs.getString(KEY_SEALED_IV, null);
        String ctB64 = prefs.getString(KEY_SEALED_CT, null);
        if (ivB64 == null || ivB64.isEmpty() || ctB64 == null || ctB64.isEmpty()) {
            return null;
        }
        byte[] plain = null;
        try {
            SecretKey key = getExistingKey();
            if (key == null) {
                clearSealedPrefs(context);
                return null;
            }
            byte[] iv = Base64.decode(ivB64, Base64.DEFAULT);
            byte[] ct = Base64.decode(ctB64, Base64.DEFAULT);
            Cipher cipher = Cipher.getInstance(CIPHER_TRANSFORMATION);
            cipher.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(GCM_TAG_BITS, iv));
            plain = cipher.doFinal(ct);
            return decodeUtf8ToChars(plain);
        } catch (Exception e) {
            LimeLog.warning("BackupPasswordVault: unable to unseal auto-sync passphrase: " + e.getMessage());
            if (isPermanentVaultFailure(e)) {
                clearSealedPrefs(context);
            }
            return null;
        } finally {
            if (plain != null) {
                Arrays.fill(plain, (byte) 0);
            }
        }
    }

    /** Only wipe the sealed ciphertext when the key or payload is permanently invalidated or tampered with. */
    static boolean isPermanentVaultFailure(Throwable error) {
        for (Throwable cur = error; cur != null; cur = cur.getCause()) {
            if (cur instanceof KeyPermanentlyInvalidatedException
                    || cur instanceof AEADBadTagException
                    || cur instanceof IllegalArgumentException) {
                return true;
            }
        }
        return false;
    }

    /** Removes any sealed passphrase ciphertext and deletes the Keystore key best-effort. */
    static void clearPassphrase(Context context) {
        if (context != null) {
            clearSealedPrefs(context);
        }
        try {
            KeyStore ks = KeyStore.getInstance(ANDROID_KEYSTORE);
            ks.load(null);
            if (ks.containsAlias(KEY_ALIAS)) {
                ks.deleteEntry(KEY_ALIAS);
            }
        } catch (Exception ignored) {
            // Keystore may be unavailable in unit tests or already cleared.
        }
    }

    private static void clearSealedPrefs(Context context) {
        vaultPrefs(context).edit()
                .remove(KEY_SEALED_IV)
                .remove(KEY_SEALED_CT)
                .apply();
    }

    private static SharedPreferences vaultPrefs(Context context) {
        return context.getApplicationContext()
                .getSharedPreferences(ClientBackupManager.SYNC_PREFS, Context.MODE_PRIVATE);
    }

    private static SecretKey getExistingKey() throws Exception {
        KeyStore ks = KeyStore.getInstance(ANDROID_KEYSTORE);
        ks.load(null);
        KeyStore.Entry entry = ks.getEntry(KEY_ALIAS, null);
        if (entry instanceof KeyStore.SecretKeyEntry) {
            return ((KeyStore.SecretKeyEntry) entry).getSecretKey();
        }
        return null;
    }

    private static SecretKey getOrCreateKey() throws Exception {
        SecretKey existing = getExistingKey();
        if (existing != null) {
            return existing;
        }
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE);
        KeyGenParameterSpec spec = new KeyGenParameterSpec.Builder(
                KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build();
        generator.init(spec);
        return generator.generateKey();
    }

    private static byte[] encodeCharsToUtf8(char[] chars) {
        ByteBuffer buf = StandardCharsets.UTF_8.encode(CharBuffer.wrap(chars));
        byte[] out = new byte[buf.remaining()];
        buf.get(out);
        if (buf.hasArray()) {
            Arrays.fill(buf.array(), (byte) 0);
        }
        return out;
    }

    private static char[] decodeUtf8ToChars(byte[] bytes) {
        CharBuffer buf = StandardCharsets.UTF_8.decode(ByteBuffer.wrap(bytes));
        char[] out = new char[buf.remaining()];
        buf.get(out);
        if (buf.hasArray()) {
            Arrays.fill(buf.array(), '\0');
        }
        return out;
    }
}
