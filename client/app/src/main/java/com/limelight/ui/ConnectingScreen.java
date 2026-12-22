package com.limelight.ui;

import android.app.Activity;
import android.app.Dialog;
import android.content.res.Configuration;
import android.graphics.Bitmap;
import android.graphics.drawable.ColorDrawable;
import android.os.Build;
import android.text.TextUtils;
import android.view.ContextThemeWrapper;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import androidx.core.view.OneShotPreDrawListener;
import androidx.core.view.ViewCompat;
import androidx.core.view.WindowInsetsCompat;

import com.google.android.material.color.MaterialColors;
import com.limelight.R;

/**
 * Connecting, launching and a failed connection, in one window of its own over the stream's still empty surface: the
 * cover in its ambient, one thin ring turning around it, one word. It goes away (the window is removed, as the spinner's was) the moment
 * the connection stands, so it adds nothing to the stream; nothing waits for it.
 */
public final class ConnectingScreen {
    /** What a failed connection offers; each runs on the main thread. */
    public interface Failure {
        /** Zero when repeating this request cannot fix the problem. */
        default int retryLabel() { return R.string.pair_try_again; }

        void onTryAgain();

        default boolean offerNetworkTest() { return true; }

        /** Tests the network on a worker and returns the words for the result. */
        CharSequence testNetwork();

        void onBack();

        /** The stream's size, rate and bitrate for the row that opens its settings; null shows no such row. */
        default CharSequence streamSettings() {
            return null;
        }

        /** The row was pressed: this start has ended, and the settings take over. */
        default void onStreamSettings() {
        }
    }

    private static final long CANCEL_FOCUS_MS = 600;

    private final Activity activity;
    private final Dialog dialog;
    private final String title;
    private final BackdropView backdrop;
    private final ConnectingRing ring;
    private final ImageView coverImage;
    private final NoArtTile coverTile;
    private final View coverCard;
    private final TextView word;
    private final TextView line;
    private final View cancel;
    private final View stage;
    private final View panel;
    private Runnable onMenu;
    private boolean failed;
    private boolean failurePlaced;
    private boolean testingNetwork;
    private volatile boolean dismissed;

    public void setOnMenuListener(Runnable onMenu) {
        this.onMenu = onMenu;
    }

    private ConnectingScreen(Activity activity, String title, String pc, Runnable onCancel) {
        this.activity = activity;
        this.title = title == null ? "" : title;
        // Stream text always uses the night palette. Match the panel and control resources to it
        // even on a phone in light mode, retaining the activity's window token and locale.
        ContextThemeWrapper context = new ContextThemeWrapper(activity, R.style.ConnectingScreen);
        Configuration night = new Configuration();
        night.uiMode = Configuration.UI_MODE_NIGHT_YES;
        context.applyOverrideConfiguration(night);
        dialog = new Dialog(context, R.style.ConnectingScreen) {
            @Override public void cancel() {
                if (dismissed || !isShowing()) return;
                // Dialog's cancel listener posts to the looper. A queued hand-off could run first.
                dismissed = true;
                super.cancel();
                onCancel.run();
            }
        };
        AppTheme.applyOverlays(activity, dialog.getContext().getTheme());
        int canvas = MaterialColors.getColor(dialog.getContext(), R.attr.glassCanvas, 0xFF0B0C10);
        Window window = dialog.getWindow();
        dialog.setContentView(R.layout.connecting_screen);
        if (window != null) {
            window.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT);
            window.setBackgroundDrawable(new ColorDrawable(canvas));
            window.addFlags(WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS | WindowManager.LayoutParams.FLAG_FULLSCREEN);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                window.getAttributes().layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                window.getAttributes().layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            }
            // The stream hides the bars; this window must not bring them back.
            window.getDecorView().setSystemUiVisibility(activity.getWindow().getDecorView().getSystemUiVisibility());
        }
        GlassHost host = dialog.findViewById(R.id.conn_host);
        if (AppTheme.isHighContrast(activity)) host.setTier(GlassTier.SOLID);
        View column = dialog.findViewById(R.id.conn_column);
        int margin = column.getPaddingTop();
        ViewCompat.setOnApplyWindowInsetsListener(host, (v, insets) -> {
            var safe = insets.getInsets(WindowInsetsCompat.Type.displayCutout() | WindowInsetsCompat.Type.systemBars());
            column.setPadding(margin + safe.left, margin + safe.top, margin + safe.right, margin + safe.bottom);
            v.post(this::fit);
            return insets;
        });
        backdrop = dialog.findViewById(R.id.conn_backdrop);
        ring = dialog.findViewById(R.id.conn_ring);
        coverCard = dialog.findViewById(R.id.conn_cover);
        coverImage = dialog.findViewById(R.id.conn_cover_image);
        coverTile = dialog.findViewById(R.id.conn_cover_tile);
        word = dialog.findViewById(R.id.conn_word);
        line = dialog.findViewById(R.id.conn_line);
        cancel = dialog.findViewById(R.id.conn_cancel);
        stage = dialog.findViewById(R.id.conn_progress);
        panel = dialog.findViewById(R.id.conn_panel);
        ((TextView) dialog.findViewById(R.id.conn_title)).setText(this.title);
        TextView pcName = dialog.findViewById(R.id.conn_pc);
        pcName.setText(pc);
        pcName.setVisibility(pc == null || pc.isEmpty() ? View.GONE : View.VISIBLE);
        coverTile.setText(this.title);

        backdrop.setCanvasColor(canvas);
        backdrop.setBake(false, activity.getResources().getConfiguration().orientation == android.content.res.Configuration.ORIENTATION_PORTRAIT);
        backdrop.setFade(canvas, new float[] {0f, 0.55f, 1f}, new float[] {0f, 0.2f, 0.92f});
        backdrop.setDim(AppTheme.isHighContrast(activity) ? 0.85f : 1f);
        backdrop.setAmbientListener((bitmap, animate) -> host.setAmbient(bitmap, animate, 0));

        dialog.setCancelable(true);
        dialog.setCanceledOnTouchOutside(false);
        cancel.setOnClickListener(v -> dialog.cancel());
        DpadEchoFilter echoes = new DpadEchoFilter();
        boolean[] touchShowArmed = {false};
        dialog.setOnKeyListener((target, key, event) -> {
            if (echoes.drop(event)) return true;
            if (event.getAction() == KeyEvent.ACTION_DOWN) {
                InputSource source = InputSource.of(event);
                if (source != null) InputSource.remember(source);
            }
            if (!event.hasNoModifiers()) return false;
            if (key == KeyEvent.KEYCODE_BUTTON_B || key == KeyEvent.KEYCODE_ESCAPE) {
                touchShowArmed[0] = false;
                if (event.getAction() == KeyEvent.ACTION_UP && !event.isCanceled()) dialog.onBackPressed();
                return true;
            }
            if (onMenu != null && (key == KeyEvent.KEYCODE_BUTTON_MODE || key == KeyEvent.KEYCODE_MENU)) {
                touchShowArmed[0] = false;
                if (event.getAction() == KeyEvent.ACTION_UP && !event.isCanceled()) onMenu.run();
                return true;
            }
            if (!failed && event.getAction() == KeyEvent.ACTION_DOWN
                    && (key == KeyEvent.KEYCODE_DPAD_UP || key == KeyEvent.KEYCODE_DPAD_DOWN)) {
                // At large font sizes the explanation can scroll independently of the pinned buttons.
                // Let Android move between stacked buttons first, and keep focus there while reading.
                int direction = key == KeyEvent.KEYCODE_DPAD_UP ? View.FOCUS_UP : View.FOCUS_DOWN;
                View focused = dialog.getCurrentFocus();
                if (focused != null && focused.focusSearch(direction) == null) {
                    ScrollView text = dialog.findViewById(R.id.conn_text_scroll);
                    return text.executeKeyEvent(event);
                }
            }
            if (!failed && (key == KeyEvent.KEYCODE_BUTTON_A || key == KeyEvent.KEYCODE_DPAD_CENTER
                    || key == KeyEvent.KEYCODE_ENTER || key == KeyEvent.KEYCODE_NUMPAD_ENTER)) {
                View show = dialog.findViewById(R.id.conn_show_screen);
                if (event.getAction() == KeyEvent.ACTION_DOWN && dialog.getCurrentFocus() == null
                        && show != null && show.getVisibility() == View.VISIBLE && show.isEnabled()) {
                    touchShowArmed[0] = true;
                    show.requestFocus();
                    return true;
                }
                if (touchShowArmed[0] && event.getAction() == KeyEvent.ACTION_UP) {
                    touchShowArmed[0] = false;
                    if (!event.isCanceled() && show != null
                            && show.getVisibility() == View.VISIBLE && show.isEnabled()) {
                        show.performClick();
                    }
                    return true;
                }
            }
            return false;
        });
        host.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
            if (r - l == or - ol && b - t == ob - ot) return;
            // The stream rotates without a new window: the ambient follows the window's shape.
            if (r > l && b > t) backdrop.setBake(false, b - t > r - l);
            v.post(this::fit);
        });
        showCover(null);
    }

    /** Opens the screen, on the main thread. {@code word} is the big word, {@code detail} the small line under it. Null when the activity is ending. */
    public static ConnectingScreen show(Activity activity, String title, String pc, String word, String detail, Runnable onCancel) {
        if (activity.isFinishing() || activity.isDestroyed()) return null;
        ConnectingScreen screen = new ConnectingScreen(activity, title, pc, onCancel);
        screen.word.setText(word);
        screen.setDetail(detail);
        screen.dialog.show();
        screen.ring.setMoving(true);
        screen.focusCancelSoon();
        return screen;
    }

    /** The press that started the game can come twice: for a moment Cancel can't be pressed by keys. Back and B work throughout. */
    private void focusCancelSoon() {
        cancel.setFocusable(false);
        cancel.postDelayed(() -> {
            if (dismissed || activity.isFinishing() || activity.isDestroyed()) return;
            cancel.setFocusable(true);
            // A launch curtain's Show PC screen keeps the keys once it is offered.
            if (dialog.findViewById(R.id.conn_show_screen).getVisibility() != View.VISIBLE) focusFirst(cancel);
        }, CANCEL_FOCUS_MS);
    }

    /** Reads a cover at no more than the size this window can show, off the main thread. Null when there is none or no memory for it. */
    public static Bitmap readCover(String path, int windowWidth, int windowHeight) {
        return readCover(path, windowWidth, windowHeight, android.graphics.BitmapFactory::decodeFile);
    }

    @androidx.annotation.VisibleForTesting
    interface CoverDecoder {
        Bitmap decode(String path, android.graphics.BitmapFactory.Options options);
    }

    @androidx.annotation.VisibleForTesting
    static Bitmap readCover(String path, int windowWidth, int windowHeight, CoverDecoder decoder) {
        android.graphics.BitmapFactory.Options options = new android.graphics.BitmapFactory.Options();
        try {
            options.inJustDecodeBounds = true;
            decoder.decode(path, options);
            options.inJustDecodeBounds = false;
            options.inSampleSize = sampleSize(options.outWidth, options.outHeight, windowWidth, windowHeight);
            return decoder.decode(path, options);
        } catch (OutOfMemoryError e) {
            com.limelight.LimeLog.warning("No memory for the connecting cover " + options.outWidth + "x" + options.outHeight + ": " + e);
            return null;
        }
    }

    /** The largest power of two that still leaves the picture covering the window. */
    @androidx.annotation.VisibleForTesting
    static int sampleSize(int width, int height, int windowWidth, int windowHeight) {
        int sample = 1;
        while (windowWidth > 0 && windowHeight > 0 && width / (sample * 2) >= windowWidth && height / (sample * 2) >= windowHeight) sample *= 2;
        return sample;
    }

    /** Opens straight on a failure, with the cover of what failed. */
    public static ConnectingScreen failure(Activity activity, String title, String pc, Bitmap cover, CharSequence heading, CharSequence message, Failure actions) {
        if (activity.isFinishing() || activity.isDestroyed()) return null;
        ConnectingScreen screen = new ConnectingScreen(activity, title, pc, actions::onBack);
        screen.showCover(cover);
        screen.fail(heading, message, actions);
        return screen;
    }

    public boolean isDismissed() {
        return dismissed;
    }

    public Dialog dialog() {
        return dialog;
    }

    public boolean isRingTurning() {
        return ring.isTurning();
    }

    /** The stream's settings in a line, {@code 1920 × 1080, 60 FPS, 20 Mbps}. */
    public static String settingsLine(android.content.Context context, int width, int height, int fps, int bitrateKbps) {
        return width + " × " + height + ", " + fps + " FPS, " + BitrateSlider.text(context, bitrateKbps);
    }

    /** The word changes when the protocol's stage does. The small line says only what the first word needs. */
    public void setWord(String text) {
        if (dismissed || activity.isFinishing() || activity.isDestroyed()) return;
        activity.runOnUiThread(() -> {
            if (dismissed || activity.isFinishing() || activity.isDestroyed()) return;
            if (setIfChanged(word, text)) fit();
        });
    }

    public void setDetail(String text) {
        if (dismissed || activity.isFinishing() || activity.isDestroyed()) return;
        activity.runOnUiThread(() -> {
            if (dismissed || activity.isFinishing() || activity.isDestroyed()) return;
            boolean changed = setIfChanged(line, text);
            line.setVisibility(text == null || text.isEmpty() ? View.GONE : View.VISIBLE);
            if (changed) fit();
        });
    }

    /** The stage has moved on: the word changes and the small line has nothing left to add. */
    public void setStage(String text) {
        setWord(text);
        setDetail(null);
    }

    /** The cover, or null for the title's tile. The ambient comes from the same art. */
    public void showCover(Bitmap cover) {
        if (dismissed || activity.isFinishing() || activity.isDestroyed()) return;
        activity.runOnUiThread(() -> {
            if (dismissed || activity.isFinishing() || activity.isDestroyed()) return;
            coverImage.setImageBitmap(cover);
            coverImage.setVisibility(cover == null ? View.GONE : View.VISIBLE);
            coverTile.setVisibility(cover == null ? View.VISIBLE : View.GONE);
            backdrop.focus("connecting:" + title, cover, cover == null, title, true);
        });
    }

    /**
     * The launch curtain over the running stream ({@link LaunchCurtainController}), on the main thread: the stage word
     * (null keeps the word shown), the card while a launcher or Windows wants the player (null for none) with the
     * waiting window's title, and Show PC screen while {@code onShowScreen} is not null. Cancel stays as it is.
     */
    public void showCurtain(String stageWord, CharSequence attention, CharSequence windowTitle, Runnable onShowScreen) {
        if (dismissed || failed) return;
        if (stageWord != null && !TextUtils.equals(word.getText(), stageWord)) setStage(stageWord);
        View card = dialog.findViewById(R.id.conn_attention);
        boolean cardToggled = (attention != null) != (card.getVisibility() == View.VISIBLE);
        boolean cardChanged = cardToggled;
        card.setVisibility(attention == null ? View.GONE : View.VISIBLE);
        if (attention != null) {
            // The host's heartbeat repeats a state: unchanged words are not set again, so TalkBack says them once.
            cardChanged |= setIfChanged(dialog.findViewById(R.id.conn_attention_line), attention);
            TextView titleView = dialog.findViewById(R.id.conn_attention_title);
            cardChanged |= setIfChanged(titleView, windowTitle);
            titleView.setVisibility(TextUtils.isEmpty(windowTitle) || TextUtils.equals(windowTitle, title)
                    ? View.GONE : View.VISIBLE);
        }
        View show = dialog.findViewById(R.id.conn_show_screen);
        boolean buttonChanged = (onShowScreen != null) != (show.getVisibility() == View.VISIBLE);
        show.setVisibility(onShowScreen == null ? View.GONE : View.VISIBLE);
        show.setOnClickListener(onShowScreen == null ? null : v -> onShowScreen.run());
        if (cardChanged || buttonChanged) fit();
        // Keys, OK and A land on Show PC screen as soon as it is offered, and again when a card asks the player to
        // act; Back and B still cancel.
        if ((cardToggled || buttonChanged) && onShowScreen != null) focusFirst(show);
    }

    private static boolean setIfChanged(TextView view, CharSequence text) {
        CharSequence now = text == null ? "" : text;
        if (TextUtils.equals(view.getText(), now)) return false;
        view.setText(now);
        return true;
    }

    public void dismiss() {
        dismissed = true;
        activity.runOnUiThread(() -> {
            ring.setMoving(false);
            if (dialog.isShowing()) {
                try {
                    dialog.dismiss();
                } catch (IllegalArgumentException ignored) {
                }
            }
        });
    }

    /** The cover moves up and the error's panel comes in below it. The ring goes: nothing is under way now. */
    private void fail(CharSequence heading, CharSequence message, Failure actions) {
        failed = true;
        ring.setMoving(false);
        ring.setBare(true);
        // The portrait-sized placeholder would steal most of a short window before fit() can
        // measure it, forcing Android to scroll the heading away to reach the focused control.
        ring.setVisibility(View.GONE);
        stage.setVisibility(View.GONE);
        cancel.setVisibility(View.GONE);
        dialog.findViewById(R.id.conn_show_screen).setVisibility(View.GONE);
        panel.setVisibility(View.VISIBLE);
        ((TextView) dialog.findViewById(R.id.conn_error_title)).setText(heading);
        TextView what = dialog.findViewById(R.id.conn_error_what);
        TextView pc = dialog.findViewById(R.id.conn_pc);
        what.setText(title.isEmpty() ? pc.getText() : pc.getText().length() == 0 ? title :
                activity.getString(R.string.library_item_description, title, pc.getText()));
        what.setVisibility(what.getText().length() == 0 ? View.GONE : View.VISIBLE);
        ((TextView) dialog.findViewById(R.id.conn_error_message)).setText(message);
        MenuRow settings = dialog.findViewById(R.id.conn_settings);
        CharSequence facts = actions.streamSettings();
        settings.setVisibility(facts == null ? View.GONE : View.VISIBLE);
        if (facts != null) {
            settings.setDetail(activity.getString(R.string.console_detail_profile), facts);
            settings.setMaxLines(4);
            settings.setOnClickListener(v -> {
                if (dismissed || !dialog.isShowing()) return;
                dismiss();
                actions.onStreamSettings();
            });
        }
        TextView retry = dialog.findViewById(R.id.conn_retry);
        int retryLabel = actions.retryLabel();
        retry.setVisibility(retryLabel == 0 ? View.GONE : View.VISIBLE);
        if (retryLabel != 0) {
            retry.setText(retryLabel);
            retry.setOnClickListener(v -> {
                if (dismissed || !dialog.isShowing()) return;
                dismiss();
                actions.onTryAgain();
            });
        }
        View back = dialog.findViewById(R.id.conn_back);
        back.setOnClickListener(v -> dialog.cancel());
        boolean test = actions.offerNetworkTest();
        dialog.findViewById(R.id.conn_test).setVisibility(test ? View.VISIBLE : View.GONE);
        LinearLayout rows = dialog.findViewById(R.id.conn_rows);
        int target = rows.getResources().getDimensionPixelSize(R.dimen.touch_target);
        for (int i = 0; i < rows.getChildCount(); i++) {
            View row = rows.getChildAt(i);
            row.setMinimumHeight(Math.max(row.getMinimumHeight(), target));
        }
        rows.setVisibility(facts != null || test ? View.VISIBLE : View.GONE);
        ActionSheet.styleRowGroup(rows);
        if (test) offerTest(actions);
        focusFirst(retryLabel != 0 ? retry : facts != null ? settings : back);
    }

    private void offerTest(Failure actions) {
        TextView result = dialog.findViewById(R.id.conn_test_result);
        View test = dialog.findViewById(R.id.conn_test);
        View working = dialog.findViewById(R.id.conn_test_working);
        test.setOnClickListener(v -> {
            // Stays enabled, a disabled row would hand a remote's focus to the row above it.
            if (dismissed || !dialog.isShowing() || testingNetwork) return;
            testingNetwork = true;
            if (!Motion.reduced(activity)) working.setVisibility(View.VISIBLE);
            showNetworkStatus(test, result, activity.getString(R.string.pc_checking));
            new Thread(() -> {
                CharSequence words;
                try {
                    words = actions.testNetwork();
                } catch (RuntimeException e) {
                    words = null;
                }
                CharSequence shown = words;
                activity.runOnUiThread(() -> {
                    if (dismissed || !dialog.isShowing() || activity.isFinishing() || activity.isDestroyed()) return;
                    testingNetwork = false;
                    working.setVisibility(View.GONE);
                    showNetworkStatus(test, result, TextUtils.isEmpty(shown) ? activity.getString(R.string.nettest_text_unknown) : shown);
                });
            }, "Network test").start();
        });
    }

    private void showNetworkStatus(View test, TextView result, CharSequence status) {
        result.setText(status);
        result.setVisibility(View.VISIBLE);
        result.post(() -> {
            if (!dismissed && dialog.isShowing() && (test.hasFocus() || dialog.getCurrentFocus() == null)) {
                result.requestRectangleOnScreen(new android.graphics.Rect(0, 0, result.getWidth(), result.getHeight()),
                        Motion.reduced(activity));
            }
        });
    }

    public void showFailure() {
        if (dismissed || activity.isFinishing() || activity.isDestroyed()) return;
        dialog.show();
        fit();
    }

    /** A window starts in touch mode: one opened by keys asks the stream's window behind it which it was. */
    private void focusFirst(View view) {
        InputSource source = InputSource.last();
        boolean byKeys = !activity.getWindow().getDecorView().isInTouchMode()
                || source == InputSource.PAD || source == InputSource.REMOTE || source == InputSource.KEYBOARD;
        if (byKeys) view.post(view::requestFocusFromTouch);
    }

    /** A translated action can be wider than half the phone. Keep both controls intact. */
    private void fitButtons(int width, float density) {
        TextView show = dialog.findViewById(R.id.conn_show_screen);
        if (show.getVisibility() != View.VISIBLE) return;
        if (show.getMaxWidth() != width) show.setMaxWidth(width);
        show.measure(0, 0);
        cancel.measure(0, 0);
        int gap = Math.round(density * 12);
        boolean stack = show.getMeasuredWidth() + cancel.getMeasuredWidth() + gap > width;
        LinearLayout buttons = dialog.findViewById(R.id.conn_actions);
        buttons.setOrientation(stack ? LinearLayout.VERTICAL : LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams params = (LinearLayout.LayoutParams) show.getLayoutParams();
        params.setMarginEnd(stack ? 0 : gap);
        params.bottomMargin = stack ? gap : 0;
        show.setLayoutParams(params);
    }

    private int contentHeight(int width, float density) {
        View content = failed ? panel : stage;
        ViewGroup.LayoutParams p = content.getLayoutParams();
        p.width = Math.max(1, width);
        content.setLayoutParams(p);
        if (!failed) fitButtons(width, density);
        content.measure(View.MeasureSpec.makeMeasureSpec(p.width, View.MeasureSpec.EXACTLY),
                View.MeasureSpec.makeMeasureSpec(0, View.MeasureSpec.UNSPECIFIED));
        return content.getMeasuredHeight();
    }

    /** A short landscape window can fit another control by spending less space between rows. */
    private void spaceFailure(boolean compact, float density) {
        View scroll = dialog.findViewById(R.id.conn_error_scroll);
        View message = dialog.findViewById(R.id.conn_error_message);
        View body = (View) message.getParent();
        int edge = Math.round((compact ? 4 : 8) * density);
        int gap = Math.round((compact ? 8 : 12) * density);
        scroll.setPadding(0, edge, 0, edge);
        body.setPadding(body.getPaddingLeft(), gap, body.getPaddingRight(), gap);
        ((LinearLayout.LayoutParams) message.getLayoutParams()).topMargin = Math.round((compact ? 8 : 14) * density);
        ((LinearLayout.LayoutParams) dialog.findViewById(R.id.conn_rows).getLayoutParams()).topMargin = gap;
        ((LinearLayout.LayoutParams) dialog.findViewById(R.id.conn_back).getLayoutParams()).topMargin = gap;
    }

    /** Keep the primary action on screen when the detailed explanation alone would fill it. */
    private void fitFailure(int height) {
        View action = dialog.findViewById(R.id.conn_retry);
        if (action.getVisibility() != View.VISIBLE) action = dialog.findViewById(R.id.conn_rows);
        if (action.getVisibility() != View.VISIBLE) action = dialog.findViewById(R.id.conn_back);
        View header = dialog.findViewById(R.id.conn_error_header);
        View message = dialog.findViewById(R.id.conn_error_message);
        LinearLayout body = (LinearLayout) message.getParent();
        View scroll = dialog.findViewById(R.id.conn_error_scroll);
        int needed = scroll.getPaddingTop() + scroll.getPaddingBottom() + body.getPaddingTop() + body.getPaddingBottom()
                + header.getMeasuredHeight() + message.getMeasuredHeight() + action.getMeasuredHeight()
                + ((LinearLayout.LayoutParams) message.getLayoutParams()).topMargin
                + ((LinearLayout.LayoutParams) action.getLayoutParams()).topMargin;
        // Move only the explanation so a keyboard user's focused control never detaches.
        int current = body.indexOfChild(message);
        int primary = body.indexOfChild(action);
        int afterAction = current < primary ? primary : primary + 1;
        int index = needed > height ? afterAction : 1;
        if (current != index) {
            body.removeView(message);
            body.addView(message, index);
        }
        if (!failurePlaced) {
            failurePlaced = true;
            // Android can remember the scroll position of a preliminary focus pass. The primary
            // control now fits beside its heading. Leave any later scrolling to the user.
            OneShotPreDrawListener.add(scroll, () -> scroll.scrollTo(0, 0));
        }
    }

    /** Sizes by what the window has. A phone in portrait stacks; anything wider puts the words beside the cover. */
    private void fit() {
        View host = dialog.findViewById(R.id.conn_host);
        int width = host.getWidth();
        int height = host.getHeight();
        if (width == 0 || height == 0) return;
        LinearLayout column = dialog.findViewById(R.id.conn_column);
        float density = host.getResources().getDisplayMetrics().density;
        int room = Math.max(1, width - column.getPaddingLeft() - column.getPaddingRight());
        int heightRoom = height - column.getPaddingTop() - column.getPaddingBottom();
        float scale = Math.max(1f, host.getResources().getConfiguration().fontScale);
        boolean wide = width > height && room >= 440 * density;
        column.setOrientation(wide ? LinearLayout.HORIZONTAL : LinearLayout.VERTICAL);
        if (failed) spaceFailure(wide && heightRoom < 420 * density, density);
        // Give the actions enough space before sizing the artwork. A tiny split window can omit it.
        int gap = Math.round(density * (wide ? 24 : 16));
        int ringSize;
        if (wide) {
            ringSize = Math.min(Math.round(Math.min(room * 0.45f, heightRoom * (failed ? 0.72f : 0.82f))),
                    room - gap - Math.round(300 * density * scale));
        } else {
            ringSize = Math.round(Math.min(room * 0.9f, heightRoom * (failed ? 0.27f : 0.48f)));
        }
        int maxWidth = Math.min(room, Math.round(456 * density * scale));
        int contentWidth = wide && ringSize >= 96 * density ? Math.min(maxWidth, room - ringSize - gap) : maxWidth;
        int needed = contentHeight(contentWidth, density);
        if (!wide) {
            ringSize = Math.min(ringSize, heightRoom - gap - needed);
        } else if (needed > heightRoom && contentWidth < maxWidth) {
            ringSize = 0;
            contentHeight(maxWidth, density);
        }
        if (failed) fitFailure(heightRoom);
        boolean showArt = ringSize >= 96 * density;
        ring.setVisibility(showArt ? View.VISIBLE : View.GONE);
        if (!showArt) return;
        int coverHeight = Math.round(ringSize * (failed ? 0.96f : 0.70f));
        LinearLayout.LayoutParams o = (LinearLayout.LayoutParams) ring.getLayoutParams();
        o.setMarginEnd(wide ? gap : 0);
        o.bottomMargin = wide ? 0 : gap;
        o.width = ringSize;
        o.height = ringSize;
        ring.setLayoutParams(o);
        View frame = dialog.findViewById(R.id.console_cover_frame);
        ViewGroup.LayoutParams f = frame.getLayoutParams();
        f.height = coverHeight;
        f.width = coverHeight * 2 / 3;
        frame.setLayoutParams(f);
        ViewGroup.LayoutParams c = coverCard.getLayoutParams();
        c.width = f.width;
        coverCard.setLayoutParams(c);
    }
}
