/**
 * Unit and Robolectric tests for AES-256-GCM encrypted backup round-trip, wrong-password
 * rejection, tamper detection, pre-apply diff preview, pairing-key opt-in isolation, and
 * SAF revoked-permission handling.
 */
package com.limelight.backup;

import android.app.Application;
import android.content.Context;
import android.content.SharedPreferences;
import android.net.Uri;
import android.preference.PreferenceManager;

import com.limelight.binding.input.GamepadStickCalibration;

import org.json.JSONException;
import org.json.JSONObject;
import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.io.ByteArrayInputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.Arrays;
import java.util.Base64;
import java.util.HashSet;
import java.util.Set;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicReference;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 33, application = Application.class)
public class ClientBackupTest {
    private static final int FAST_TEST_ITERATIONS = BackupCrypto.MIN_ITERATIONS;
    private Context context;
    private ClientBackupManager manager;

    @Before
    public void setUp() {
        context = RuntimeEnvironment.getApplication();
        manager = new ClientBackupManager(context);
        clearAllStores();
    }

    @After
    public void tearDown() {
        clearAllStores();
    }

    private void clearAllStores() {
        PreferenceManager.getDefaultSharedPreferences(context).edit().clear().commit();
        for (String store : ClientBackupManager.PROFILE_STORES) {
            context.getSharedPreferences(store, Context.MODE_PRIVATE).edit().clear().commit();
        }
        for (String store : ClientBackupManager.TOUCH_LAYOUT_STORES) {
            context.getSharedPreferences(store, Context.MODE_PRIVATE).edit().clear().commit();
        }
        context.getSharedPreferences(ClientBackupManager.SYNC_PREFS, Context.MODE_PRIVATE).edit().clear().commit();
        File idFile = new File(context.getFilesDir(), "identity.json");
        if (idFile.exists()) {
            //noinspection ResultOfMethodCallIgnored
            idFile.delete();
        }
    }

    @Test
    public void cryptoRoundTripUsesRandomSaltAndIvAndHidesPlaintext() throws Exception {
        byte[] secret = "{\"hello\":\"super-secret-value\"}".getBytes(StandardCharsets.UTF_8);
        String env1 = BackupCrypto.encrypt(secret, "Passphrase123!".toCharArray(), FAST_TEST_ITERATIONS);
        String env2 = BackupCrypto.encrypt(secret, "Passphrase123!".toCharArray(), FAST_TEST_ITERATIONS);

        assertTrue(BackupCrypto.isEncryptedEnvelope(env1));
        assertFalse("Encrypted output must never contain plaintext", env1.contains("super-secret-value"));
        assertFalse("Encrypted output must never contain password", env1.contains("Passphrase123!"));

        JSONObject j1 = new JSONObject(env1);
        JSONObject j2 = new JSONObject(env2);
        assertNotEquals("Random salt must differ per encryption", j1.getString("salt"), j2.getString("salt"));
        assertNotEquals("Random IV must differ per encryption", j1.getString("iv"), j2.getString("iv"));

        byte[] decrypted = BackupCrypto.decrypt(env1, "Passphrase123!".toCharArray());
        assertArrayEquals(secret, decrypted);
    }

    @Test
    public void cryptoRejectsWrongPasswordAndTamperedEnvelope() throws Exception {
        byte[] payload = "sensitive-client-state".getBytes(StandardCharsets.UTF_8);
        String envelope = BackupCrypto.encrypt(payload, "correct-horse".toCharArray(), FAST_TEST_ITERATIONS);

        // Wrong password must throw BackupDecryptionException.
        try {
            BackupCrypto.decrypt(envelope, "wrong-battery".toCharArray());
            fail("Expected BackupDecryptionException for wrong password");
        } catch (BackupCrypto.BackupDecryptionException expected) {
            // Expected
        }

        // Flip a byte in ciphertext -> GCM tag verification must fail.
        JSONObject tamperedCipher = new JSONObject(envelope);
        byte[] ct = Base64.getDecoder().decode(tamperedCipher.getString("ciphertext"));
        ct[0] ^= 0x01;
        tamperedCipher.put("ciphertext", Base64.getEncoder().encodeToString(ct));
        try {
            BackupCrypto.decrypt(tamperedCipher.toString(), "correct-horse".toCharArray());
            fail("Expected BackupDecryptionException for tampered ciphertext");
        } catch (BackupCrypto.BackupDecryptionException expected) {
            // Expected
        }

        // Tamper header iterations (bound via GCM AAD) -> must fail authentication.
        JSONObject tamperedHeader = new JSONObject(envelope);
        tamperedHeader.put("iterations", FAST_TEST_ITERATIONS + 1);
        try {
            BackupCrypto.decrypt(tamperedHeader.toString(), "correct-horse".toCharArray());
            fail("Expected BackupDecryptionException for tampered AAD header");
        } catch (BackupCrypto.BackupDecryptionException expected) {
            // Expected
        }

        // Unsupported version -> InvalidBackupFormatException.
        JSONObject badVersion = new JSONObject(envelope);
        badVersion.put("version", 99);
        try {
            BackupCrypto.decrypt(badVersion.toString(), "correct-horse".toCharArray());
            fail("Expected InvalidBackupFormatException for unknown version");
        } catch (BackupCrypto.InvalidBackupFormatException expected) {
            // Expected
        }
    }

    @Test
    public void fullClientBackupPreviewAndRestoreRoundTrip() throws Exception {
        SharedPreferences defaults = PreferenceManager.getDefaultSharedPreferences(context);
        Set<String> stringSet = new HashSet<>(Arrays.asList("alpha", "beta"));
        defaults.edit()
                .putBoolean("checkbox_enable_hdr", true)
                .putInt("seekbar_bitrate_kbps", 55000)
                .putLong("custom_long", 9876543210L)
                .putFloat("custom_float", 1.5f)
                .putString("video_format", "av1")
                .putStringSet("custom_set", stringSet)
                .commit();

        context.getSharedPreferences("HostStreamProfiles", Context.MODE_PRIVATE).edit()
                .putString("pc-1", "v2;bitrate=80000")
                .commit();
        context.getSharedPreferences("GameTouchLayouts", Context.MODE_PRIVATE).edit()
                .putString("default", "{\"version\":1,\"buttons\":[{\"id\":1}]}")
                .commit();

        // Write a mock private TLS pairing identity and verify it is NOT exported by default.
        File identityFile = new File(context.getFilesDir(), "identity.json");
        try (FileOutputStream fos = new FileOutputStream(identityFile)) {
            fos.write("{\"private_key\":\"do-not-leak\"}".getBytes(StandardCharsets.UTF_8));
        }

        String encrypted = manager.exportEncrypted("backup-pass".toCharArray(), false, FAST_TEST_ITERATIONS);

        // Mutate local state so preview has added, changed, unchanged, and removed entries.
        defaults.edit()
                .putBoolean("checkbox_enable_hdr", false) // changed
                .putInt("seekbar_bitrate_kbps", 55000)    // unchanged
                .remove("video_format")                   // added by backup
                .putString("local_only_key", "extra")     // removed by backup
                .commit();
        context.getSharedPreferences("HostStreamProfiles", Context.MODE_PRIVATE).edit().clear().commit();
        context.getSharedPreferences("GameTouchLayouts", Context.MODE_PRIVATE).edit().clear().commit();

        // Pre-apply preview must NOT mutate local state.
        ClientBackupManager.BackupPreview preview = manager.previewEncrypted(encrypted, "backup-pass".toCharArray());
        assertFalse("Private TLS identity must be excluded by default", preview.includesPairingIdentity);
        assertEquals(6, preview.preferences.incomingCount);
        assertEquals(1, preview.preferences.added);
        assertEquals(1, preview.preferences.changed);
        assertEquals(1, preview.preferences.removed);
        assertEquals(1, preview.profiles.added);
        assertEquals(1, preview.touchLayouts.added);
        assertFalse("Preview must be non-destructive", defaults.getBoolean("checkbox_enable_hdr", false));

        // Now apply restore and verify every typed preference, profile, and touch layout.
        ClientBackupManager.RestoreResult result = manager.restoreEncrypted(encrypted, "backup-pass".toCharArray(), false);
        assertEquals(6, result.preferencesApplied);
        assertEquals(1, result.profilesApplied);
        assertEquals(1, result.touchLayoutsApplied);
        assertFalse(result.pairingIdentityRestored);

        assertTrue(defaults.getBoolean("checkbox_enable_hdr", false));
        assertEquals(55000, defaults.getInt("seekbar_bitrate_kbps", 0));
        assertEquals(9876543210L, defaults.getLong("custom_long", 0L));
        assertEquals(1.5f, defaults.getFloat("custom_float", 0f), 0.0001f);
        assertEquals("av1", defaults.getString("video_format", null));
        assertEquals(stringSet, defaults.getStringSet("custom_set", null));
        assertNull(defaults.getString("local_only_key", null));
        assertEquals("v2;bitrate=80000",
                context.getSharedPreferences("HostStreamProfiles", Context.MODE_PRIVATE).getString("pc-1", null));
        assertEquals("{\"version\":1,\"buttons\":[{\"id\":1}]}",
                context.getSharedPreferences("GameTouchLayouts", Context.MODE_PRIVATE).getString("default", null));
    }

    @Test
    public void pairingIdentityRequiresExplicitOptInOnExportAndRestore() throws Exception {
        File identityFile = new File(context.getFilesDir(), "identity.json");
        byte[] original = "{\"uid\":\"abc\",\"key\":\"secret\"}".getBytes(StandardCharsets.UTF_8);
        Files.write(identityFile.toPath(), original);

        String encrypted = manager.exportEncrypted("optin-pass".toCharArray(), true, FAST_TEST_ITERATIONS);
        // Replace local identity to test restore opt-in gate.
        byte[] replacement = "{\"uid\":\"other\",\"key\":\"other\"}".getBytes(StandardCharsets.UTF_8);
        Files.write(identityFile.toPath(), replacement);

        ClientBackupManager.BackupPreview preview = manager.previewEncrypted(encrypted, "optin-pass".toCharArray());
        assertTrue(preview.includesPairingIdentity);
        assertTrue(preview.pairingIdentityChanges);

        // Restoring with applyPairingIdentity=false keeps current local identity intact.
        ClientBackupManager.RestoreResult noKeyRes = manager.restoreEncrypted(encrypted, "optin-pass".toCharArray(), false);
        assertFalse(noKeyRes.pairingIdentityRestored);
        assertArrayEquals(replacement, Files.readAllBytes(identityFile.toPath()));

        // Restoring with applyPairingIdentity=true restores the identity.
        ClientBackupManager.RestoreResult withKeyRes = manager.restoreEncrypted(encrypted, "optin-pass".toCharArray(), true);
        assertTrue(withKeyRes.pairingIdentityRestored);
        assertArrayEquals(original, Files.readAllBytes(identityFile.toPath()));
    }

    @Test
    public void safFolderDetectsRevokedPermissionsGracefully() {
        Uri treeUri = Uri.parse("content://com.android.externalstorage.documents/tree/primary%3ABackups");
        manager.saveBackupFolder(treeUri);

        // Immediately after saving, the persisted grant is active.
        ClientBackupManager.FolderSyncState active = manager.getFolderSyncState();
        assertTrue(active.isConfigured());
        assertFalse(active.isPermissionRevoked());

        // Simulate the user or OS revoking the SAF folder permission.
        context.getContentResolver().releasePersistableUriPermission(
                treeUri,
                android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION
                        | android.content.Intent.FLAG_GRANT_WRITE_URI_PERMISSION);

        ClientBackupManager.FolderSyncState revoked = manager.getFolderSyncState();
        assertTrue(revoked.isConfigured());
        assertTrue(revoked.isPermissionRevoked());

        try {
            manager.syncBackupToConfiguredFolder("pass".toCharArray(), false);
            fail("Expected FolderPermissionRevokedException when SAF grant is missing/revoked");
        } catch (ClientBackupManager.FolderPermissionRevokedException expected) {
            // Expected
        } catch (Exception other) {
            fail("Unexpected exception type: " + other);
        }

        try {
            manager.readBackupFromConfiguredFolder();
            fail("Expected FolderPermissionRevokedException on folder read");
        } catch (ClientBackupManager.FolderPermissionRevokedException expected) {
            // Expected
        } catch (Exception other) {
            fail("Unexpected exception type: " + other);
        }

        manager.clearBackupFolder();
        assertFalse(manager.getFolderSyncState().isConfigured());
    }

    @Test
    public void incompleteSectionsCannotClearSettings() throws Exception {
        char[] password = "pass".toCharArray();
        String full = manager.exportEncrypted(password, false, FAST_TEST_ITERATIONS);
        JSONObject root = new JSONObject(new String(BackupCrypto.decrypt(full, password), StandardCharsets.UTF_8));
        JSONObject sections = root.getJSONObject("sections");
        SharedPreferences defaults = PreferenceManager.getDefaultSharedPreferences(context);
        defaults.edit().putString("video_format", "hevc").commit();
        for (String section : new String[]{"defaultPreferences", "profileStores", "touchLayoutStores"}) {
            Object value = sections.remove(section);
            String file = BackupCrypto.encrypt(root.toString().getBytes(StandardCharsets.UTF_8),
                    password, FAST_TEST_ITERATIONS);
            assertThrows(BackupCrypto.InvalidBackupFormatException.class,
                    () -> manager.restoreEncrypted(file, password, false));
            assertEquals("hevc", defaults.getString("video_format", null));
            sections.put(section, value);
        }
    }

    @Test
    public void oversizedEncryptedBackupCannotReplaceFileOrFolderBackup() throws Exception {
        // The plaintext fits, but the encoded envelope exceeds the restore limit.
        context.getSharedPreferences("osc_modern", 0).edit().putString("layout",
                "x".repeat(ClientBackupManager.MAX_BACKUP_FILE_BYTES * 3 / 4)).commit();
        char[] password = "pass".toCharArray();
        File file = new File(context.getCacheDir(), "existing.njbackup");
        Files.writeString(file.toPath(), "existing");
        assertThrows(JSONException.class, () -> manager.writeEncryptedToUri(Uri.fromFile(file), password, false));
        assertEquals("existing", Files.readString(file.toPath()));

        ClientBackupManager sync = new ClientBackupManager(context, null, (uri, encrypted) -> {
            throw new AssertionError("Folder writer must not run");
        }, FAST_TEST_ITERATIONS);
        sync.saveBackupFolder(Uri.parse("content://com.android.externalstorage.documents/tree/primary%3ABackup"));
        assertThrows(JSONException.class, () -> sync.syncBackupToConfiguredFolder(password, false));
        assertNotNull(sync.getFolderSyncState().lastSyncError);
        assertEquals(0, sync.getFolderSyncState().lastSyncAtMs);
    }

    @Test
    public void malformedPairingIdentityRejectedWithoutCorruptingExistingIdentityOrPrefs() throws Exception {
        File identityFile = new File(context.getFilesDir(), "identity.json");
        byte[] original = "{\"uid\":\"existing-valid\"}".getBytes(StandardCharsets.UTF_8);
        Files.write(identityFile.toPath(), original);
        SharedPreferences defaults = PreferenceManager.getDefaultSharedPreferences(context);
        defaults.edit().putString("video_format", "hevc").commit();

        // Build an encrypted backup with malformed Base64 in pairingIdentityB64.
        JSONObject badB64Payload = new JSONObject()
                .put("schemaVersion", ClientBackupManager.PAYLOAD_SCHEMA_VERSION)
                .put("appVersionName", "test")
                .put("exportedAtMs", 1L)
                .put("sections", new JSONObject()
                        .put("profileStores", new JSONObject())
                        .put("touchLayoutStores", new JSONObject())
                        .put("defaultPreferences", new JSONObject()
                                .put("video_format", new JSONObject().put("t", "s").put("v", "av1")))
                        .put("pairingIdentityB64", "!!!not-valid-base64!!!"));
        String badB64Env = BackupCrypto.encrypt(
                badB64Payload.toString().getBytes(StandardCharsets.UTF_8),
                "pass".toCharArray(), FAST_TEST_ITERATIONS);
        try {
            manager.restoreEncrypted(badB64Env, "pass".toCharArray(), true);
            fail("Expected InvalidBackupFormatException for malformed Base64 identity");
        } catch (BackupCrypto.InvalidBackupFormatException expected) {
            // Expected
        }
        assertArrayEquals("Existing identity.json must remain intact", original, Files.readAllBytes(identityFile.toPath()));
        assertEquals("Preferences must not be half-applied on bad identity", "hevc", defaults.getString("video_format", null));

        // Build an encrypted backup with valid Base64 decoding to non-JSON garbage.
        JSONObject nonJsonPayload = new JSONObject()
                .put("schemaVersion", ClientBackupManager.PAYLOAD_SCHEMA_VERSION)
                .put("appVersionName", "test")
                .put("exportedAtMs", 1L)
                .put("sections", new JSONObject()
                        .put("profileStores", new JSONObject())
                        .put("touchLayoutStores", new JSONObject())
                        .put("defaultPreferences", new JSONObject()
                                .put("video_format", new JSONObject().put("t", "s").put("v", "av1")))
                        .put("pairingIdentityB64", Base64.getEncoder().encodeToString("not json".getBytes(StandardCharsets.UTF_8))));
        String nonJsonEnv = BackupCrypto.encrypt(
                nonJsonPayload.toString().getBytes(StandardCharsets.UTF_8),
                "pass".toCharArray(), FAST_TEST_ITERATIONS);
        try {
            manager.restoreEncrypted(nonJsonEnv, "pass".toCharArray(), true);
            fail("Expected InvalidBackupFormatException for non-JSON identity");
        } catch (BackupCrypto.InvalidBackupFormatException expected) {
            // Expected
        }
        assertArrayEquals("Existing identity.json must remain intact", original, Files.readAllBytes(identityFile.toPath()));
        assertEquals("Preferences must not be half-applied on non-JSON identity", "hevc", defaults.getString("video_format", null));
    }

    @Test
    public void autoSyncUsesSealedPassphraseNeverIncludesPairingKeysAndClearsVaultOnDisable() throws Exception {
        File identityFile = new File(context.getFilesDir(), "identity.json");
        Files.write(identityFile.toPath(), "{\"private_key\":\"must-never-auto-sync\"}".getBytes(StandardCharsets.UTF_8));
        PreferenceManager.getDefaultSharedPreferences(context).edit().putBoolean("checkbox_enable_hdr", true).commit();

        AtomicReference<char[]> sealed = new AtomicReference<>("auto-sync-pass".toCharArray());
        AtomicBoolean cleared = new AtomicBoolean(false);
        AtomicReference<String> writtenEnvelope = new AtomicReference<>();

        ClientBackupManager.AutoSyncPassphraseStore fakeVault = new ClientBackupManager.AutoSyncPassphraseStore() {
            @Override
            public boolean hasPassphrase(Context ctx) {
                return sealed.get() != null;
            }

            @Override
            public char[] loadPassphrase(Context ctx) {
                char[] cur = sealed.get();
                return cur == null ? null : cur.clone();
            }

            @Override
            public void clearPassphrase(Context ctx) {
                cleared.set(true);
                char[] prev = sealed.getAndSet(null);
                if (prev != null) {
                    Arrays.fill(prev, '\0');
                }
            }
        };

        Uri treeUri = Uri.parse("content://com.android.externalstorage.documents/tree/primary%3AAutoSync");
        ClientBackupManager autoMgr = new ClientBackupManager(
                context, fakeVault,
                (uri, encrypted) -> {
                    writtenEnvelope.set(encrypted);
                    return uri;
                },
                FAST_TEST_ITERATIONS);

        autoMgr.saveBackupFolder(treeUri);
        autoMgr.setAutoSyncEnabled(true);
        assertTrue(autoMgr.getFolderSyncState().autoSyncEnabled);

        assertTrue(autoMgr.runAutoSyncIfEligible());
        assertNotNull(writtenEnvelope.get());
        assertTrue(BackupCrypto.isEncryptedEnvelope(writtenEnvelope.get()));
        assertFalse(writtenEnvelope.get().contains("must-never-auto-sync"));
        assertTrue(autoMgr.getFolderSyncState().lastSyncAtMs > 0L);

        ClientBackupManager.BackupPreview preview = autoMgr.previewEncrypted(
                writtenEnvelope.get(), "auto-sync-pass".toCharArray());
        assertFalse("Auto-sync must NEVER include private TLS pairing keys", preview.includesPairingIdentity);

        // Revoking SAF grant records error and fails gracefully.
        context.getContentResolver().releasePersistableUriPermission(
                treeUri,
                android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION
                        | android.content.Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        assertFalse(autoMgr.runAutoSyncIfEligible());
        assertNotNull(autoMgr.getFolderSyncState().lastSyncError);

        // Disabling auto-sync clears the vault passphrase.
        autoMgr.setAutoSyncEnabled(false);
        assertTrue(cleared.get());
        assertFalse(autoMgr.getFolderSyncState().autoSyncEnabled);
    }

    @Test
    public void stickCalibrationStoreIsIncludedInBackupAndRestore() throws Exception {
        assertTrue(ClientBackupManager.PROFILE_STORES.contains(GamepadStickCalibration.PREFS_NAME));
        SharedPreferences stickPrefs = context.getSharedPreferences(
                GamepadStickCalibration.PREFS_NAME, Context.MODE_PRIVATE);
        stickPrefs.edit().putString("vid:054c:pid:0ce6", "{\"lx\":0.02}").commit();

        String encrypted = manager.exportEncrypted("stick-pass".toCharArray(), false, FAST_TEST_ITERATIONS);
        stickPrefs.edit().clear().commit();
        assertNull(stickPrefs.getString("vid:054c:pid:0ce6", null));

        ClientBackupManager.RestoreResult res = manager.restoreEncrypted(
                encrypted, "stick-pass".toCharArray(), false);
        assertEquals(1, res.profilesApplied);
        assertEquals("{\"lx\":0.02}", stickPrefs.getString("vid:054c:pid:0ce6", null));
    }

    @Test
    public void readUtf8BoundedEnforcesMaximumBackupSize() throws Exception {
        byte[] ok = new byte[128];
        Arrays.fill(ok, (byte) 'a');
        assertEquals(128, ClientBackupManager.readUtf8Bounded(new ByteArrayInputStream(ok), 128).length());

        byte[] tooBig = new byte[129];
        Arrays.fill(tooBig, (byte) 'b');
        try {
            ClientBackupManager.readUtf8Bounded(new ByteArrayInputStream(tooBig), 128);
            fail("Expected IOException when backup stream exceeds max size");
        } catch (IOException expected) {
            assertTrue(expected.getMessage().contains("128"));
        }
    }
}
