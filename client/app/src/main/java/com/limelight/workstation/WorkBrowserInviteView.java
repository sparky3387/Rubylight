/** Controller-only browser invitations for the Work overview. */
package com.limelight.workstation;

import android.content.Context;
import android.graphics.Rect;
import android.graphics.Typeface;
import android.os.Build;
import android.view.View;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.Toast;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;
import androidx.core.view.OneShotPreDrawListener;
import androidx.core.view.ViewCompat;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;
import com.limelight.nvstream.jni.NightjarUiPolicyJni;
import com.limelight.utils.BrowserInviteClipboard;

import java.util.Objects;

/** The address never contains the code. Revealed text exists only in this visible panel. */
final class WorkBrowserInviteView extends LinearLayout {
    private final WorkHostState state;
    private final MaterialButton toggle;
    private final LinearLayout details;
    private final TextView address;
    private final TextView pendingView;
    private final MaterialButton issue;
    private final MaterialButton copy;
    private final MaterialButton reveal;
    private final TextView code;
    private final MaterialButton revoke;
    private final Runnable mask = this::hideCode;
    private final Runnable tick;
    @Nullable private WorkHostState.AttachmentIdentity owner;
    private boolean expanded;

    WorkBrowserInviteView(@NonNull Context context, @NonNull WorkHostState state,
                          @NonNull Runnable refreshOverview) {
        super(context);
        this.state = state;
        tick = refreshOverview;
        setOrientation(VERTICAL);
        setSaveFromParentEnabled(false);
        toggle = WorkStyle.button(context, "", false);
        WorkStyle.addWithTopMargin(this, toggle, 0);
        details = WorkStyle.card(context);
        WorkStyle.addWithTopMargin(this, details, 6);
        details.addView(WorkStyle.supporting(context, context.getString(R.string.ws_browser_hint)));
        address = WorkStyle.text(context, "");
        address.setTextDirection(TEXT_DIRECTION_LTR);
        address.setTextIsSelectable(true);
        WorkStyle.addWithTopMargin(details, address, 6);
        pendingView = WorkStyle.supporting(context, context.getString(R.string.pcview_menu_header_unknown));
        pendingView.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        pendingView.setVisibility(GONE);
        WorkStyle.addWithTopMargin(details, pendingView, 6);
        issue = action(R.string.ws_browser_create, true);
        copy = action(R.string.ws_browser_copy, true);
        reveal = action(R.string.ws_browser_show, false);
        code = WorkStyle.text(context, "");
        code.setTextDirection(TEXT_DIRECTION_LTR);
        code.setTypeface(Typeface.MONOSPACE);
        code.setSaveFromParentEnabled(false);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            code.setImportantForAutofill(IMPORTANT_FOR_AUTOFILL_NO);
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            code.setImportantForContentCapture(IMPORTANT_FOR_CONTENT_CAPTURE_NO);
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.VANILLA_ICE_CREAM) {
            code.setContentSensitivity(CONTENT_SENSITIVITY_SENSITIVE);
        }
        WorkStyle.addWithTopMargin(details, code, 8);
        revoke = action(R.string.ws_browser_revoke, false);

        toggle.setOnClickListener(v -> {
            expanded = !expanded;
            render();
        });
        issue.setOnClickListener(v -> {
            if (canAct()) state.issueBrowserGrant(NightjarUiPolicyJni.workBrowserSeconds());
        });
        copy.setOnClickListener(v -> {
            WorkHostState.IssuedBrowserGrant grant = state.issuedBrowserGrant();
            WorkHostState.AttachmentIdentity identity = state.currentAttachmentIdentity();
            if (canAct() && grant != null && identity != null) {
                boolean copied = BrowserInviteClipboard.copy(context, grant.token);
                if (copied) state.notifyLocalBrowserCodeCopied(identity);
                Toast.makeText(context, copied ? R.string.ws_browser_copied
                        : R.string.ws_browser_copy_error, Toast.LENGTH_SHORT).show();
            }
        });
        reveal.setOnClickListener(v -> {
            WorkHostState.IssuedBrowserGrant grant = state.issuedBrowserGrant();
            if (code.getVisibility() == VISIBLE || !canAct() || grant == null) {
                hideCode();
            } else {
                code.setText(grant.token);
                code.setVisibility(VISIBLE);
                reveal.setText(R.string.ws_browser_hide);
                // The code may be just below the fold on a phone or TV.
                // Wait for wrapping to finish and keep Hide in reach too.
                OneShotPreDrawListener.add(code, () -> {
                    if (code.isShown() && canAct()) {
                        details.requestRectangleOnScreen(new Rect(
                                code.getLeft(), reveal.getTop(), code.getRight(), code.getBottom() + WorkStyle.dp(context, 12)), true);
                    }
                });
                postDelayed(mask, Math.min(30_000L, grant.remainingMs()));
            }
        });
        revoke.setOnClickListener(v -> {
            WorkHostState.IssuedBrowserGrant grant = state.issuedBrowserGrant();
            if (canAct() && grant != null) {
                hideCode();
                state.revokeBrowserGrant(grant.token);
            }
        });
    }

    private MaterialButton action(int label, boolean primary) {
        MaterialButton button = WorkStyle.button(getContext(), getContext().getString(label), primary);
        WorkStyle.addWithTopMargin(details, button, 8);
        return button;
    }

    private boolean canAct() {
        return expanded && state.canInviteBrowser() && state.matchesAttachment(owner)
                && !state.browserRequestPending();
    }

    void render() {
        removeCallbacks(tick);
        String url = state.canInviteBrowser() ? state.browserAddress() : null;
        WorkHostState.AttachmentIdentity current = url != null ? state.currentAttachmentIdentity() : null;
        if (!Objects.equals(owner, current)) {
            owner = current;
            expanded = false;
        }
        setVisibility(current == null ? GONE : VISIBLE);
        details.setVisibility(expanded ? VISIBLE : GONE);
        address.setText(url);
        WorkHostState.IssuedBrowserGrant grant = state.issuedBrowserGrant();
        boolean pending = state.browserRequestPending();
        if (!expanded || grant == null || pending) hideCode();
        if (current == null) {
            ViewCompat.setStateDescription(toggle, null);
            pendingView.setVisibility(GONE);
            return;
        }
        ViewCompat.setStateDescription(toggle, getContext().getString(
                expanded ? R.string.ws_state_expanded : R.string.ws_state_collapsed));
        pendingView.setVisibility(pending ? VISIBLE : GONE);
        if (grant == null) {
            toggle.setText(R.string.ws_browser_invite);
        } else {
            long remaining = Math.max(1, grant.remainingMs());
            toggle.setText(getContext().getString(R.string.ws_browser_time, (remaining + 59_999) / 60_000));
            if (isAttachedToWindow()) postDelayed(tick, Math.min(60_000L, remaining));
        }
        issue.setVisibility(grant == null ? VISIBLE : GONE);
        issue.setEnabled(!pending);
        copy.setVisibility(grant == null ? GONE : VISIBLE);
        reveal.setVisibility(grant == null ? GONE : VISIBLE);
        revoke.setVisibility(grant == null ? GONE : VISIBLE);
        copy.setEnabled(!pending);
        reveal.setEnabled(!pending);
        revoke.setEnabled(!pending);
    }

    private void hideCode() {
        removeCallbacks(mask);
        code.setText("");
        code.setVisibility(GONE);
        reveal.setText(R.string.ws_browser_show);
    }

    @Override protected void onAttachedToWindow() {
        super.onAttachedToWindow();
        render();
    }

    @Override protected void onDetachedFromWindow() {
        removeCallbacks(tick);
        hideCode();
        super.onDetachedFromWindow();
    }

    @Override protected void onVisibilityChanged(@NonNull View changedView, int visibility) {
        super.onVisibilityChanged(changedView, visibility);
        if (visibility != VISIBLE && code != null) hideCode();
    }

    @Override public void onWindowFocusChanged(boolean hasWindowFocus) {
        super.onWindowFocusChanged(hasWindowFocus);
        if (!hasWindowFocus) hideCode();
    }
}
