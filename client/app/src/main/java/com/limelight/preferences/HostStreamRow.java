/**
 * A scoped stream setting. Each row keeps its full source for accessibility. On screen, only
 * exceptions to main settings need a label: an intervening profile or PC, or a local choice.
 */
package com.limelight.preferences;

import android.content.res.Configuration;
import android.graphics.Typeface;
import android.preference.Preference;
import android.text.Spannable;
import android.text.SpannableString;
import android.text.style.ForegroundColorSpan;
import android.text.style.StyleSpan;
import android.view.View;
import android.widget.TextView;

import com.google.android.material.color.MaterialColors;
import com.limelight.R;

final class HostStreamRow extends Preference {
    private final HostStreamSettings screen;
    private final CharSequence section;
    private String value;
    private CharSequence note;
    private boolean custom;
    private boolean fromMain;

    HostStreamRow(HostStreamSettings screen, CharSequence section) {
        super(screen);
        this.screen = screen;
        this.section = section;
        setLayoutResource(R.layout.settings_preference);
        setPersistent(false);
    }

    void setValue(HostStreamProfile.Field field, String value, CharSequence note) {
        setValue(screen.overrides.has(field), screen.below.source(field), value, note);
    }

    void setValue(boolean own, StreamLayers.Source source, String value, CharSequence note) {
        Configuration config = screen.getResources().getConfiguration();
        boolean shortValue = note == null && config.fontScale <= 1.3f && config.screenWidthDp >= 360;
        setLayoutResource(shortValue ? R.layout.settings_preference_value : R.layout.settings_preference);
        this.value = value;
        this.note = note;
        custom = own;
        fromMain = !own && source == StreamLayers.Source.MAIN;
        String origin = fromMain ? screen.getString(R.string.settings_from_main)
                : StreamLayersText.source(screen, screen.below, source);
        setSummary(withNote(own ? value : screen.getString(R.string.layers_value_from, value, origin)));
    }

    private String withNote(String text) {
        return note == null ? text : text + "\n" + note;
    }

    boolean followsMain() {
        return fromMain;
    }

    @Override
    protected void onBindView(View view) {
        super.onBindView(view);
        CharSequence summary = getSummary();
        TextView title = view.findViewById(android.R.id.title);
        TextView text = view.findViewById(android.R.id.summary);
        if (getLayoutResource() == R.layout.settings_preference_value
                && screen.getResources().getConfiguration().screenWidthDp >= 600) {
            text.setMaxWidth(screen.getResources().getDisplayMetrics().widthPixels / 3);
        }
        // Disabled rows often contain the instructions to enable them. Keep those instructions legible.
        int secondary = MaterialColors.getColor(view, com.google.android.material.R.attr.colorOnSurfaceVariant);
        title.setTextColor(isEnabled() ? MaterialColors.getColor(view, com.google.android.material.R.attr.colorOnSurface) : secondary);
        text.setTextColor(secondary);
        if (fromMain) {
            text.setText(withNote(value));
        } else if (custom) {
            // An explicit choice is still custom when it happens to equal the inherited value.
            String label = screen.getString(R.string.settings_custom);
            String marked = screen.getString(R.string.settings_joined, value, label);
            SpannableString line = new SpannableString(withNote(marked));
            int start = marked.lastIndexOf(label);
            int end = start + label.length();
            line.setSpan(new StyleSpan(Typeface.BOLD), start, end, Spannable.SPAN_EXCLUSIVE_EXCLUSIVE);
            if (isEnabled()) {
                line.setSpan(new ForegroundColorSpan(MaterialColors.getColor(view,
                        androidx.appcompat.R.attr.colorPrimary)), start, end, Spannable.SPAN_EXCLUSIVE_EXCLUSIVE);
            }
            text.setText(line);
            summary = line;
        }
        view.setContentDescription(section + ", " + getTitle() + (summary == null ? "" : ", " + summary));
    }
}
