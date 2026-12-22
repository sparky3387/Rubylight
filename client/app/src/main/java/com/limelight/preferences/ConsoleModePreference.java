package com.limelight.preferences;

import android.content.Context;
import android.preference.PreferenceManager;
import android.util.AttributeSet;

import com.limelight.console.HomeSettings;

/**
 * Console mode: Nightjar opens on Home, the full-screen library a controller can navigate, instead of the
 * list of PCs or a game countdown. It is the existing Home start screen (HomeSettings.PREF_KEY and
 * OpenPlay.SETTING), not a second launcher.
 *
 * <p>Binding the row never writes: SwitchPreference persists the first value it reads, so only a tap
 * changes the two stored keys.
 */
public class ConsoleModePreference extends MaterialSwitchPreference {
    private boolean binding;

    public ConsoleModePreference(Context context, AttributeSet attrs) {
        super(context, attrs);
    }

    @Override
    protected void onSetInitialValue(boolean restoreValue, Object defaultValue) {
        binding = true;
        super.onSetInitialValue(restoreValue, defaultValue);
        binding = false;
    }

    /** The switch follows the start screen the same screen's picker set, without writing anything. */
    void followStored() {
        boolean home = getPersistedBoolean(false);
        if (isChecked() == home) return;
        binding = true;
        setChecked(home);
        binding = false;
    }

    @Override
    protected boolean getPersistedBoolean(boolean defaultReturnValue) {
        return StartScreenChoice.read(PreferenceManager.getDefaultSharedPreferences(getContext()))
                .equals(StartScreenChoice.HOME);
    }

    @Override
    protected boolean persistBoolean(boolean value) {
        if (binding) return true;
        PreferenceManager.getDefaultSharedPreferences(getContext()).edit()
                .putBoolean(HomeSettings.PREF_KEY, value)
                // Both directions name the screen this row is; Turn off opens the PC list, not a game.
                .putString(com.limelight.console.OpenPlay.SETTING,
                        StartScreenChoice.openFor(value ? StartScreenChoice.HOME : StartScreenChoice.PCS))
                .apply();
        return true;
    }
}
