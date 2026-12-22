package com.limelight.preferences;

import android.content.Context;
import android.content.res.TypedArray;
import android.util.AttributeSet;

/**
 * Switch preference whose default small-icon grid mode adapts to the device's screen size via
 * {@link PreferenceConfiguration#getDefaultSmallMode}.
 */
public class SmallIconCheckboxPreference extends MaterialSwitchPreference {
    public SmallIconCheckboxPreference(Context context, AttributeSet attrs) {
        super(context, attrs);
    }

    @Override
    protected Object onGetDefaultValue(TypedArray a, int index) {
        return PreferenceConfiguration.getDefaultSmallMode(getContext());
    }
}
