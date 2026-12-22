package com.limelight.ui;

import android.app.Activity;
import android.content.res.Configuration;
import android.text.TextUtils;
import android.util.DisplayMetrics;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.LayoutInflater;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import androidx.annotation.StringRes;
import androidx.appcompat.app.AlertDialog;
import androidx.core.view.ViewCompat;

import com.google.android.material.color.MaterialColors;
import com.limelight.R;

import java.text.NumberFormat;

/**
 * The PC's name, four tabular digits and two steps for the person at the PC. A portrait phone puts the
 * panel at the foot of the screen. On a handheld or TV the panel and its retry prompt stay centred.
 */
public final class PairingCinemaSheet {
    private PairingCinemaSheet() {
    }

    /** Whether the panel stands at the foot of the window: only on a phone held upright. */
    static boolean atFoot(GlassForm form, boolean upright) {
        return form == GlassForm.PHONE && upright;
    }

    /**
     * A digit cell as {width, height, digit size} in pixels, from the pixels in a dp and in an sp. Larger away from a phone,
     * where it is read from further off, and it grows with a large font instead of cutting its digit.
     */
    static int[] cell(GlassForm form, float dp, float sp) {
        boolean phone = form == GlassForm.PHONE;
        float digit = (phone ? 40f : 48f) * sp;
        int width = Math.round(Math.max((phone ? 64f : 72f) * dp, digit * 1.25f));
        int height = Math.round(Math.max((phone ? 80f : 88f) * dp, digit * 1.6f));
        return new int[] {width, height, Math.round(digit)};
    }

    /** The PIN as a screen reader says it: digit by digit, not as one number. */
    static String spoken(CharSequence pin) {
        StringBuilder out = new StringBuilder(pin.length() * 2);
        for (int i = 0; i < pin.length(); i++) {
            if (i > 0) out.append(' ');
            out.append(pin.charAt(i));
        }
        return out.toString();
    }

    /**
     * Only a manually entered PIN reaches this view. A link or one-time PIN needs no action at the PC.
     */
    public static AlertDialog show(Activity activity, CharSequence pcName, String pin, @StringRes int guide,
                                   String deviceName, Runnable onCancel) {
        NavigationDialogBuilder builder = new NavigationDialogBuilder(activity).ownSurface().startOnCancel();
        ScrollView body = (ScrollView) LayoutInflater.from(builder.getContext()).inflate(R.layout.dialog_pairing_cinema, null);
        TextView name = body.findViewById(R.id.pairing_cinema_pc);
        PinSlots cells = body.findViewById(R.id.pairing_cinema_pin);
        if (TextUtils.isEmpty(pcName)) {
            name.setVisibility(View.GONE);
        } else {
            name.setText(pcName);
            ViewCompat.setAccessibilityHeading(name, true);
        }
        if (pin != null) {
            DisplayMetrics metrics = activity.getResources().getDisplayMetrics();
            int[] cell = cell(GlassForm.of(activity), metrics.density, TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, 1f, metrics));
            cells.setCells(cell[0], cell[1], cell[2]);
            cells.setRange(pin.length(), pin.length());
            cells.show(pin);
            cells.setContentDescription(spoken(pin));
            LinearLayout header = body.findViewById(R.id.pairing_cinema_header);
            fitHeader(activity, header);
            body.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
                if (r - l != or - ol || b - t != ob - ot) fitHeader(activity, header);
            });
            NumberFormat numbers = NumberFormat.getIntegerInstance(activity.getResources().getConfiguration().getLocales().get(0));
            ((TextView) body.findViewById(R.id.pairing_cinema_first)).setText(numbers.format(1));
            ((TextView) body.findViewById(R.id.pairing_cinema_second)).setText(numbers.format(2));
            ((TextView) body.findViewById(R.id.pairing_cinema_where)).setText(guide);
            ((TextView) body.findViewById(R.id.pairing_cinema_enter)).setText(deviceName == null
                    ? activity.getString(R.string.pair_guide_enter)
                    : activity.getString(R.string.pair_guide_enter_named, deviceName));
        } else {
            cells.setVisibility(View.GONE);
            body.findViewById(R.id.pairing_cinema_steps).setVisibility(View.GONE);
        }
        if (!Motion.canAnimate(activity)) {
            body.findViewById(R.id.pairing_cinema_spinner).setVisibility(View.GONE);
            body.setSmoothScrollingEnabled(false);
        }
        // A D-pad can read overflowing instructions at large font sizes while Cancel keeps focus.
        builder.setOnKeyListener((dialog, key, event) -> {
            if (event.getAction() != KeyEvent.ACTION_DOWN || !event.hasNoModifiers()) return false;
            if (key == KeyEvent.KEYCODE_DPAD_DOWN) return body.arrowScroll(View.FOCUS_DOWN);
            if (key == KeyEvent.KEYCODE_DPAD_UP) return body.arrowScroll(View.FOCUS_UP);
            return false;
        });
        builder.setView(body).setNegativeButton(android.R.string.cancel, null)
                .setOnCancelListener(d -> onCancel.run());
        AlertDialog dialog = placed(activity, builder);
        ViewCompat.setAccessibilityPaneTitle(body, activity.getString(R.string.pair_pairing_title));
        // Dismiss immediately, before any already queued network callback can overtake this click.
        dialog.getButton(AlertDialog.BUTTON_NEGATIVE).setOnClickListener(v -> dialog.cancel());
        dialog.show();
        return dialog;
    }

    /** In a short landscape window, keep both directions above Cancel by putting the PC beside its PIN. */
    private static void fitHeader(Activity activity, LinearLayout header) {
        Configuration config = activity.getResources().getConfiguration();
        boolean across = config.screenWidthDp >= 520 && config.screenHeightDp < 420;
        int orientation = across ? LinearLayout.HORIZONTAL : LinearLayout.VERTICAL;
        if (header.getOrientation() == orientation) return;
        int gap = header.getResources().getDimensionPixelSize(R.dimen.space_l);
        View host = header.findViewById(R.id.pairing_cinema_host);
        View pin = header.findViewById(R.id.pairing_cinema_pin);
        LinearLayout.LayoutParams name = (LinearLayout.LayoutParams) host.getLayoutParams();
        LinearLayout.LayoutParams cells = (LinearLayout.LayoutParams) pin.getLayoutParams();
        name.width = cells.width = across ? 0 : ViewGroup.LayoutParams.MATCH_PARENT;
        name.weight = across ? 1f : 0f;
        cells.weight = across ? 1.3f : 0f;
        cells.topMargin = across ? 0 : gap;
        cells.setMarginStart(across ? gap : 0);
        header.setOrientation(orientation);
    }

    /**
     * Shows why a pairing failed, where its PIN stood: the reason in the danger colour, and Try again when {@code retry} can
     * be run.
     */
    public static AlertDialog showFailure(Activity activity, CharSequence title, CharSequence message, Runnable retry) {
        NavigationDialogBuilder builder = new NavigationDialogBuilder(activity).ownSurface();
        builder.setTitle(title).setMessage(message);
        if (retry == null) {
            builder.setPositiveButton(android.R.string.ok, null);
        } else {
            builder.setNegativeButton(android.R.string.cancel, null)
                    .setPositiveButton(R.string.pair_try_again, (d, which) -> {
                        // Detach the old stage before the new one takes over the page's accessibility.
                        d.dismiss();
                        retry.run();
                    });
        }
        AlertDialog dialog = placed(activity, builder);
        dialog.show();
        TextView reason = dialog.findViewById(android.R.id.message);
        if (reason != null) reason.setTextColor(MaterialColors.getColor(reason, androidx.appcompat.R.attr.colorError));
        return dialog;
    }

    private static AlertDialog placed(Activity activity, NavigationDialogBuilder builder) {
        int margin = activity.getResources().getDimensionPixelSize(R.dimen.nj_layout_phone_margin);
        int vertical = Math.max(margin, activity.getResources().getDimensionPixelSize(R.dimen.shell_overscan_vertical));
        builder.setBackgroundInsetStart(margin).setBackgroundInsetEnd(margin)
                .setBackgroundInsetTop(vertical).setBackgroundInsetBottom(vertical);
        AlertDialog dialog = builder.create();
        int target = activity.getResources().getDimensionPixelSize(R.dimen.home_destination_height);
        dialog.getButton(AlertDialog.BUTTON_NEGATIVE).setMinHeight(target);
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setMinHeight(target);
        Window window = dialog.getWindow();
        if (window != null) {
            position(activity, window);
            // PcView keeps its current pairing through a rotation or an unfold.
            window.getDecorView().addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
                if (r - l != or - ol || b - t != ob - ot) position(activity, window);
            });
        }
        return dialog;
    }

    private static void position(Activity activity, Window window) {
        boolean upright = activity.getResources().getConfiguration().orientation == Configuration.ORIENTATION_PORTRAIT;
        boolean foot = atFoot(GlassForm.of(activity), upright);
        DisplayMetrics metrics = activity.getResources().getDisplayMetrics();
        int safe = metrics.widthPixels - 2 * activity.getResources().getDimensionPixelSize(R.dimen.shell_overscan_horizontal);
        int width = foot ? ViewGroup.LayoutParams.MATCH_PARENT : Math.min(safe, Math.round(640 * metrics.density));
        int gravity = foot ? Gravity.BOTTOM : Gravity.CENTER;
        if (window.getAttributes().gravity != gravity) window.setGravity(gravity);
        if (window.getAttributes().width != width) window.setLayout(width, ViewGroup.LayoutParams.WRAP_CONTENT);
    }
}
