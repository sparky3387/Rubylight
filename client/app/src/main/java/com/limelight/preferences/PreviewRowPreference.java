package com.limelight.preferences;

import android.content.Context;
import android.preference.Preference;
import android.util.AttributeSet;

/**
 * A plain value row for Video size, whose choice is stored through VideoScaling and picked through its click
 * listener with the preview cards in the picker (SettingsPreviews).
 */
public class PreviewRowPreference extends Preference {
    public PreviewRowPreference(Context context, AttributeSet attrs) {
        super(context, attrs);
    }
}
