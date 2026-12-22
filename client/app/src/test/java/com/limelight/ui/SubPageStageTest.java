package com.limelight.ui;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

import android.app.Activity;
import android.content.Intent;
import android.graphics.drawable.ColorDrawable;
import android.view.View;
import android.view.ViewGroup;

import com.limelight.pin.PinLockSettingsActivity;
import com.limelight.preferences.HostStreamSettings;
import com.limelight.preferences.StreamProfilesActivity;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;

/** Settings' sub-pages stand on the same flat neutral page as Settings; other art-less pages keep the stage. */
@RunWith(RobolectricTestRunner.class)
@org.robolectric.annotation.Config(sdk = 34, application = android.app.Application.class,
        shadows = com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class SubPageStageTest {
    private static void assertPlainBackground(Activity page) {
        ViewGroup content = page.findViewById(android.R.id.content);
        assertNotNull(page.getClass().getSimpleName() + " has the flat page background", content.getBackground());
        assertTrue(page.getClass().getSimpleName() + " uses the surface colour behind the page",
                content.getBackground() instanceof ColorDrawable);
        assertEquals(page.getClass().getSimpleName() + " uses the surface colour behind the page",
                com.google.android.material.color.MaterialColors.getColor(
                        page, com.google.android.material.R.attr.colorSurface, 0xFF000000),
                ((ColorDrawable) content.getBackground()).getColor());
        if (content.getChildCount() > 0) {
            assertFalse(page.getClass().getSimpleName() + " has no stage behind the page",
                    content.getChildAt(0) instanceof StageView);
        }
    }

    private static void assertStageBehind(Activity page) {
        ViewGroup content = page.findViewById(android.R.id.content);
        View back = content.getChildAt(0);
        assertTrue(page.getClass().getSimpleName() + " has the stage at the back", back instanceof StageView);
        assertEquals("a screen reader passes over it", View.IMPORTANT_FOR_ACCESSIBILITY_NO, back.getImportantForAccessibility());
    }

    @Test
    public void profiles() {
        assertPlainBackground(Robolectric.buildActivity(StreamProfilesActivity.class).setup().get());
    }

    @Test
    public void pinLock() {
        assertStageBehind(Robolectric.buildActivity(PinLockSettingsActivity.class).setup().get());
    }

    @Test
    public void hostSettings() {
        Intent intent = new Intent(org.robolectric.RuntimeEnvironment.getApplication(), HostStreamSettings.class)
                .putExtra("host_uuid", "stage-pc").putExtra("host_name", "PC");
        assertPlainBackground(Robolectric.buildActivity(HostStreamSettings.class, intent).setup().get());
    }
}
