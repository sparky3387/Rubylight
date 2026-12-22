/**
 * The Control Center over a stream: compact live telemetry header, focused 4-pill top tab bar
 * ({@code Quick | Picture | Audio | Controls & PC}), scrollable page of 2-column pill cards and rows,
 * and pinned Obsidian Ruby footer ({@code Return to stream}, {@code Disconnect}, {@code Quit game}).
 * Sits as a right-edge dock on wide screens (TV, handheld, unfolded fold, landscape phone) and as a
 * bottom sheet on upright phones ({@link ControlCenterFrame}).
 *
 * <p>Closed, it holds nothing. Open, {@code LB}/{@code RB} and {@code LT}/{@code RT} step across the
 * 4 tabs; {@code Y}/{@code X} run bound card hotkeys; {@code B}, {@code Escape}, and {@code Back}
 * return from subpages then close. Surface policy is {@link ControlCenterSurface}'s.
 */
package com.limelight.ui;

import android.app.Activity;
import android.app.Dialog;
import android.content.Context;
import android.content.res.Resources;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.widget.LinearLayout;
import android.widget.TextView;

import androidx.core.content.ContextCompat;
import androidx.core.view.ViewCompat;
import androidx.core.view.WindowCompat;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.function.Consumer;
import java.util.function.IntPredicate;

public final class ControlCenterDock extends Dialog implements ControlCenterFrame.Listener {
    private static final int START = 1, SELECT = 2, LB = 4, RB = 8, CHORD = START | SELECT | LB | RB;

    private final Activity owner;
    private final Context context;
    private final boolean television;
    private final int spacing;
    private final LinearLayout panel, column, footer;
    private final ActionSheet.FooterBar exits;
    private final ActionSheetRows.HeaderViews header;
    private final ControlCenterTabs tabs;
    private final ControlCenterFrame frame;
    private final ControlCenterPage page;
    private final ControlCenterSurface.Glass glass;
    private final ControlCenterSurface surface;
    private final DpadEchoFilter dpadEchoes = new DpadEchoFilter();
    private final Set<Integer> handledKeys = new HashSet<>();
    // The ways out and the mark each has where there is room for it.
    private final Map<MaterialButton, Integer> exitMarks = new LinkedHashMap<>();
    private List<String> modules = new ArrayList<>();
    private String placement;
    private boolean compact;
    private MaterialButton primary;
    private CharSequence primaryLabel;
    private Runnable backHandler, onClosed, onClosing;
    private IntPredicate keyHandler;
    private Consumer<String> onSelect;
    private Consumer<Boolean> onStep;
    private View startFocus;
    private boolean capsShown, focusPlaced, guideDown, chordArmed;
    private int held, padVendor, windowHeightDp;
    // A trigger as a key and as an axis: one pull is one step, whichever of them says it, and a trigger already held when
    // the Control Center opened steps nothing.
    private final boolean[] triggerKey = new boolean[2];
    private final Boolean[] triggerAxis = new Boolean[2];

    public ControlCenterDock(Activity owner, CharSequence title) {
        super(AppTheme.wrapControlCenter(owner, R.style.ControlCenterWindow), R.style.ControlCenterWindow);
        this.owner = owner;
        setOwnerActivity(owner);
        context = getContext();
        // The window's theme is the stream's night palette whatever the app's is; high contrast and the font go on top.
        AppTheme.applyOverlays(owner, context.getTheme());
        television = ControlCenterCards.television(context);
        Resources res = context.getResources();
        spacing = Math.round(8 * res.getDisplayMetrics().density);
        int edge = res.getDimensionPixelSize(R.dimen.stream_menu_edge);
        Window window = getWindow();
        window.requestFeature(Window.FEATURE_NO_TITLE);
        window.clearFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND);
        window.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT);
        window.setWindowAnimations(Motion.reduced(context) ? 0 : R.style.TvSheetAnimation);
        WindowCompat.setDecorFitsSystemWindows(window, false);
        window.setStatusBarColor(android.graphics.Color.TRANSPARENT);
        window.setNavigationBarColor(android.graphics.Color.TRANSPARENT);
        if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.P) {
            WindowManager.LayoutParams params = window.getAttributes();
            params.layoutInDisplayCutoutMode = android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.R
                    ? WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
                    : WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            window.setAttributes(params);
        }

        glass = new ControlCenterSurface.Glass(context);
        panel = new LinearLayout(context);
        panel.setOrientation(LinearLayout.VERTICAL);
        panel.setBackground(glass);
        panel.setClipToOutline(true);
        ViewCompat.setAccessibilityPaneTitle(panel, title);
        column = new LinearLayout(context);
        column.setOrientation(LinearLayout.VERTICAL);
        header = ActionSheetRows.buildHeader(context, title, true, spacing, edge,
                () -> { if (backHandler != null) backHandler.run(); }, this::dismiss);
        // Return to stream stands under every page: the header needs no close of its own.
        header.panelClose.setVisibility(View.GONE);
        int label = ContextCompat.getColor(context, R.color.nj_surface_control_center_label);
        header.heading.setTextColor(label);
        header.subtitle.setTextColor(ContextCompat.getColor(context, R.color.nj_surface_control_center_label_secondary));
        if (!television) {
            header.heading.setTextSize(android.util.TypedValue.COMPLEX_UNIT_SP, 16f);
            header.subtitle.setTextAppearance(context, R.style.TextAppearance_Nightjar_Caption);
            header.subtitle.setTextColor(ContextCompat.getColor(context, R.color.nj_surface_control_center_label_secondary));
        }
        column.addView(header.header);
        tabs = new ControlCenterTabs(context, spacing, edge, padVendor);
        tabs.setCallbacks(tab -> { if (onSelect != null) onSelect.accept(tab); }, () -> {
            View target = first();
            if (!panel.isInTouchMode() && target != null) target.requestFocus();
        });
        column.addView(tabs.view());
        page = new ControlCenterPage(context);
        column.addView(page.scroll(), new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1));
        footer = new LinearLayout(context);
        footer.setOrientation(LinearLayout.VERTICAL);
        footer.setPadding(edge, spacing, edge, edge);
        if (television) {
            footer.setClipChildren(false);
            footer.setClipToPadding(false);
        }
        exits = new ActionSheet.FooterBar(context, res.getDimensionPixelSize(R.dimen.control_center_gap));
        if (television) exits.setClipChildren(false);
        column.addView(footer, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT));
        frame = new ControlCenterFrame(context, panel, this);
        setContentView(frame);
        surface = new ControlCenterSurface(owner, panel, glass);
        View decor = owner.getWindow().getDecorView();
        float density = res.getDisplayMetrics().density;
        android.content.res.Configuration config = res.getConfiguration();
        decide(decor.getWidth() > 0 ? decor.getWidth() : Math.round(config.screenWidthDp * density),
                decor.getHeight() > 0 ? decor.getHeight() : Math.round(config.screenHeightDp * density));
        assemble();
    }

    // Where it sits in a window of this size, whether at compact width, and whether cards take the low height.
    private boolean decide(int width, int height) {
        Resources res = context.getResources();
        float density = res.getDisplayMetrics().density;
        float widthDp = width / density;
        float heightDp = height / density;
        String form = ViewportScaler.form(res.getConfiguration(), widthDp);
        String now = ControlCenterModel.placement(form, widthDp, heightDp);
        boolean tight = !television && (widthDp < 600f || heightDp < 480f);
        int nextHeightDp = Math.round(heightDp);
        boolean wasLow = ControlCenterCards.isLowWindow(context, windowHeightDp);
        boolean nowLow = ControlCenterCards.isLowWindow(context, nextHeightDp);
        boolean changed = !now.equals(placement) || tight != compact || nowLow != wasLow;
        placement = now;
        compact = tight;
        windowHeightDp = nextHeightDp;
        if (page != null) page.setWindowHeightDp(nextHeightDp);
        return changed;
    }

    private boolean isSheet() {
        return ControlCenterModel.SHEET.equals(placement);
    }

    // Always a single vertical column with the 4-pill top tab bar across every form factor; upright phone adds a grabber.
    private void assemble() {
        Resources res = context.getResources();
        float density = res.getDisplayMetrics().density;
        int edge = res.getDimensionPixelSize(R.dimen.stream_menu_edge);
        boolean sheet = isSheet();
        boolean low = ControlCenterCards.isLowWindow(context, windowHeightDp);
        panel.removeAllViews();
        panel.setOrientation(LinearLayout.VERTICAL);
        float r = res.getDimension(sheet ? R.dimen.nj_radius_sheet : R.dimen.nj_radius_panel);
        float[] radii = sheet ? new float[] {r, r, r, r, 0, 0, 0, 0} : new float[] {r, r, r, r, r, r, r, r};
        glass.setRadii(radii);
        int headerTop = low ? spacing : television ? Math.round(12 * density) : edge;
        int headerBottom = low ? 0 : television ? Math.round(4 * density) : spacing;
        LinearLayout.LayoutParams art = (LinearLayout.LayoutParams) header.cover.getLayoutParams();
        art.width = low ? Math.round(30 * density) : res.getDimensionPixelSize(R.dimen.stream_menu_cover_width);
        art.height = low ? Math.round(45 * density) : res.getDimensionPixelSize(R.dimen.stream_menu_cover_height);
        header.cover.setLayoutParams(art);
        header.header.setPaddingRelative(edge, headerTop, edge, headerBottom);
        tabs.setCompactChrome(low || television, edge, spacing);
        int footerTop = low ? Math.round(4 * density) : television ? Math.round(4 * density) : spacing;
        int footerBottom = low ? Math.round(6 * density) : television ? Math.round(8 * density) : edge;
        footer.setPadding(edge, footerTop, edge, footerBottom);
        if (sheet) ActionSheetRows.addGrabber(panel, context, spacing);
        panel.addView(column, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1));
        placeActions();
        frame.place(sheet, compact, television, radii, page.scroll());
    }

    /** The 4-pill top tab bar: the tabs that have something, in order, and the active one. */
    void setRail(List<String> shown, String selected) {
        modules = new ArrayList<>(shown);
        tabs.setTabs(shown, selected);
    }

    /** {@link ControlCenterModel#SHEET} or {@link ControlCenterModel#DOCK}. */
    public String placement() {
        return placement;
    }

    ControlCenterPage page() {
        return page;
    }

    ControlCenterFrame frame() {
        return frame;
    }

    /** The Control Center itself, inside its window. */
    View panel() {
        return panel;
    }

    /** The 4-pill top tab bar container view. */
    View tabBar() {
        return tabs.view();
    }

    /** A tab's pill in the top tab bar, or null when not shown. */
    MaterialButton railEntry(String tab) {
        return tabs.entry(tab);
    }

    /** The bumper hint cap flanking the top tab bar: forward (RB) or back (LB). */
    TextView hint(boolean forward) {
        return tabs.hint(forward);
    }

    ControlCenterSurface surface() {
        return surface;
    }

    /** The blur under the Control Center while it is open and blurred; null otherwise. */
    MenuBlurWindow blurWindow() {
        return surface.blurWindow();
    }

    /** A tab pill was chosen; LB/RB, triggers, tab arrows or a swipe asked for the next tab (true) or previous. */
    void setNavigation(Consumer<String> onSelect, Consumer<Boolean> onStep) {
        this.onSelect = onSelect;
        this.onStep = onStep;
    }

    /** Y and X card hotkeys: true when the key ran something. */
    public void setKeyHandler(IntPredicate handler) {
        keyHandler = handler;
    }

    /** Runs when the Control Center closes, however it closes. */
    public void setOnClosed(Runnable onClosed) {
        this.onClosed = onClosed;
    }

    /** Runs as the Control Center starts to close, its views still in their window: the focus is still where it was. */
    void setOnClosing(Runnable onClosing) {
        this.onClosing = onClosing;
    }

    @Override
    public void dismiss() {
        if (isShowing() && onClosing != null && android.os.Looper.myLooper() == android.os.Looper.getMainLooper()) {
            Runnable closing = onClosing;
            onClosing = null;
            closing.run();
        }
        super.dismiss();
    }

    /** While set, Back, Escape and B run {@code handler} instead of closing: a subpage hides the top tab bar. */
    public void setBackHandler(Runnable handler) {
        backHandler = handler;
        header.back.setVisibility(handler != null ? View.VISIBLE : View.GONE);
        tabs.view().setVisibility(handler != null ? View.GONE : View.VISIBLE);
    }

    public void setHeading(CharSequence title) {
        header.heading.setText(title);
        ViewCompat.setAccessibilityPaneTitle(panel, title);
    }

    CharSequence heading() {
        return header.heading.getText();
    }

    /** The compact live telemetry line under the title; null or empty for none. */
    public void setSubtitle(CharSequence text) {
        header.subtitle.setText(text);
        header.subtitle.setVisibility(text != null && text.length() > 0 ? View.VISIBLE : View.GONE);
    }

    public TextView subtitle() {
        return header.subtitle;
    }

    /** The game's cover beside the title; null for none. */
    public void setCover(android.graphics.Bitmap art) {
        header.cover.setImageBitmap(art);
        header.cover.setVisibility(art == null ? View.GONE : View.VISIBLE);
    }

    android.widget.ImageView cover() {
        return header.cover;
    }

    /** Shows the controller caps (including LB/RB on the tab bar); the buttons work either way. */
    void setCapsShown(boolean shown) {
        capsShown = shown;
        page.setCapsShown(shown);
        tabs.setCapsShown(shown);
    }

    /** The exit buttons keep their names even in landscape, where Return to stream becomes a play button. */
    MaterialButton setPrimary(CharSequence label) {
        boolean had = primary != null && primary.hasFocus();
        footer.removeAllViews();
        exits.removeAllViews();
        exitMarks.clear();
        primaryLabel = label;
        primary = ControlCenterCards.primary(context, label, capsShown ? "B" : null);
        primary.setOnClickListener(view -> dismiss());
        footer.addView(primary);
        footer.addView(exits);
        placeActions();
        if (had) primary.requestFocus();
        return primary;
    }

    private void placeActions() {
        if (primary == null) return;
        boolean inline = !isSheet() && ControlCenterCards.isLowWindow(context, windowHeightDp);
        Resources res = context.getResources();
        int gap = res.getDimensionPixelSize(R.dimen.control_center_gap);
        int touch = res.getDimensionPixelSize(R.dimen.nj_size_touch_min);
        int full = LinearLayout.LayoutParams.MATCH_PARENT, wrap = LinearLayout.LayoutParams.WRAP_CONTENT;
        footer.setOrientation(inline ? LinearLayout.HORIZONTAL : LinearLayout.VERTICAL);
        footer.setGravity(android.view.Gravity.CENTER_VERTICAL);
        footer.setBaselineAligned(false);
        primary.setText(inline ? null : primaryLabel);
        ViewCompat.setTooltipText(primary, inline ? primaryLabel : null);
        primary.setIconPadding(inline ? 0 : gap);
        int primaryPadH = inline ? 0 : gap * 2;
        primary.setPaddingRelative(primaryPadH, 0, primaryPadH, 0);
        primary.setLayoutParams(new LinearLayout.LayoutParams(inline ? touch : full, inline ? touch : wrap));
        LinearLayout.LayoutParams actions = new LinearLayout.LayoutParams(inline ? 0 : full, wrap, inline ? 1f : 0f);
        if (inline) actions.setMarginStart(gap);
        else actions.topMargin = television ? Math.round(6 * res.getDisplayMetrics().density) : gap;
        exits.setLayoutParams(actions);
        markExits();
    }

    /** A way out under Return to stream; {@code destructive} uses outlined soft-danger styling. */
    MaterialButton addExit(int icon, CharSequence label, boolean destructive, String hotkey) {
        MaterialButton button = ActionSheetRows.addFooterAction(context, exits, icon, label, destructive, hotkey, spacing,
                capsShown, television);
        int touch = context.getResources().getDimensionPixelSize(R.dimen.nj_size_touch_min);
        button.setMinHeight(touch);
        button.setMinimumHeight(touch);
        exitMarks.put(button, icon);
        markExits();
        return button;
    }

    private void markExits() {
        boolean marks = !compact || isSheet();
        for (Map.Entry<MaterialButton, Integer> exit : exitMarks.entrySet()) {
            if (!marks) exit.getKey().setIcon(null);
            else if (exit.getKey().getIcon() == null) exit.getKey().setIconResource(exit.getValue());
        }
    }

    /** Return to stream. */
    MaterialButton primary() {
        return primary;
    }

    /** The ways out, in order. */
    ViewGroup exits() {
        return exits;
    }

    /** Where the focus goes when the Control Center opens, such as the card it was on when it closed; null for the first. */
    void setStartFocus(View view) {
        startFocus = view;
    }

    private View start() {
        if (startFocus != null && startFocus.isAttachedToWindow() && startFocus.isShown()) return startFocus;
        return first();
    }

    private View first() {
        return page.firstAction() != null ? page.firstAction() : primary;
    }

    /**
     * Opened by a controller after a touch: the window leaves touch mode and the starting card shows focus at once.
     */
    public void focusFirstActionFromController() {
        panel.post(() -> {
            View start = start();
            if (start != null && isShowing()) start.requestFocusFromTouch();
        });
    }

    /** Moves D-pad and keyboard focus to the page's first card or row, as when a page opens. */
    public void focusFirstAction() {
        View first = first();
        if (!panel.isInTouchMode() && first != null) first.requestFocus();
    }

    boolean railFocused() {
        return tabs.isFocused(getCurrentFocus());
    }

    /** Puts the focus on the selected tab's pill. */
    void focusRail() {
        tabs.focusSelected(panel);
    }

    @Override
    public void show() {
        if (isShowing()) return;
        surface.open();
        try {
            super.show();
        } catch (RuntimeException e) {
            surface.close();
            throw e;
        }
        View start = start();
        if (!panel.isInTouchMode() && start != null) start.requestFocus();
        panel.post(() -> {
            View now = start();
            if (!panel.isInTouchMode() && isShowing() && panel.findFocus() == null && now != null) now.requestFocus();
        });
    }

    @Override
    protected void onStop() {
        super.onStop();
        surface.close();
        if (onClosed != null) onClosed.run();
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        if (!hasFocus) {
            dpadEchoes.reset();
            held = 0;
            chordArmed = guideDown = false;
            triggerKey[0] = triggerKey[1] = false;
        }
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus && !focusPlaced) {
            focusPlaced = true;
            View start = start();
            if (!owner.getWindow().getDecorView().isInTouchMode() && panel.findFocus() == null && start != null) {
                start.requestFocusFromTouch();
            }
        }
    }

    @Override
    public void onBackPressed() {
        Haptics.feedback(panel, Haptics.Event.BACK);
        if (backHandler != null) backHandler.run();
        else dismiss();
    }

    @Override
    public void onOutsideTap() {
        cancel();
    }

    @Override
    public void onDraggedAway() {
        if (getWindow() != null) getWindow().setWindowAnimations(0);
        cancel();
    }

    @Override
    public void onSwipe(boolean forward) {
        step(forward);
    }

    @Override
    public void onPanelMoved() {
        if (surface != null) surface.place();
    }

    @Override
    public void onResized(int width, int height) {
        if (!decide(width, height)) return;
        panel.post(() -> {
            View focus = getCurrentFocus();
            boolean onTabs = railFocused();
            surface.bake();
            assemble();
            if (onTabs) focusRail();
            else if (focus != null && focus.isAttachedToWindow()) focus.requestFocus();
        });
    }

    private void step(boolean forward) {
        if (onStep == null || modules.size() < 2) return;
        Haptics.feedback(panel, Haptics.Event.FOCUS_TICK);
        onStep.accept(forward);
    }

    private void padSeen(int vendor) {
        if (vendor != padVendor) {
            padVendor = vendor;
            tabs.setPadVendor(vendor);
        }
        if (!capsShown) {
            capsShown = true;
            tabs.setCapsShown(true);
            page.setCapsShown(true);
            if (primary != null && primaryLabel != null) {
                primary.setContentDescription(primaryLabel + ", B");
            }
            for (int i = 0; i < exits.getChildCount(); i++) {
                View child = exits.getChildAt(i);
                if (child instanceof TileGrid.Tile) {
                    TileGrid.Tile tile = (TileGrid.Tile) child;
                    tile.setCapShown(true);
                    if (tile.hotkey() != null && tile.getText() != null) {
                        tile.setContentDescription(tile.getText() + ", " + tile.hotkey());
                    }
                }
            }
        }
    }

    // "Buttons to show/hide the Control Center": Start+Select+LB+RB is the chord below, as before the setting;
    // another chosen combo's buttons go through the gate (nightjar-policy menu_combo); none when Unset.
    private boolean builtInChord = true;
    private int menuCombo;
    private final int[] menuComboGate = new int[4];

    /**
     * The chosen Control Center combo as button flags (NightjarInputJni.menuComboMask), which closes the Control
     * Center: Start+Select+LB+RB works as it always has, another one's buttons do nothing here on the way; 0 for none.
     */
    public void setMenuCombo(int mask) {
        builtInChord = mask == com.limelight.nvstream.jni.NightjarInputJni.menuComboMask("start_select_lb_rb", "off");
        menuCombo = builtInChord ? 0 : mask;
        java.util.Arrays.fill(menuComboGate, 0);
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        if (event.getAction() == KeyEvent.ACTION_DOWN) {
            InputSource source = InputSource.of(event);
            if (source != null) InputSource.remember(source);
            if (source == InputSource.PAD) padSeen(InputSource.vendorOf(event));
        }
        if (menuCombo != 0 && fromController(event)) {
            int bit = com.limelight.nvstream.jni.NightjarInputJni.quitButtonFlag(event.getKeyCode());
            if (bit != 0) {
                if (event.getRepeatCount() > 0) {
                    if ((menuComboGate[1] & bit) != 0) return true;
                } else if (event.getAction() == KeyEvent.ACTION_DOWN || event.getAction() == KeyEvent.ACTION_UP) {
                    int step = com.limelight.nvstream.jni.NightjarInputJni.menuComboGateStep(menuComboGate, bit,
                            event.getAction() == KeyEvent.ACTION_DOWN, menuCombo);
                    if (step == 1) return true;
                    if (step == 3) {
                        dismiss();
                        return true;
                    }
                    // A combo button held back on its press runs now, as a whole press; not when the release
                    // was cancelled (focus taken, the pad gone), which never let go of it here.
                    if (step == 2 && event.isCanceled()) return true;
                    if (step == 2) {
                        KeyEvent press = KeyEvent.changeAction(event, KeyEvent.ACTION_DOWN);
                        if (!steer(press.getKeyCode(), press)) super.dispatchKeyEvent(press);
                    }
                }
            }
        }
        return dpadEchoes.drop(event) || steer(event.getKeyCode(), event) || super.dispatchKeyEvent(event);
    }

    // Real controller keys; the USB driver's keys come already gated (UsbInputStates::steer_menu_with_triggers).
    private static boolean fromController(KeyEvent event) {
        int source = event.getSource();
        return (source & android.view.InputDevice.SOURCE_GAMEPAD) == android.view.InputDevice.SOURCE_GAMEPAD
                || (source & android.view.InputDevice.SOURCE_JOYSTICK) == android.view.InputDevice.SOURCE_JOYSTICK;
    }

    private static int chordBit(int key) {
        switch (key) {
            case KeyEvent.KEYCODE_BUTTON_START: return START;
            case KeyEvent.KEYCODE_BUTTON_SELECT: return SELECT;
            case KeyEvent.KEYCODE_BUTTON_L1: return LB;
            case KeyEvent.KEYCODE_BUTTON_R1: return RB;
            default: return 0;
        }
    }

    // Keys handled by the Control Center: LB/RB and LT/RT step across the 4 top tabs; Y/X invoke bound hotkeys.
    private boolean steer(int key, KeyEvent event) {
        boolean down = event.getAction() == KeyEvent.ACTION_DOWN, up = event.getAction() == KeyEvent.ACTION_UP;
        boolean first = down && event.getRepeatCount() == 0;
        if (key == KeyEvent.KEYCODE_ESCAPE || key == KeyEvent.KEYCODE_BUTTON_B) {
            if (!event.hasNoModifiers()) return false;
            if (up && !event.isCanceled()) onBackPressed();
            return true;
        }
        if (key == KeyEvent.KEYCODE_BUTTON_L2 || key == KeyEvent.KEYCODE_BUTTON_R2) {
            int side = key == KeyEvent.KEYCODE_BUTTON_R2 ? 1 : 0;
            if (first) pull(side, true, true);
            else if (up) pull(side, true, false);
            return true;
        }
        if (key == KeyEvent.KEYCODE_BUTTON_MODE) {
            if (first) guideDown = true;
            else if (up) {
                boolean close = guideDown && !event.isCanceled();
                guideDown = false;
                if (close) dismiss();
            }
            return true;
        }
        int bit = chordBit(key);
        if (bit != 0) {
            boolean chording = (held & (START | SELECT)) != 0;
            if (first) {
                held |= bit;
                // Another chosen menu combo, or Unset, replaces the built-in chord (setMenuCombo).
                if (held == CHORD && builtInChord) chordArmed = true;
            } else if (up) {
                held &= ~bit;
                if (chordArmed && held == 0) {
                    chordArmed = false;
                    dismiss();
                    return true;
                }
            }
            if ((bit == LB || bit == RB) && (chording || chordArmed)) return true;
        }
        if (keyHandler != null && event.hasNoModifiers()) {
            if (down) {
                if (event.getRepeatCount() > 0 ? handledKeys.contains(key) : keyHandler.test(key)) {
                    handledKeys.add(key);
                    return true;
                }
            } else if (up && handledKeys.remove(key)) {
                return true;
            }
        }
        if (railFocused() && tabs.onKey(panel, key, down, first, this::step)) return true;
        return UiNavigation.swallowsPadY(key, getCurrentFocus());
    }

    private void pull(int side, boolean key, boolean pressed) {
        boolean was = triggerKey[side] || Boolean.TRUE.equals(triggerAxis[side]);
        if (key) triggerKey[side] = pressed;
        else triggerAxis[side] = pressed;
        if (pressed && !was) step(side == 1);
    }

    @Override
    public boolean dispatchGenericMotionEvent(MotionEvent event) {
        if ((event.getSource() & InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
                && event.getActionMasked() == MotionEvent.ACTION_MOVE) {
            axis(0, Math.max(event.getAxisValue(MotionEvent.AXIS_LTRIGGER), event.getAxisValue(MotionEvent.AXIS_BRAKE)));
            axis(1, Math.max(event.getAxisValue(MotionEvent.AXIS_RTRIGGER), event.getAxisValue(MotionEvent.AXIS_GAS)));
        }
        return super.dispatchGenericMotionEvent(event);
    }

    private void axis(int side, float value) {
        if (triggerAxis[side] == null) {
            triggerAxis[side] = value >= 0.5f;
        } else if (value >= 0.5f && !triggerAxis[side]) {
            pull(side, false, true);
        } else if (value <= 0.25f && triggerAxis[side]) {
            pull(side, false, false);
        }
    }

    @Override
    public boolean dispatchTouchEvent(MotionEvent event) {
        if (event.getActionMasked() == MotionEvent.ACTION_DOWN) {
            InputSource source = InputSource.of(event);
            if (source != null) InputSource.remember(source);
        }
        return super.dispatchTouchEvent(event);
    }
}
