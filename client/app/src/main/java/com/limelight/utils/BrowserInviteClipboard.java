/** Local browser invitations are excluded from both Work and game clipboard sync. */
package com.limelight.utils;

import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.Context;
import android.os.PersistableBundle;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;

import com.limelight.BuildConfig;

public final class BrowserInviteClipboard {
    private static final String BROWSER_CODE_KEY = "com.limelight.workstation.BROWSER_CODE";

    private BrowserInviteClipboard() {}

    public static boolean copy(@NonNull Context context, @NonNull String code) {
        try {
            ClipboardManager manager = context.getSystemService(ClipboardManager.class);
            if (manager == null) return false;
            ClipData clip = ClipData.newPlainText(BuildConfig.BRAND_NAME, code);
            PersistableBundle extras = new PersistableBundle();
            extras.putBoolean("android.content.extra.IS_SENSITIVE", true);
            extras.putBoolean(BROWSER_CODE_KEY, true);
            clip.getDescription().setExtras(extras);
            manager.setPrimaryClip(clip);
            return true;
        } catch (RuntimeException denied) {
            return false;
        }
    }

    public static boolean containsCode(@Nullable ClipDescription description) {
        PersistableBundle extras = description == null ? null : description.getExtras();
        return extras != null && extras.getBoolean(BROWSER_CODE_KEY, false);
    }
}
