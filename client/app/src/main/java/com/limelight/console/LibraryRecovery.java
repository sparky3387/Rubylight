/** Shared guidance and recovery actions when Home or an individual PC has no games to show. */
package com.limelight.console;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.drawable.GradientDrawable;
import android.util.AttributeSet;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.ScrollView;
import android.widget.TextView;

import androidx.core.graphics.ColorUtils;

import com.google.android.material.color.MaterialColors;
import com.limelight.R;
import com.limelight.ui.GlassButton;
import com.limelight.ui.GlassForm;

public final class LibraryRecovery extends ScrollView {
    private GlassButton primary, pcs, add, check;
    private ImageView icon;
    private TextView title, status, hint;

    public LibraryRecovery(Context context, AttributeSet attrs) {
        super(context, attrs);
    }

    @Override protected void onFinishInflate() {
        super.onFinishInflate();
        primary = findViewById(R.id.library_retry);
        pcs = findViewById(R.id.console_empty_hosts);
        add = findViewById(R.id.console_empty_add);
        check = findViewById(R.id.library_check_again);
        int target = getResources().getDimensionPixelSize(R.dimen.home_destination_height);
        for (GlassButton button : new GlassButton[] {primary, pcs, add, check}) {
            button.setMinHeight(target);
            button.setMinimumHeight(target);
        }
        icon = findViewById(R.id.library_state_icon);
        title = findViewById(R.id.console_empty_title);
        status = findViewById(R.id.app_list_status);
        hint = findViewById(R.id.console_empty_body);
        int accent = MaterialColors.getColor(icon, androidx.appcompat.R.attr.colorPrimary);
        GradientDrawable tile = new GradientDrawable();
        tile.setCornerRadius(dp(16));
        tile.setColor(ColorUtils.setAlphaComponent(accent, 24));
        tile.setStroke(dp(1), ColorUtils.setAlphaComponent(accent, 64));
        icon.setBackground(tile);
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }

    @Override protected void dispatchDraw(Canvas canvas) {
        // The inner row leaves room for focus rings. Its scrolling contents stop at the two bars.
        int save = canvas.save();
        canvas.clipRect(0, getScrollY(), getWidth(), getScrollY() + getHeight());
        super.dispatchDraw(canvas);
        canvas.restoreToCount(save);
    }

    @Override protected void onLayout(boolean changed, int left, int top, int right, int bottom) {
        super.onLayout(changed, left, top, right, bottom);
        // A translated label can put the actions on two lines. Centre both under the guidance.
        View first = firstAction();
        View last = first == primary ? pcs : add;
        if (first.getVisibility() == VISIBLE && last.getVisibility() == VISIBLE && last.getTop() > first.getTop()) {
            int width = ((View) first.getParent()).getWidth();
            first.offsetLeftAndRight((width - first.getWidth()) / 2 - first.getLeft());
            last.offsetLeftAndRight((width - last.getWidth()) / 2 - last.getLeft());
        }
    }

    @Override public boolean dispatchKeyEvent(KeyEvent event) {
        if (event.getAction() == KeyEvent.ACTION_DOWN && event.hasNoModifiers()) {
            View first = firstAction();
            View last = first == primary ? pcs : add;
            if (first.isShown() && last.isShown()) {
                boolean stacked = last.getTop() > first.getTop();
                boolean rtl = getLayoutDirection() == LAYOUT_DIRECTION_RTL;
                int next = stacked ? KeyEvent.KEYCODE_DPAD_DOWN
                        : rtl ? KeyEvent.KEYCODE_DPAD_LEFT : KeyEvent.KEYCODE_DPAD_RIGHT;
                int back = stacked ? KeyEvent.KEYCODE_DPAD_UP
                        : rtl ? KeyEvent.KEYCODE_DPAD_RIGHT : KeyEvent.KEYCODE_DPAD_LEFT;
                if (first.isFocused() && event.getKeyCode() == next && last.requestFocus()) return true;
                if (last.isFocused() && event.getKeyCode() == back && first.requestFocus()) return true;
            }
        }
        return super.dispatchKeyEvent(event);
    }

    @Override protected void onMeasure(int widthSpec, int heightSpec) {
        // Keep long lines readable on TV, leaving the full safe width for translated phone labels.
        int max = dp(GlassForm.of(getContext()) == GlassForm.TELEVISION ? 640 : 530);
        int margin = Math.max(0, (MeasureSpec.getSize(widthSpec) - max) / 2);
        FrameLayout.LayoutParams params = (FrameLayout.LayoutParams) getChildAt(0).getLayoutParams();
        params.leftMargin = params.rightMargin = margin;
        super.onMeasure(widthSpec, heightSpec);
    }

    public void place(int left, int top, int right, int bottom) {
        View container = (View) getParent();
        ViewGroup.MarginLayoutParams params = (ViewGroup.MarginLayoutParams) container.getLayoutParams();
        if (params.leftMargin == left && params.topMargin == top
                && params.rightMargin == right && params.bottomMargin == bottom) return;
        params.setMargins(left, top, right, bottom);
        container.setLayoutParams(params);
    }

    /** The label always describes the action attached to this PC and this state. */
    public void bind(String name, int message, int action, OnClickListener onAction,
                     OnClickListener openPcs, OnClickListener addPc) {
        boolean noPc = message == R.string.console_empty_body;
        boolean offline = message == R.string.console_pc_off_body;
        int glyph = message == R.string.applist_permission_required ? R.drawable.ic_glass_lock
                : message == R.string.applist_load_failed ? R.drawable.ic_glass_alert
                : noPc || offline ? R.drawable.ic_glass_pcs : R.drawable.ic_gamepad;
        icon.setImageResource(glyph);
        String heading = noPc ? getContext().getString(R.string.console_empty_title)
                : name == null || name.trim().isEmpty() ? getContext().getString(R.string.console_section_library) : name;
        if (!heading.contentEquals(title.getText())) {
            title.setText(heading);
            scrollTo(0, 0);
        }
        label(status, offline ? R.string.console_pc_off_title : message);
        label(hint, offline ? R.string.console_pc_off_body
                : message == R.string.library_no_apps ? R.string.library_empty_hint : 0);
        label(primary, action);
        primary.setOnClickListener(onAction);
        primary.setIconResource(action == R.string.console_empty_wake_pc ? R.drawable.ic_glass_power
                : action == R.string.library_open ? R.drawable.ic_gamepad
                : action == R.string.library_show_hidden ? R.drawable.ic_visibility
                : action == R.string.library_clear_search ? R.drawable.ic_close : R.drawable.ic_refresh);
        pcs.setVisibility(openPcs == null ? GONE : VISIBLE);
        pcs.setOnClickListener(openPcs);
        add.setVisibility(addPc == null ? GONE : VISIBLE);
        add.setOnClickListener(addPc);
        if (action != R.string.console_empty_wake_pc) offerCheck(null);
    }

    /** A PC may already be starting. Checking reachability never sends a wake packet. */
    public void offerCheck(OnClickListener onCheck) {
        check.setVisibility(onCheck == null ? GONE : VISIBLE);
        check.setOnClickListener(onCheck);
    }

    private static void label(TextView view, int text) {
        view.setVisibility(text == 0 ? GONE : VISIBLE);
        if (text == 0) return;
        String next = view.getContext().getString(text);
        if (!next.contentEquals(view.getText())) view.setText(next);
    }

    public View firstAction() {
        return primary.getVisibility() == VISIBLE ? primary : pcs;
    }
}
