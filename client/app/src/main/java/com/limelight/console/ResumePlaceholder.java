/** Text-only presentation while a game has no picture to feature. */
package com.limelight.console;

import android.content.Context;
import android.util.AttributeSet;
import android.view.View;

import androidx.appcompat.widget.AppCompatTextView;

/**
 * CoverLoaders shows its label on a miss and hides it on success. A phone already has the game
 * title under the picture, so it can fold the artwork away. The split view keeps the title in
 * the left column and the controls on the right. A wide image can arrive independently.
 */
public final class ResumePlaceholder extends AppCompatTextView {
    private View wide;
    private View detailTitle;

    public ResumePlaceholder(Context context, AttributeSet attrs) {
        super(context, attrs);
    }

    void bind(View wide, View detailTitle) {
        this.wide = wide;
        this.detailTitle = detailTitle;
        refresh();
    }

    @Override public void setVisibility(int visibility) {
        super.setVisibility(visibility);
        refresh();
    }

    void refresh() {
        if (wide == null) return;
        boolean missing = getVisibility() == VISIBLE && wide.getVisibility() != VISIBLE;
        View target = detailTitle == null ? (View) getParent() : detailTitle;
        if (target != null) target.setVisibility(missing ? GONE : VISIBLE);
    }
}
