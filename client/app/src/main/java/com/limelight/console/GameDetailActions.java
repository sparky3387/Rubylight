/** Portrait game actions share a row until either label needs the full width. */
package com.limelight.console;

import android.content.Context;
import android.util.AttributeSet;
import android.view.View;
import android.widget.LinearLayout;

import com.limelight.R;

public final class GameDetailActions extends LinearLayout {
    public GameDetailActions(Context context, AttributeSet attrs) {
        super(context, attrs);
    }

    @Override
    protected void onMeasure(int widthSpec, int heightSpec) {
        int available = MeasureSpec.getSize(widthSpec) - getPaddingLeft() - getPaddingRight();
        int natural = 0;
        int visible = 0;
        int unconstrained = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED);
        for (int i = 0; i < getChildCount(); i++) {
            View child = getChildAt(i);
            if (child.getVisibility() == GONE) continue;
            LayoutParams params = (LayoutParams) child.getLayoutParams();
            available -= params.getMarginStart() + params.topMargin;
            child.measure(unconstrained, unconstrained);
            natural = Math.max(natural, child.getMeasuredWidth());
            visible++;
        }
        boolean stack = visible > 1 && MeasureSpec.getMode(widthSpec) != MeasureSpec.UNSPECIFIED
                && natural * visible > available;
        if (stack != (getOrientation() == VERTICAL)) {
            setOrientation(stack ? VERTICAL : HORIZONTAL);
            for (int i = 0; i < getChildCount(); i++) {
                View child = getChildAt(i);
                LayoutParams params = (LayoutParams) child.getLayoutParams();
                int gap = params.getMarginStart() + params.topMargin;
                params.width = stack ? LayoutParams.MATCH_PARENT : 0;
                params.weight = stack ? 0 : 1;
                params.topMargin = stack ? gap : 0;
                params.setMarginStart(stack ? 0 : gap);
                params.resolveLayoutDirection(getLayoutDirection());
                child.setNextFocusUpId(i > 0 && stack ? R.id.detail_favourite : R.id.detail_play);
            }
        }
        super.onMeasure(widthSpec, heightSpec);
    }
}
