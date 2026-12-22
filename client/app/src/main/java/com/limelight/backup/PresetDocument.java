/** Private, short-lived ciphertext for a single Android document or Files operation. */
package com.limelight.backup;

import android.content.Context;
import android.os.ParcelFileDescriptor;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.UUID;
import java.util.concurrent.TimeUnit;

import static com.limelight.backup.ClientBackupManager.MAX_BACKUP_FILE_BYTES;

final class PresetDocument {
    final String token;
    private final File file;

    private PresetDocument(Context context, String token) {
        this.token = token;
        file = new File(directory(context), token);
    }

    private static File directory(Context context) {
        return new File(context.getCacheDir(), "touch-presets");
    }

    static PresetDocument restore(Context context, String token) {
        return token != null && token.matches("[0-9a-f]{32}") ? new PresetDocument(context, token) : null;
    }

    static PresetDocument create(Context context) {
        return new PresetDocument(context, UUID.randomUUID().toString().replace("-", ""));
    }

    static void prune(Context context) {
        File[] files = directory(context).listFiles();
        if (files == null) return;
        long cutoff = System.currentTimeMillis() - TimeUnit.DAYS.toMillis(1);
        for (File file : files) {
            if (file.lastModified() < cutoff) file.delete();
        }
    }

    private void reserve() throws IOException {
        File dir = file.getParentFile();
        if ((!dir.isDirectory() && !dir.mkdirs()) || !file.createNewFile()) throw new IOException();
    }

    long write(String encrypted) throws IOException {
        byte[] bytes = encrypted.getBytes(StandardCharsets.UTF_8);
        if (bytes.length == 0 || bytes.length > MAX_BACKUP_FILE_BYTES) throw new IOException();
        reserve();
        try (FileOutputStream out = new FileOutputStream(file)) {
            out.write(bytes);
            return bytes.length;
        } catch (IOException e) {
            discard();
            throw e;
        }
    }

    int open(boolean upload) throws IOException {
        if (!upload) reserve();
        try (ParcelFileDescriptor descriptor = ParcelFileDescriptor.open(file, upload
                ? ParcelFileDescriptor.MODE_READ_ONLY : ParcelFileDescriptor.MODE_WRITE_ONLY)) {
            return descriptor.detachFd();
        }
    }

    String consume(long expected) throws IOException {
        try (FileInputStream in = new FileInputStream(file)) {
            long length = in.getChannel().size();
            if (length <= 0 || length > MAX_BACKUP_FILE_BYTES || (expected > 0 && length != expected)) {
                throw new IOException();
            }
            return ClientBackupManager.readUtf8Bounded(in, (int) length);
        } finally {
            discard();
        }
    }

    void discard() {
        file.delete();
    }
}
