/** Compact inline workspace panel for an authenticated Nightjar Work owner. */
package com.limelight.workstation;

import android.annotation.SuppressLint;
import android.content.Context;
import android.content.res.ColorStateList;
import android.content.res.Resources;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.StateListDrawable;
import android.os.Build;
import android.os.Parcelable;
import android.text.Editable;
import android.text.InputType;
import android.text.TextUtils;
import android.text.TextWatcher;
import android.util.SparseArray;
import android.util.TypedValue;
import android.view.ContextThemeWrapper;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.inputmethod.EditorInfo;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.TextView;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;
import androidx.appcompat.content.res.AppCompatResources;
import androidx.appcompat.widget.AppCompatEditText;
import androidx.core.content.ContextCompat;
import androidx.core.view.AccessibilityDelegateCompat;
import androidx.core.view.ViewCompat;
import androidx.core.view.accessibility.AccessibilityNodeInfoCompat;
import androidx.core.widget.TextViewCompat;

import com.google.android.material.button.MaterialButton;
import com.google.android.material.color.MaterialColors;
import com.limelight.R;
import com.limelight.ui.AppTheme;
import com.limelight.ui.GlassForm;
import com.limelight.ui.GlassPanelDrawable;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Objects;
import java.util.Set;

/**
 * Responsive, accessible inline panel that renders the shared Rust workspace view snapshot and
 * emits bounded user action envelopes. All business rules, permissions, sync state, and validation
 * stay in the shared Rust policy; this view holds only transient inline edit state that never
 * survives version changes, hiding, detaching, or process state saving.
 */
@SuppressLint("ViewConstructor")
public class WorkspacePanel extends LinearLayout {
    /** Receives user actions encoded as {@code {"version": ..., "action": {"op": ...}}}. */
    @FunctionalInterface
    public interface Listener {
        void onAction(@NonNull JSONObject action);
    }

    private static final String STATE_READY = "ready";
    private static final String STATE_LOADING = "loading";
    private static final String STATE_SAVING = "saving";
    private static final String STATE_RETRY = "retry";
    private static final String STATE_CONFLICT = "conflict";
    private static final String STATE_FAILED = "failed";

    private static final String TEMPLATE_DEVELOPMENT = "development";
    private static final String TEMPLATE_OFFICE = "office";
    private static final String TEMPLATE_CREATIVE = "creative";
    private static final String TEMPLATE_GENERAL = "general";
    private static final String[] TEMPLATES = {
            TEMPLATE_DEVELOPMENT,
            TEMPLATE_OFFICE,
            TEMPLATE_CREATIVE,
            TEMPLATE_GENERAL
    };

    private static final String OP_REFRESH = "refresh";
    private static final String OP_RETRY = "retry";
    private static final String OP_SAVE = "save";
    private static final String OP_RENAME = "rename";
    private static final String OP_UPDATE = "update";
    private static final String OP_DELETE = "delete";
    private static final String OP_RESTORE = "restore";
    private static final String OP_AUTOSAVE = "autosave";

    private enum InlineMode {
        NONE,
        SAVE_NEW,
        RENAME,
        CONFIRM_UPDATE,
        CONFIRM_RESTORE,
        CONFIRM_DELETE,
        CONFIRM_AUTOSAVE
    }

    private enum Capability {
        NONE,
        SAVE,
        UPDATE,
        RESTORE
    }

    private enum FocusKind {
        NONE,
        INLINE_INPUT,
        INLINE_CANCEL,
        SAVE_WORKSPACE_BUTTON,
        ENTRY_RESTORE,
        ENTRY_UPDATE,
        ENTRY_RENAME,
        ENTRY_DELETE,
        ENTRY_AUTOSAVE
    }

    private static final class FocusTarget {
        final FocusKind kind;
        @Nullable final String entryKey;

        FocusTarget(FocusKind kind, @Nullable String entryKey) {
            this.kind = kind;
            this.entryKey = entryKey;
        }
    }

    private static final class Entry {
        final String key;
        final String name;
        final String template;
        final long apps;
        final long displays;
        final boolean autosave;

        Entry(String key, String name, String template, long apps, long displays, boolean autosave) {
            this.key = key;
            this.name = name;
            this.template = template;
            this.apps = apps;
            this.displays = displays;
            this.autosave = autosave;
        }

        @Override
        public boolean equals(Object o) {
            if (this == o) return true;
            if (!(o instanceof Entry)) return false;
            Entry other = (Entry) o;
            return apps == other.apps
                    && displays == other.displays
                    && autosave == other.autosave
                    && key.equals(other.key)
                    && name.equals(other.name)
                    && template.equals(other.template);
        }

        @Override
        public int hashCode() {
            return Objects.hash(key, name, template, apps, displays, autosave);
        }
    }

    private static final class ViewSnapshot {
        final String version;
        final String state;
        final boolean canSave;
        final boolean canUpdate;
        final boolean canRestore;
        final List<Entry> entries;

        ViewSnapshot(String version, String state, boolean canSave, boolean canUpdate,
                     boolean canRestore, List<Entry> entries) {
            this.version = version;
            this.state = state;
            this.canSave = canSave;
            this.canUpdate = canUpdate;
            this.canRestore = canRestore;
            this.entries = Collections.unmodifiableList(entries);
        }

        @Nullable
        Entry findEntry(@Nullable String key) {
            if (key == null || key.isEmpty()) return null;
            for (Entry entry : entries) {
                if (entry.key.equals(key)) return entry;
            }
            return null;
        }

        @Override
        public boolean equals(Object o) {
            if (this == o) return true;
            if (!(o instanceof ViewSnapshot)) return false;
            ViewSnapshot other = (ViewSnapshot) o;
            return canSave == other.canSave
                    && canUpdate == other.canUpdate
                    && canRestore == other.canRestore
                    && version.equals(other.version)
                    && state.equals(other.state)
                    && entries.equals(other.entries);
        }

        @Override
        public int hashCode() {
            return Objects.hash(version, state, canSave, canUpdate, canRestore, entries);
        }
    }

    @Nullable private final Listener listener;
    private final WrapLayout headerContainer;
    private final ScrollView bodyScroll;
    private final LinearLayout bodyContainer;
    private final int touchTargetPx;
    private final int spaceXs;
    private final int spaceS;
    private final int spaceM;
    private final int spaceL;

    @Nullable private ViewSnapshot current;
    private int renderEpoch;
    private int uiGeneration;
    private InlineMode inlineMode = InlineMode.NONE;
    @Nullable private String inlineKey;
    private String draftName = "";
    private String draftTemplate = TEMPLATE_GENERAL;
    @Nullable private EditText activeInput;

    public WorkspacePanel(@NonNull Context context, @Nullable Listener listener) {
        super(themedContext(context));
        this.listener = listener;

        Context ctx = getContext();
        Resources res = ctx.getResources();
        touchTargetPx = Math.max(res.getDimensionPixelSize(R.dimen.touch_target),
                res.getDimensionPixelSize(R.dimen.home_destination_height));
        spaceXs = res.getDimensionPixelSize(R.dimen.nj_space_xs);
        spaceS = res.getDimensionPixelSize(R.dimen.nj_space_s);
        spaceM = res.getDimensionPixelSize(R.dimen.nj_space_m);
        spaceL = res.getDimensionPixelSize(R.dimen.nj_space_l);

        boolean television = GlassForm.of(ctx) == GlassForm.TELEVISION;
        int panelPad = spaceM;

        setOrientation(VERTICAL);
        setClickable(true);
        setFocusable(false);
        setDescendantFocusability(FOCUS_AFTER_DESCENDANTS);
        setSaveEnabled(false);
        setSaveFromParentEnabled(false);
        setClipToPadding(false);
        setClipChildren(false);
        setPadding(panelPad, panelPad, panelPad, panelPad);
        setBackground(GlassPanelDrawable.dialog(ctx));
        ViewCompat.setAccessibilityPaneTitle(this, ctx.getString(R.string.ws_title));

        // Keep the title and actions together on a TV. Narrow screens and larger labels
        // can move the action group intact to the next line.
        headerContainer = new WrapLayout(ctx, spaceL, spaceS);
        headerContainer.alignLastToEnd = true;
        addView(headerContainer, new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT));

        bodyScroll = new ScrollView(ctx);
        bodyScroll.setFillViewport(false);
        bodyScroll.setFocusable(false);
        bodyScroll.setFocusableInTouchMode(false);
        bodyScroll.setSaveEnabled(false);
        bodyScroll.setSaveFromParentEnabled(false);
        bodyScroll.setClipToPadding(false);
        bodyScroll.setClipChildren(false);
        LayoutParams scrollParams = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
        scrollParams.topMargin = television ? spaceS : spaceM;
        addView(bodyScroll, scrollParams);

        bodyContainer = new LinearLayout(ctx);
        bodyContainer.setOrientation(VERTICAL);
        bodyContainer.setClipToPadding(false);
        bodyContainer.setClipChildren(false);
        bodyContainer.setSaveEnabled(false);
        bodyContainer.setSaveFromParentEnabled(false);
        bodyScroll.addView(bodyContainer,
                new ScrollView.LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT));

        super.setVisibility(View.GONE);
    }

    private static Context themedContext(@NonNull Context context) {
        TypedValue tv = new TypedValue();
        if (context.getTheme() != null
                && context.getTheme().resolveAttribute(R.attr.glassDetailCardFill, tv, true)) {
            return context;
        }
        return new ContextThemeWrapper(context, R.style.AppTheme);
    }

    /**
     * Renders the latest shared Rust workspace view snapshot. Passing {@code null} or an invalid
     * snapshot immediately clears all content and hides the panel. Any version change discards
     * active inline edits and confirmations.
     */
    public void render(@Nullable JSONObject view) {
        ViewSnapshot parsed = parseView(view);
        if (parsed == null) {
            clear();
            return;
        }
        boolean versionChanged = current == null || !current.version.equals(parsed.version);
        if (!versionChanged && current.equals(parsed) && getVisibility() == View.VISIBLE) {
            return;
        }
        renderEpoch++;
        current = parsed;
        if (versionChanged || !STATE_READY.equals(parsed.state)) {
            clearInlineState();
        } else {
            pruneInvalidInlineState(parsed);
        }
        super.setVisibility(View.VISIBLE);
        rebuildUi(null);
    }

    /** A retryable interruption still has a visible panel, but no live connection. */
    public boolean isInterrupted() {
        return current != null && STATE_RETRY.equals(current.state);
    }

    /** Immediately clears all rendered entries, transient inline edits, and hides the panel. */
    public void clear() {
        renderEpoch++;
        uiGeneration++;
        clearInlineState();
        current = null;
        headerContainer.removeAllViews();
        bodyContainer.removeAllViews();
        super.setVisibility(View.GONE);
    }

    @Override
    public void setVisibility(int visibility) {
        super.setVisibility(visibility);
        if (visibility != View.VISIBLE && inlineMode != InlineMode.NONE) {
            clearInlineState();
            if (current != null) {
                rebuildUi(null);
            }
        }
    }

    @Override
    protected void onDetachedFromWindow() {
        super.onDetachedFromWindow();
        if (inlineMode != InlineMode.NONE) {
            clearInlineState();
            if (current != null) {
                rebuildUi(null);
            }
        }
    }

    @Override
    protected void onWindowVisibilityChanged(int visibility) {
        super.onWindowVisibilityChanged(visibility);
        if (visibility != View.VISIBLE && inlineMode != InlineMode.NONE) {
            clearInlineState();
            if (current != null) {
                rebuildUi(null);
            }
        }
    }

    @Override
    protected void dispatchSaveInstanceState(SparseArray<Parcelable> container) {
        // Never save local workspace drafts or inline state into instance state.
    }

    @Override
    protected void dispatchRestoreInstanceState(SparseArray<Parcelable> container) {
        // Never restore local workspace drafts or inline state.
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        if (inlineMode != InlineMode.NONE
                && (event.getKeyCode() == KeyEvent.KEYCODE_ESCAPE
                || event.getKeyCode() == KeyEvent.KEYCODE_BACK)) {
            if (event.getAction() == KeyEvent.ACTION_DOWN) {
                return true;
            }
            if (event.getAction() == KeyEvent.ACTION_UP && !event.isCanceled()) {
                cancelInlineEdit();
                return true;
            }
        }
        return super.dispatchKeyEvent(event);
    }

    @Override
    protected void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
        if (getVisibility() == View.GONE || MeasureSpec.getMode(heightMeasureSpec) == MeasureSpec.UNSPECIFIED) {
            super.onMeasure(widthMeasureSpec, heightMeasureSpec);
            return;
        }
        int availHeight = MeasureSpec.getSize(heightMeasureSpec);
        int vertPad = getPaddingTop() + getPaddingBottom();
        int horizPad = getPaddingLeft() + getPaddingRight();
        int innerAvailHeight = Math.max(0, availHeight - vertPad);

        int maxWidth = 0;
        LayoutParams headerLp = (LayoutParams) headerContainer.getLayoutParams();
        int headerMarginsH = headerLp.leftMargin + headerLp.rightMargin;
        int headerMarginsV = headerLp.topMargin + headerLp.bottomMargin;
        int headerWidthSpec = getChildMeasureSpec(widthMeasureSpec, horizPad + headerMarginsH, headerLp.width);
        headerContainer.measure(headerWidthSpec, MeasureSpec.makeMeasureSpec(innerAvailHeight, MeasureSpec.AT_MOST));
        int headerTotalH = headerContainer.getMeasuredHeight() + headerMarginsV;
        maxWidth = Math.max(maxWidth, headerContainer.getMeasuredWidth() + headerMarginsH);

        LayoutParams bodyLp = (LayoutParams) bodyScroll.getLayoutParams();
        int bodyMarginsH = bodyLp.leftMargin + bodyLp.rightMargin;
        int bodyMarginsV = bodyLp.topMargin + bodyLp.bottomMargin;
        int remainingHeight = Math.max(0, innerAvailHeight - headerTotalH - bodyMarginsV);
        int bodyWidthSpec = getChildMeasureSpec(widthMeasureSpec, horizPad + bodyMarginsH, bodyLp.width);
        bodyScroll.measure(bodyWidthSpec, MeasureSpec.makeMeasureSpec(remainingHeight, MeasureSpec.AT_MOST));
        int bodyTotalH = bodyScroll.getMeasuredHeight() + bodyMarginsV;
        maxWidth = Math.max(maxWidth, bodyScroll.getMeasuredWidth() + bodyMarginsH);

        int desiredWidth = maxWidth + horizPad;
        int desiredHeight = vertPad + headerTotalH + bodyTotalH;
        setMeasuredDimension(
                resolveSize(desiredWidth, widthMeasureSpec),
                resolveSize(desiredHeight, heightMeasureSpec));
    }

    private void clearInlineState() {
        inlineMode = InlineMode.NONE;
        inlineKey = null;
        draftName = "";
        draftTemplate = TEMPLATE_GENERAL;
        EditText input = activeInput;
        activeInput = null;
        if (input != null) {
            input.setText("");
        }
    }

    private void pruneInvalidInlineState(@NonNull ViewSnapshot snapshot) {
        switch (inlineMode) {
            case SAVE_NEW:
                if (!snapshot.canSave) clearInlineState();
                break;
            case RENAME:
            case CONFIRM_DELETE:
                if (snapshot.findEntry(inlineKey) == null) clearInlineState();
                break;
            case CONFIRM_UPDATE:
                if (!snapshot.canUpdate || snapshot.findEntry(inlineKey) == null) clearInlineState();
                break;
            case CONFIRM_RESTORE:
                if (!snapshot.canRestore || snapshot.findEntry(inlineKey) == null) clearInlineState();
                break;
            case CONFIRM_AUTOSAVE: {
                Entry autosaveEntry = snapshot.findEntry(inlineKey);
                if (!snapshot.canUpdate || autosaveEntry == null || autosaveEntry.autosave) {
                    clearInlineState();
                }
                break;
            }
            case NONE:
            default:
                break;
        }
    }

    private void cancelInlineEdit(int expectedUiGen) {
        if (expectedUiGen != uiGeneration) return;
        cancelInlineEdit();
    }

    private void cancelInlineEdit() {
        FocusTarget restoreTarget = cancelFocusTarget(inlineMode, inlineKey);
        clearInlineState();
        if (current != null) {
            rebuildUi(restoreTarget);
        }
    }

    @Nullable
    private static FocusTarget cancelFocusTarget(InlineMode mode, @Nullable String key) {
        switch (mode) {
            case SAVE_NEW:
                return new FocusTarget(FocusKind.SAVE_WORKSPACE_BUTTON, null);
            case RENAME:
                return new FocusTarget(FocusKind.ENTRY_RENAME, key);
            case CONFIRM_UPDATE:
                return new FocusTarget(FocusKind.ENTRY_UPDATE, key);
            case CONFIRM_RESTORE:
                return new FocusTarget(FocusKind.ENTRY_RESTORE, key);
            case CONFIRM_DELETE:
                return new FocusTarget(FocusKind.ENTRY_DELETE, key);
            case CONFIRM_AUTOSAVE:
                return new FocusTarget(FocusKind.ENTRY_AUTOSAVE, key);
            case NONE:
            default:
                return null;
        }
    }

    private void rebuildUi(@Nullable FocusTarget focusTarget) {
        uiGeneration++;
        EditText previousInput = activeInput;
        activeInput = null;
        if (previousInput != null && inlineMode != InlineMode.SAVE_NEW && inlineMode != InlineMode.RENAME) {
            previousInput.setText("");
        }
        headerContainer.removeAllViews();
        bodyContainer.removeAllViews();

        ViewSnapshot snapshot = current;
        if (snapshot == null) {
            return;
        }

        final int boundUiGen = uiGeneration;
        Context ctx = getContext();
        final View[] pendingFocus = new View[1];

        TextView title = new TextView(ctx);
        title.setText(R.string.ws_title);
        TextViewCompat.setTextAppearance(title, R.style.TextAppearance_Nightjar_Title);
        title.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurface));
        title.setFocusable(false);
        ViewCompat.setAccessibilityHeading(title, true);
        headerContainer.addView(title);

        if (STATE_READY.equals(snapshot.state)) {
            WrapLayout headerActions = new WrapLayout(ctx, spaceS, spaceS);
            headerContainer.addView(headerActions);

            if (snapshot.canSave) {
                MaterialButton saveWorkspaceBtn = createPrimaryButton(ctx.getString(R.string.ws_save_workspace));
                saveWorkspaceBtn.setOnClickListener(v -> {
                    if (boundUiGen != uiGeneration || current == null
                            || !snapshot.version.equals(current.version)
                            || !STATE_READY.equals(current.state) || !current.canSave) {
                        return;
                    }
                    if (inlineMode == InlineMode.SAVE_NEW) {
                        cancelInlineEdit(boundUiGen);
                    } else {
                        clearInlineState();
                        inlineMode = InlineMode.SAVE_NEW;
                        draftName = "";
                        draftTemplate = TEMPLATE_GENERAL;
                        rebuildUi(new FocusTarget(FocusKind.INLINE_INPUT, null));
                    }
                });
                headerActions.addView(saveWorkspaceBtn);
                if (matchesFocus(focusTarget, FocusKind.SAVE_WORKSPACE_BUTTON, null)) {
                    pendingFocus[0] = saveWorkspaceBtn;
                }
            }

            MaterialButton refreshBtn = createTonalButton(ctx.getString(R.string.ws_refresh));
            refreshBtn.setOnClickListener(v -> emitSimpleAction(boundUiGen, snapshot.version, STATE_READY, OP_REFRESH));
            headerActions.addView(refreshBtn);

            if (inlineMode == InlineMode.SAVE_NEW && snapshot.canSave) {
                bodyContainer.addView(buildSaveFormCard(boundUiGen, snapshot, focusTarget, pendingFocus),
                        cardMarginParams(spaceS));
            }

            if (snapshot.entries.isEmpty()) {
                bodyContainer.addView(buildEmptyCard(), cardMarginParams(0));
            } else {
                for (int i = 0; i < snapshot.entries.size(); i++) {
                    Entry entry = snapshot.entries.get(i);
                    int bottom = (i + 1 < snapshot.entries.size()) ? spaceS : 0;
                    bodyContainer.addView(buildEntryCard(boundUiGen, snapshot, entry, focusTarget, pendingFocus),
                            cardMarginParams(bottom));
                }
            }
        } else {
            bodyContainer.addView(buildStatusCard(boundUiGen, snapshot), cardMarginParams(0));
        }

        if (pendingFocus[0] != null) {
            pendingFocus[0].requestFocus();
        }
    }

    private LayoutParams cardMarginParams(int bottomMargin) {
        LayoutParams params = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
        params.bottomMargin = bottomMargin;
        return params;
    }

    private LinearLayout buildStatusCard(int boundUiGen, @NonNull ViewSnapshot snapshot) {
        Context ctx = getContext();
        LinearLayout card = createCard();
        boolean busy = STATE_LOADING.equals(snapshot.state) || STATE_SAVING.equals(snapshot.state);

        LinearLayout row = new LinearLayout(ctx);
        row.setOrientation(HORIZONTAL);
        row.setGravity(Gravity.CENTER_VERTICAL);
        card.addView(row, new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT));

        if (busy) {
            ProgressBar spinner = new ProgressBar(ctx);
            spinner.setIndeterminate(true);
            spinner.setFocusable(false);
            spinner.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
            int spinnerSize = spaceL + spaceS;
            LayoutParams spinnerParams = new LayoutParams(spinnerSize, spinnerSize);
            spinnerParams.setMarginEnd(spaceM);
            row.addView(spinner, spinnerParams);
        }

        TextView message = new TextView(ctx);
        message.setText(statusMessageRes(snapshot.state));
        TextViewCompat.setTextAppearance(message, R.style.TextAppearance_Nightjar_Body);
        message.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurface));
        ViewCompat.setAccessibilityLiveRegion(message, ViewCompat.ACCESSIBILITY_LIVE_REGION_POLITE);
        row.addView(message, new LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f));

        if (STATE_RETRY.equals(snapshot.state)) {
            MaterialButton retryBtn = createPrimaryButton(ctx.getString(R.string.ws_retry));
            retryBtn.setOnClickListener(v -> emitSimpleAction(boundUiGen, snapshot.version, STATE_RETRY, OP_RETRY));
            LayoutParams btnParams = new LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT);
            btnParams.topMargin = spaceM;
            card.addView(retryBtn, btnParams);
        } else if (STATE_CONFLICT.equals(snapshot.state) || STATE_FAILED.equals(snapshot.state)) {
            MaterialButton refreshBtn = createPrimaryButton(ctx.getString(R.string.ws_refresh));
            refreshBtn.setOnClickListener(v -> emitSimpleAction(boundUiGen, snapshot.version, snapshot.state, OP_REFRESH));
            LayoutParams btnParams = new LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT);
            btnParams.topMargin = spaceM;
            card.addView(refreshBtn, btnParams);
        }

        return card;
    }

    private LinearLayout buildEmptyCard() {
        Context ctx = getContext();
        LinearLayout card = createCard();
        TextView empty = new TextView(ctx);
        empty.setText(R.string.ws_empty);
        TextViewCompat.setTextAppearance(empty, R.style.TextAppearance_Nightjar_Body);
        empty.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurfaceVariant));
        card.addView(empty, new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT));
        return card;
    }

    private LinearLayout buildSaveFormCard(int boundUiGen,
                                           @NonNull ViewSnapshot snapshot,
                                           @Nullable FocusTarget focusTarget,
                                           View[] pendingFocus) {
        Context ctx = getContext();
        LinearLayout card = createCard();

        TextView heading = new TextView(ctx);
        heading.setText(R.string.ws_save_workspace);
        TextViewCompat.setTextAppearance(heading, R.style.TextAppearance_Nightjar_Label);
        heading.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurface));
        card.addView(heading, new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT));

        EditText input = createNameInput(ctx.getString(R.string.ws_name), draftName);
        activeInput = input;
        LayoutParams inputParams = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
        inputParams.topMargin = spaceS;
        card.addView(input, inputParams);

        WrapLayout templatesRow = new WrapLayout(ctx, spaceS, spaceXs);
        LayoutParams templatesParams = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
        templatesParams.topMargin = spaceS;
        card.addView(templatesRow, templatesParams);

        List<TextView> chips = new ArrayList<>(TEMPLATES.length);
        for (String template : TEMPLATES) {
            TextView chip = createTemplateChip(template, template.equals(draftTemplate));
            chips.add(chip);
            chip.setOnClickListener(v -> {
                if (boundUiGen != uiGeneration || current == null
                        || !snapshot.version.equals(current.version)
                        || inlineMode != InlineMode.SAVE_NEW) {
                    return;
                }
                draftTemplate = template;
                for (int i = 0; i < TEMPLATES.length; i++) {
                    chips.get(i).setSelected(TEMPLATES[i].equals(draftTemplate));
                }
            });
            templatesRow.addView(chip);
        }

        WrapLayout buttons = new WrapLayout(ctx, spaceS, spaceS);
        LayoutParams buttonsParams = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
        buttonsParams.topMargin = spaceS;
        card.addView(buttons, buttonsParams);

        MaterialButton cancelBtn = createTextButton(ctx.getString(R.string.ws_cancel));
        cancelBtn.setOnClickListener(v -> cancelInlineEdit(boundUiGen));
        buttons.addView(cancelBtn);

        MaterialButton saveBtn = createPrimaryButton(ctx.getString(R.string.ws_save));
        Runnable submit = () -> {
            if (activeInput != input || boundUiGen != uiGeneration) return;
            String trimmed = input.getText() == null ? "" : input.getText().toString().trim();
            if (!validName(trimmed)) return;
            JSONObject body = new JSONObject();
            try {
                body.put("op", OP_SAVE);
                body.put("name", trimmed);
                body.put("template", draftTemplate);
            } catch (JSONException ignored) {
                return;
            }
            emitAction(boundUiGen, snapshot.version, STATE_READY, null, Capability.SAVE, body);
        };
        saveBtn.setEnabled(validName(draftName.trim()));
        saveBtn.setOnClickListener(v -> submit.run());
        bindInputListeners(input, saveBtn, submit);
        buttons.addView(saveBtn);

        if (matchesFocus(focusTarget, FocusKind.INLINE_INPUT, null)) {
            pendingFocus[0] = input;
        }
        return card;
    }

    private LinearLayout buildEntryCard(int boundUiGen,
                                        @NonNull ViewSnapshot snapshot,
                                        @NonNull Entry entry,
                                        @Nullable FocusTarget focusTarget,
                                        View[] pendingFocus) {
        Context ctx = getContext();
        LinearLayout card = createCard();

        TextView nameView = new TextView(ctx);
        nameView.setText(entry.name);
        TextViewCompat.setTextAppearance(nameView, R.style.TextAppearance_Nightjar_Body);
        nameView.setTypeface(AppTheme.uiTypeface(ctx, true, Typeface.DEFAULT_BOLD));
        nameView.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurface));
        nameView.setMaxLines(2);
        nameView.setEllipsize(TextUtils.TruncateAt.END);
        card.addView(nameView, new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT));

        TextView metaView = new TextView(ctx);
        metaView.setText(formatEntryMetadata(entry));
        TextViewCompat.setTextAppearance(metaView, R.style.TextAppearance_Nightjar_Supporting);
        metaView.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurfaceVariant));
        metaView.setFontFeatureSettings("tnum");
        LayoutParams metaParams = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
        metaParams.topMargin = spaceXs;
        card.addView(metaView, metaParams);

        boolean activeForEntry = entry.key.equals(inlineKey);
        if (activeForEntry && inlineMode == InlineMode.RENAME) {
            appendInlineRename(card, boundUiGen, snapshot, entry, focusTarget, pendingFocus);
        } else if (activeForEntry && (inlineMode == InlineMode.CONFIRM_UPDATE
                || inlineMode == InlineMode.CONFIRM_RESTORE
                || inlineMode == InlineMode.CONFIRM_DELETE
                || inlineMode == InlineMode.CONFIRM_AUTOSAVE)) {
            appendInlineConfirm(card, boundUiGen, snapshot, entry, inlineMode, focusTarget, pendingFocus);
        } else {
            appendEntryActions(card, boundUiGen, snapshot, entry, focusTarget, pendingFocus);
        }
        return card;
    }

    private void appendInlineRename(@NonNull LinearLayout card,
                                    int boundUiGen,
                                    @NonNull ViewSnapshot snapshot,
                                    @NonNull Entry entry,
                                    @Nullable FocusTarget focusTarget,
                                    View[] pendingFocus) {
        Context ctx = getContext();
        String label = describeForEntry(ctx.getString(R.string.ws_name), entry.name);
        EditText input = createNameInput(label, draftName);
        activeInput = input;
        LayoutParams inputParams = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
        inputParams.topMargin = spaceS;
        card.addView(input, inputParams);

        WrapLayout buttons = new WrapLayout(ctx, spaceS, spaceS);
        LayoutParams buttonsParams = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
        buttonsParams.topMargin = spaceS;
        card.addView(buttons, buttonsParams);

        MaterialButton cancelBtn = createTextButton(ctx.getString(R.string.ws_cancel));
        cancelBtn.setOnClickListener(v -> cancelInlineEdit(boundUiGen));
        buttons.addView(cancelBtn);

        MaterialButton saveBtn = createPrimaryButton(ctx.getString(R.string.ws_save));
        saveBtn.setContentDescription(describeForEntry(ctx.getString(R.string.ws_save), entry.name));
        Runnable submit = () -> {
            if (activeInput != input || boundUiGen != uiGeneration) return;
            String trimmed = input.getText() == null ? "" : input.getText().toString().trim();
            if (!validName(trimmed)) return;
            JSONObject body = new JSONObject();
            try {
                body.put("op", OP_RENAME);
                body.put("key", entry.key);
                body.put("name", trimmed);
            } catch (JSONException ignored) {
                return;
            }
            emitAction(boundUiGen, snapshot.version, STATE_READY, entry.key, Capability.NONE, body);
        };
        saveBtn.setEnabled(validName(draftName.trim()));
        saveBtn.setOnClickListener(v -> submit.run());
        bindInputListeners(input, saveBtn, submit);
        buttons.addView(saveBtn);

        if (matchesFocus(focusTarget, FocusKind.INLINE_INPUT, entry.key)) {
            pendingFocus[0] = input;
        }
    }

    private void appendInlineConfirm(@NonNull LinearLayout card,
                                     int boundUiGen,
                                     @NonNull ViewSnapshot snapshot,
                                     @NonNull Entry entry,
                                     @NonNull InlineMode mode,
                                     @Nullable FocusTarget focusTarget,
                                     View[] pendingFocus) {
        Context ctx = getContext();
        int promptRes;
        int confirmLabelRes;
        String op;
        Capability capability;
        boolean destructive = false;
        switch (mode) {
            case CONFIRM_UPDATE:
                promptRes = R.string.ws_confirm_update;
                confirmLabelRes = R.string.ws_update;
                op = OP_UPDATE;
                capability = Capability.UPDATE;
                break;
            case CONFIRM_RESTORE:
                promptRes = R.string.ws_confirm_restore;
                confirmLabelRes = R.string.ws_restore;
                op = OP_RESTORE;
                capability = Capability.RESTORE;
                break;
            case CONFIRM_AUTOSAVE:
                promptRes = R.string.ws_confirm_autosave;
                confirmLabelRes = R.string.ws_autosave;
                op = OP_AUTOSAVE;
                capability = Capability.UPDATE;
                break;
            case CONFIRM_DELETE:
            default:
                promptRes = R.string.ws_confirm_delete;
                confirmLabelRes = R.string.ws_delete;
                op = OP_DELETE;
                capability = Capability.NONE;
                destructive = true;
                break;
        }

        TextView prompt = new TextView(ctx);
        prompt.setText(promptRes);
        TextViewCompat.setTextAppearance(prompt, R.style.TextAppearance_Nightjar_Supporting);
        prompt.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurface));
        ViewCompat.setAccessibilityLiveRegion(prompt, ViewCompat.ACCESSIBILITY_LIVE_REGION_POLITE);
        LayoutParams promptParams = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
        promptParams.topMargin = spaceS;
        card.addView(prompt, promptParams);

        WrapLayout buttons = new WrapLayout(ctx, spaceS, spaceS);
        LayoutParams buttonsParams = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
        buttonsParams.topMargin = spaceS;
        card.addView(buttons, buttonsParams);

        MaterialButton cancelBtn = createTextButton(ctx.getString(R.string.ws_cancel));
        cancelBtn.setOnClickListener(v -> cancelInlineEdit(boundUiGen));
        buttons.addView(cancelBtn);

        String confirmLabel = ctx.getString(confirmLabelRes);
        MaterialButton confirmBtn = destructive
                ? createDestructiveButton(confirmLabel)
                : createPrimaryButton(confirmLabel);
        confirmBtn.setContentDescription(describeForEntry(confirmLabel, entry.name));
        boolean confirmAutosave = mode == InlineMode.CONFIRM_AUTOSAVE;
        confirmBtn.setOnClickListener(v -> {
            if (confirmAutosave) {
                emitAutosaveAction(boundUiGen, snapshot.version, entry.key, true, Capability.UPDATE);
            } else {
                emitKeyAction(boundUiGen, snapshot.version, entry.key, op, capability);
            }
        });
        buttons.addView(confirmBtn);

        if (matchesFocus(focusTarget, FocusKind.INLINE_CANCEL, entry.key)) {
            pendingFocus[0] = cancelBtn;
        }
    }

    private void appendEntryActions(@NonNull LinearLayout card,
                                    int boundUiGen,
                                    @NonNull ViewSnapshot snapshot,
                                    @NonNull Entry entry,
                                    @Nullable FocusTarget focusTarget,
                                    View[] pendingFocus) {
        Context ctx = getContext();
        WrapLayout actions = new WrapLayout(ctx, spaceS, spaceS);
        LayoutParams actionsParams = new LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT);
        actionsParams.topMargin = spaceS;
        card.addView(actions, actionsParams);

        if (snapshot.canRestore) {
            String restoreLabel = ctx.getString(R.string.ws_restore);
            MaterialButton restoreBtn = createTonalButton(restoreLabel);
            restoreBtn.setContentDescription(describeForEntry(restoreLabel, entry.name));
            restoreBtn.setOnClickListener(v -> openEntryInline(boundUiGen, snapshot.version, entry.key,
                    InlineMode.CONFIRM_RESTORE, Capability.RESTORE, "", FocusKind.INLINE_CANCEL));
            actions.addView(restoreBtn);
            if (matchesFocus(focusTarget, FocusKind.ENTRY_RESTORE, entry.key)) {
                pendingFocus[0] = restoreBtn;
            }
        }

        if (snapshot.canUpdate) {
            String updateLabel = ctx.getString(R.string.ws_update);
            MaterialButton updateBtn = createTonalButton(updateLabel);
            updateBtn.setContentDescription(describeForEntry(updateLabel, entry.name));
            updateBtn.setOnClickListener(v -> openEntryInline(boundUiGen, snapshot.version, entry.key,
                    InlineMode.CONFIRM_UPDATE, Capability.UPDATE, "", FocusKind.INLINE_CANCEL));
            actions.addView(updateBtn);
            if (matchesFocus(focusTarget, FocusKind.ENTRY_UPDATE, entry.key)) {
                pendingFocus[0] = updateBtn;
            }
        }

        if (entry.autosave) {
            String stopAutosaveLabel = ctx.getString(R.string.ws_autosave_stop);
            MaterialButton stopAutosaveBtn = createAutosaveButton(stopAutosaveLabel, entry.name, true);
            stopAutosaveBtn.setOnClickListener(v -> emitAutosaveAction(
                    boundUiGen, snapshot.version, entry.key, false, Capability.NONE));
            actions.addView(stopAutosaveBtn);
            if (matchesFocus(focusTarget, FocusKind.ENTRY_AUTOSAVE, entry.key)) {
                pendingFocus[0] = stopAutosaveBtn;
            }
        } else if (snapshot.canUpdate) {
            String autosaveLabel = ctx.getString(R.string.ws_autosave);
            MaterialButton autosaveBtn = createAutosaveButton(autosaveLabel, entry.name, false);
            autosaveBtn.setOnClickListener(v -> openEntryInline(boundUiGen, snapshot.version, entry.key,
                    InlineMode.CONFIRM_AUTOSAVE, Capability.UPDATE, "", FocusKind.INLINE_CANCEL));
            actions.addView(autosaveBtn);
            if (matchesFocus(focusTarget, FocusKind.ENTRY_AUTOSAVE, entry.key)) {
                pendingFocus[0] = autosaveBtn;
            }
        }

        String renameLabel = ctx.getString(R.string.ws_rename);
        MaterialButton renameBtn = createTonalButton(renameLabel);
        renameBtn.setContentDescription(describeForEntry(renameLabel, entry.name));
        renameBtn.setOnClickListener(v -> openEntryInline(boundUiGen, snapshot.version, entry.key,
                InlineMode.RENAME, Capability.NONE, entry.name, FocusKind.INLINE_INPUT));
        actions.addView(renameBtn);
        if (matchesFocus(focusTarget, FocusKind.ENTRY_RENAME, entry.key)) {
            pendingFocus[0] = renameBtn;
        }

        String deleteLabel = ctx.getString(R.string.ws_delete);
        MaterialButton deleteBtn = createDestructiveButton(deleteLabel);
        deleteBtn.setContentDescription(describeForEntry(deleteLabel, entry.name));
        deleteBtn.setOnClickListener(v -> openEntryInline(boundUiGen, snapshot.version, entry.key,
                InlineMode.CONFIRM_DELETE, Capability.NONE, "", FocusKind.INLINE_CANCEL));
        actions.addView(deleteBtn);
        if (matchesFocus(focusTarget, FocusKind.ENTRY_DELETE, entry.key)) {
            pendingFocus[0] = deleteBtn;
        }
    }

    private void openEntryInline(int expectedUiGen,
                                 @NonNull String expectedVersion,
                                 @NonNull String key,
                                 @NonNull InlineMode targetMode,
                                 @NonNull Capability capability,
                                 @NonNull String initialDraft,
                                 @NonNull FocusKind focusKind) {
        if (expectedUiGen != uiGeneration || current == null || getVisibility() != View.VISIBLE
                || !expectedVersion.equals(current.version)
                || !STATE_READY.equals(current.state)
                || current.findEntry(key) == null
                || !hasCapability(current, capability)) {
            return;
        }
        clearInlineState();
        inlineMode = targetMode;
        inlineKey = key;
        draftName = initialDraft;
        rebuildUi(new FocusTarget(focusKind, key));
    }

    private void emitSimpleAction(int expectedUiGen,
                                  @NonNull String expectedVersion,
                                  @NonNull String expectedState,
                                  @NonNull String op) {
        JSONObject body = new JSONObject();
        try {
            body.put("op", op);
        } catch (JSONException ignored) {
            return;
        }
        emitAction(expectedUiGen, expectedVersion, expectedState, null, Capability.NONE, body);
    }

    private void emitKeyAction(int expectedUiGen,
                               @NonNull String expectedVersion,
                               @NonNull String key,
                               @NonNull String op,
                               @NonNull Capability capability) {
        JSONObject body = new JSONObject();
        try {
            body.put("op", op);
            body.put("key", key);
        } catch (JSONException ignored) {
            return;
        }
        emitAction(expectedUiGen, expectedVersion, STATE_READY, key, capability, body);
    }

    private void emitAutosaveAction(int expectedUiGen,
                                    @NonNull String expectedVersion,
                                    @NonNull String key,
                                    boolean enabled,
                                    @NonNull Capability capability) {
        JSONObject body = new JSONObject();
        try {
            body.put("op", OP_AUTOSAVE);
            body.put("key", key);
            body.put("enabled", enabled);
        } catch (JSONException ignored) {
            return;
        }
        emitAction(expectedUiGen, expectedVersion, STATE_READY, key, capability, body);
    }

    private void emitAction(int expectedUiGen,
                            @NonNull String expectedVersion,
                            @NonNull String expectedState,
                            @Nullable String requiredKey,
                            @NonNull Capability requiredCapability,
                            @NonNull JSONObject actionBody) {
        ViewSnapshot snapshot = current;
        if (expectedUiGen != uiGeneration || snapshot == null || getVisibility() != View.VISIBLE) {
            return;
        }
        if (expectedVersion.isEmpty() || !expectedVersion.equals(snapshot.version)) {
            return;
        }
        if (!expectedState.equals(snapshot.state)) {
            return;
        }
        if (requiredKey != null && (requiredKey.isEmpty() || snapshot.findEntry(requiredKey) == null)) {
            return;
        }
        if (!hasCapability(snapshot, requiredCapability)) {
            return;
        }
        JSONObject envelope = new JSONObject();
        try {
            envelope.put("version", snapshot.version);
            envelope.put("action", actionBody);
        } catch (JSONException ignored) {
            return;
        }

        int epoch = renderEpoch;
        boolean hadInline = inlineMode != InlineMode.NONE;
        if (hadInline) {
            clearInlineState();
        }
        if (listener != null) {
            listener.onAction(envelope);
        }
        if (hadInline && renderEpoch == epoch && current != null && getVisibility() == View.VISIBLE) {
            rebuildUi(null);
        }
    }

    private static boolean hasCapability(@NonNull ViewSnapshot snapshot, @NonNull Capability capability) {
        switch (capability) {
            case SAVE:
                return snapshot.canSave;
            case UPDATE:
                return snapshot.canUpdate;
            case RESTORE:
                return snapshot.canRestore;
            case NONE:
            default:
                return true;
        }
    }

    // Keep the draft editable instead of truncating a pasted Unicode name.
    // The Rust workspace validator remains authoritative on submission.
    private static boolean validName(String name) {
        if (name.isEmpty() || name.length() > 128) return false;
        boolean content = false;
        for (int i = 0; i < name.length();) {
            int cp = name.codePointAt(i);
            if (Character.isISOControl(cp) || cp == 0x2028 || cp == 0x2029
                    || Character.getType(cp) == Character.SURROGATE) return false;
            if (!Character.isSpaceChar(cp)) content = true;
            i += Character.charCount(cp);
        }
        return content && name.getBytes(StandardCharsets.UTF_8).length <= 128;
    }

    private void bindInputListeners(@NonNull EditText input,
                                    @NonNull MaterialButton submitBtn,
                                    @NonNull Runnable submit) {
        input.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence s, int start, int count, int after) { }
            @Override public void onTextChanged(CharSequence s, int start, int before, int count) { }
            @Override public void afterTextChanged(Editable s) {
                if (activeInput != input) return;
                draftName = s == null ? "" : s.toString();
                String name = draftName.trim();
                boolean valid = validName(name);
                submitBtn.setEnabled(valid);
                input.setError(valid || name.isEmpty() ? null : getContext().getString(R.string.ws_invalid_name));
            }
        });
        input.setOnEditorActionListener((v, actionId, event) -> {
            boolean done = actionId == EditorInfo.IME_ACTION_DONE;
            boolean enterUp = actionId == EditorInfo.IME_NULL
                    && event != null
                    && event.getKeyCode() == KeyEvent.KEYCODE_ENTER
                    && event.getAction() == KeyEvent.ACTION_UP;
            if (done || enterUp) {
                submit.run();
                return true;
            }
            return false;
        });
    }

    private LinearLayout createCard() {
        Context ctx = getContext();
        LinearLayout card = new LinearLayout(ctx);
        card.setOrientation(VERTICAL);
        card.setClipToPadding(false);
        card.setClipChildren(false);
        card.setSaveEnabled(false);
        card.setSaveFromParentEnabled(false);
        card.setPadding(spaceM, spaceM, spaceM, spaceM);
        Drawable background = AppCompatResources.getDrawable(ctx, R.drawable.bg_detail_card);
        card.setBackground(background);
        return card;
    }

    private EditText createNameInput(@NonNull String contentDescription, @NonNull String initialText) {
        Context ctx = getContext();
        AppCompatEditText input = new AppCompatEditText(ctx);
        input.setHint(R.string.ws_name);
        input.setContentDescription(contentDescription);
        input.setSingleLine(true);
        input.setMaxLines(1);
        input.setMinHeight(touchTargetPx);
        input.setMinimumHeight(touchTargetPx);
        input.setMinWidth(touchTargetPx);
        input.setMinimumWidth(touchTargetPx);
        input.setPadding(spaceM, spaceS, spaceM, spaceS);
        input.setGravity(Gravity.CENTER_VERTICAL);
        input.setFocusable(true);
        input.setFocusableInTouchMode(true);
        input.setSaveEnabled(false);
        input.setSaveFromParentEnabled(false);
        input.setInputType(InputType.TYPE_CLASS_TEXT
                | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
                | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        input.setImeOptions(EditorInfo.IME_ACTION_DONE | EditorInfo.IME_FLAG_NO_EXTRACT_UI);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            input.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO);
            input.setDefaultFocusHighlightEnabled(false);
        }
        TextViewCompat.setTextAppearance(input, R.style.TextAppearance_Nightjar_Body);
        input.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurface));
        input.setHintTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurfaceVariant));
        input.setBackground(createInputBackground());
        if (!initialText.isEmpty()) {
            input.setText(initialText);
            input.setSelection(initialText.length());
        }
        return input;
    }

    private Drawable createInputBackground() {
        Context ctx = getContext();
        float radius = ctx.getResources().getDimension(R.dimen.nj_radius_control);
        int fill = colorAttr(R.attr.glassControlFill);
        int restRim = colorAttr(R.attr.glassControlRim);
        int focusRing = colorAttr(R.attr.glassRing);
        int restStroke = Math.max(1, dimenAttr(R.attr.nightjarCardStrokeWidth, 1));
        int focusStroke = Math.max(2, dimenAttr(R.attr.nightjarFocusRingWidth, 2));

        GradientDrawable focused = new GradientDrawable();
        focused.setCornerRadius(radius);
        focused.setColor(fill);
        focused.setStroke(focusStroke, focusRing);

        GradientDrawable normal = new GradientDrawable();
        normal.setCornerRadius(radius);
        normal.setColor(fill);
        normal.setStroke(restStroke, restRim);

        StateListDrawable states = new StateListDrawable();
        states.addState(new int[] {android.R.attr.state_focused}, focused);
        states.addState(new int[0], normal);
        return states;
    }

    private TextView createTemplateChip(@NonNull String template, boolean selected) {
        Context ctx = getContext();
        TextView chip = new TextView(ctx);
        chip.setText(templateLabelRes(template));
        TextViewCompat.setTextAppearance(chip, R.style.TextAppearance_Nightjar_Supporting);
        ColorStateList textColors = ContextCompat.getColorStateList(ctx, R.color.settings_chip_text);
        if (textColors != null) {
            chip.setTextColor(textColors);
        } else {
            chip.setTextColor(colorAttr(com.google.android.material.R.attr.colorOnSurface));
        }
        chip.setBackground(AppCompatResources.getDrawable(ctx, R.drawable.settings_chip_touch));
        chip.setGravity(Gravity.CENTER);
        chip.setPadding(spaceL, 0, spaceL, 0);
        chip.setMinHeight(touchTargetPx);
        chip.setMinimumHeight(touchTargetPx);
        chip.setMinWidth(touchTargetPx);
        chip.setMinimumWidth(touchTargetPx);
        chip.setSingleLine(true);
        chip.setEllipsize(TextUtils.TruncateAt.END);
        chip.setClickable(true);
        chip.setFocusable(true);
        chip.setFocusableInTouchMode(false);
        chip.setSaveEnabled(false);
        chip.setSaveFromParentEnabled(false);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            chip.setDefaultFocusHighlightEnabled(false);
        }
        chip.setSelected(selected);
        ViewCompat.setAccessibilityDelegate(chip, new AccessibilityDelegateCompat() {
            @Override
            public void onInitializeAccessibilityNodeInfo(@NonNull View host,
                                                          @NonNull AccessibilityNodeInfoCompat info) {
                super.onInitializeAccessibilityNodeInfo(host, info);
                info.setClassName(Button.class.getName());
                info.setCheckable(true);
                info.setChecked(host.isSelected());
                info.setSelected(host.isSelected());
            }
        });
        return chip;
    }

    private MaterialButton createPrimaryButton(@NonNull String label) {
        return configureButton(new MaterialButton(getContext()), label);
    }

    private MaterialButton createTonalButton(@NonNull String label) {
        return configureButton(new MaterialButton(getContext(), null, R.attr.nightjarButtonTonalStyle), label);
    }

    private MaterialButton createAutosaveButton(@NonNull String label,
                                                @NonNull String entryName,
                                                boolean active) {
        MaterialButton button = createTonalButton(label);
        button.setContentDescription(describeForEntry(label, entryName));
        // A click asks for confirmation. Only an acknowledged controller
        // snapshot can change the visible and accessible checked state.
        button.setCheckable(true);
        button.setToggleCheckedStateOnClick(false);
        button.setChecked(active);
        button.setSelected(active);
        if (active) {
            button.setBackgroundTintList(ColorStateList.valueOf(colorAttr(R.attr.glassSelectedFill)));
            button.setTextColor(colorAttr(R.attr.glassOnSelected));
        }
        return button;
    }

    private MaterialButton createTextButton(@NonNull String label) {
        return configureButton(new MaterialButton(getContext(), null, R.attr.nightjarButtonTextStyle), label);
    }

    private MaterialButton createDestructiveButton(@NonNull String label) {
        return configureButton(new MaterialButton(getContext(), null, R.attr.nightjarButtonDestructiveStyle), label);
    }

    private MaterialButton configureButton(@NonNull MaterialButton button, @NonNull String label) {
        button.setText(label);
        button.setAllCaps(false);
        button.setCornerRadius(getResources().getDimensionPixelSize(R.dimen.nj_radius_control));
        button.setMinHeight(touchTargetPx);
        button.setMinimumHeight(touchTargetPx);
        button.setMinWidth(touchTargetPx);
        button.setMinimumWidth(touchTargetPx);
        button.setInsetTop(0);
        button.setInsetBottom(0);
        button.setPadding(spaceM, spaceS, spaceM, spaceS);
        button.setMaxLines(2);
        button.setEllipsize(TextUtils.TruncateAt.END);
        button.setFocusable(true);
        button.setFocusableInTouchMode(false);
        button.setSaveEnabled(false);
        button.setSaveFromParentEnabled(false);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            button.setDefaultFocusHighlightEnabled(false);
        }
        return button;
    }

    private String formatEntryMetadata(@NonNull Entry entry) {
        Context ctx = getContext();
        String templateText = ctx.getString(templateLabelRes(entry.template));
        String appsLabel = ctx.getString(R.string.ws_apps);
        String displaysLabel = ctx.getString(R.string.ws_displays);
        return templateText + " · " + appsLabel + ": " + entry.apps + " · " + displaysLabel + ": " + entry.displays;
    }

    private static String describeForEntry(@NonNull String actionLabel, @NonNull String entryName) {
        return entryName.isEmpty() ? actionLabel : actionLabel + ": " + entryName;
    }

    private static boolean matchesFocus(@Nullable FocusTarget target,
                                        @NonNull FocusKind kind,
                                        @Nullable String entryKey) {
        if (target == null || target.kind != kind) return false;
        return Objects.equals(target.entryKey, entryKey);
    }

    private static int statusMessageRes(@NonNull String state) {
        switch (state) {
            case STATE_LOADING:
                return R.string.ws_loading;
            case STATE_SAVING:
                return R.string.ws_saving;
            case STATE_RETRY:
                return R.string.ws_interrupted;
            case STATE_CONFLICT:
                return R.string.ws_conflict;
            case STATE_FAILED:
            default:
                return R.string.ws_failed;
        }
    }

    private static int templateLabelRes(@NonNull String template) {
        switch (template) {
            case TEMPLATE_DEVELOPMENT:
                return R.string.ws_development;
            case TEMPLATE_OFFICE:
                return R.string.ws_office;
            case TEMPLATE_CREATIVE:
                return R.string.ws_creative;
            case TEMPLATE_GENERAL:
            default:
                return R.string.ws_general;
        }
    }

    private int colorAttr(int attr) {
        return MaterialColors.getColor(getContext(), attr, Color.TRANSPARENT);
    }

    private int dimenAttr(int attr, int fallbackDp) {
        TypedValue tv = new TypedValue();
        if (getContext().getTheme().resolveAttribute(attr, tv, true)) {
            return TypedValue.complexToDimensionPixelSize(tv.data, getResources().getDisplayMetrics());
        }
        return Math.round(fallbackDp * getResources().getDisplayMetrics().density);
    }

    @Nullable
    private static ViewSnapshot parseView(@Nullable JSONObject raw) {
        if (raw == null) return null;
        String version = optStrictNonEmptyString(raw, "version");
        String state = optStrictState(raw, "state");
        if (version == null || state == null) return null;

        boolean canSave = optStrictBoolean(raw, "can_save");
        boolean canUpdate = optStrictBoolean(raw, "can_update");
        boolean canRestore = optStrictBoolean(raw, "can_restore");

        List<Entry> entries = new ArrayList<>();
        if (raw.has("entries") && !raw.isNull("entries")) {
            Object rawEntries = raw.opt("entries");
            if (!(rawEntries instanceof JSONArray)) {
                return null;
            }
            if (STATE_READY.equals(state)) {
                JSONArray array = (JSONArray) rawEntries;
                Set<String> seenKeys = new LinkedHashSet<>();
                for (int i = 0; i < array.length(); i++) {
                    Object itemObj = array.opt(i);
                    if (!(itemObj instanceof JSONObject)) continue;
                    JSONObject item = (JSONObject) itemObj;
                    String key = optStrictNonEmptyString(item, "key");
                    if (key == null || !seenKeys.add(key)) continue;
                    String name = optStrictString(item, "name");
                    String template = normalizeTemplate(optStrictString(item, "template"));
                    long apps = optUnsignedInt(item, "apps");
                    long displays = optUnsignedInt(item, "displays");
                    boolean autosave = optStrictBoolean(item, "autosave");
                    entries.add(new Entry(key, name == null ? "" : name, template, apps, displays, autosave));
                }
            }
        }
        return new ViewSnapshot(version, state, canSave, canUpdate, canRestore, entries);
    }

    @Nullable
    private static String optStrictNonEmptyString(@NonNull JSONObject obj, @NonNull String key) {
        String value = optStrictString(obj, key);
        return (value == null || value.isEmpty()) ? null : value;
    }

    @Nullable
    private static String optStrictString(@NonNull JSONObject obj, @NonNull String key) {
        Object raw = obj.opt(key);
        return raw instanceof String ? (String) raw : null;
    }

    @Nullable
    private static String optStrictState(@NonNull JSONObject obj, @NonNull String key) {
        String value = optStrictString(obj, key);
        if (value == null) return null;
        switch (value) {
            case STATE_READY:
            case STATE_LOADING:
            case STATE_SAVING:
            case STATE_RETRY:
            case STATE_CONFLICT:
            case STATE_FAILED:
                return value;
            default:
                return null;
        }
    }

    private static String normalizeTemplate(@Nullable String raw) {
        if (raw == null) return TEMPLATE_GENERAL;
        switch (raw) {
            case TEMPLATE_DEVELOPMENT:
            case TEMPLATE_OFFICE:
            case TEMPLATE_CREATIVE:
            case TEMPLATE_GENERAL:
                return raw;
            default:
                return TEMPLATE_GENERAL;
        }
    }

    private static boolean optStrictBoolean(@NonNull JSONObject obj, @NonNull String key) {
        Object raw = obj.opt(key);
        return raw instanceof Boolean && (Boolean) raw;
    }

    private static long optUnsignedInt(@NonNull JSONObject obj, @NonNull String key) {
        Object raw = obj.opt(key);
        if (raw instanceof Integer || raw instanceof Long) {
            long value = ((Number) raw).longValue();
            return Math.max(0L, value);
        }
        return 0L;
    }

    /**
     * Compact wrapping flow layout for action buttons and template chips so narrow phones,
     * scaled UI, and long translations wrap cleanly without clipping or shrinking hit targets.
     */
    private static final class WrapLayout extends ViewGroup {
        private final int horizontalGap;
        private final int verticalGap;
        private boolean alignLastToEnd;

        WrapLayout(Context context, int horizontalGap, int verticalGap) {
            super(context);
            this.horizontalGap = horizontalGap;
            this.verticalGap = verticalGap;
            setClipToPadding(false);
            setClipChildren(false);
            setSaveEnabled(false);
            setSaveFromParentEnabled(false);
        }

        @Override
        protected void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
            int widthMode = MeasureSpec.getMode(widthMeasureSpec);
            int widthSize = MeasureSpec.getSize(widthMeasureSpec);
            int padH = getPaddingLeft() + getPaddingRight();
            int padV = getPaddingTop() + getPaddingBottom();
            int maxLineWidth = widthMode == MeasureSpec.UNSPECIFIED
                    ? Integer.MAX_VALUE
                    : Math.max(0, widthSize - padH);

            int childWidthSpec = widthMode == MeasureSpec.UNSPECIFIED
                    ? MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
                    : MeasureSpec.makeMeasureSpec(maxLineWidth, MeasureSpec.AT_MOST);
            int childHeightSpec = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED);

            int lineWidth = 0;
            int lineHeight = 0;
            int maxWidth = 0;
            int totalHeight = 0;
            boolean hasVisible = false;

            int count = getChildCount();
            for (int i = 0; i < count; i++) {
                View child = getChildAt(i);
                if (child.getVisibility() == GONE) continue;
                child.measure(childWidthSpec, childHeightSpec);
                int cw = child.getMeasuredWidth();
                int ch = child.getMeasuredHeight();
                if (!hasVisible) {
                    hasVisible = true;
                    lineWidth = cw;
                    lineHeight = ch;
                } else if (lineWidth + horizontalGap + cw <= maxLineWidth) {
                    lineWidth += horizontalGap + cw;
                    lineHeight = Math.max(lineHeight, ch);
                } else {
                    maxWidth = Math.max(maxWidth, lineWidth);
                    totalHeight += lineHeight + verticalGap;
                    lineWidth = cw;
                    lineHeight = ch;
                }
            }
            if (hasVisible) {
                maxWidth = Math.max(maxWidth, lineWidth);
                totalHeight += lineHeight;
            }
            setMeasuredDimension(
                    resolveSize(maxWidth + padH, widthMeasureSpec),
                    resolveSize(totalHeight + padV, heightMeasureSpec));
        }

        @Override
        protected void onLayout(boolean changed, int l, int t, int r, int b) {
            boolean rtl = getLayoutDirection() == LAYOUT_DIRECTION_RTL;
            int width = r - l;
            int padLeft = getPaddingLeft();
            int padRight = getPaddingRight();
            int maxLineWidth = Math.max(0, width - padLeft - padRight);

            int count = getChildCount();
            int rowStart = 0;
            int y = getPaddingTop();
            while (rowStart < count) {
                int rowWidth = 0;
                int rowHeight = 0;
                int rowEnd = rowStart;
                boolean rowHasItem = false;
                while (rowEnd < count) {
                    View child = getChildAt(rowEnd);
                    if (child.getVisibility() == GONE) {
                        rowEnd++;
                        continue;
                    }
                    int cw = child.getMeasuredWidth();
                    int ch = child.getMeasuredHeight();
                    if (!rowHasItem) {
                        rowHasItem = true;
                        rowWidth = cw;
                        rowHeight = ch;
                        rowEnd++;
                    } else if (rowWidth + horizontalGap + cw <= maxLineWidth) {
                        rowWidth += horizontalGap + cw;
                        rowHeight = Math.max(rowHeight, ch);
                        rowEnd++;
                    } else {
                        break;
                    }
                }
                if (!rowHasItem) break;

                int x = 0;
                for (int i = rowStart; i < rowEnd; i++) {
                    View child = getChildAt(i);
                    if (child.getVisibility() == GONE) continue;
                    int cw = child.getMeasuredWidth();
                    int ch = child.getMeasuredHeight();
                    if (alignLastToEnd && i == count - 1 && i > rowStart) x = maxLineWidth - cw;
                    int childTop = y + (rowHeight - ch) / 2;
                    int childLeft = rtl ? (width - padRight - x - cw) : (padLeft + x);
                    child.layout(childLeft, childTop, childLeft + cw, childTop + ch);
                    x += cw + horizontalGap;
                }
                y += rowHeight + verticalGap;
                rowStart = rowEnd;
            }
        }
    }
}
