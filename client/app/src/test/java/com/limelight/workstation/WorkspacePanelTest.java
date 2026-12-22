/** Offline Robolectric tests for {@link WorkspacePanel}. */
package com.limelight.workstation;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;
import static org.robolectric.Shadows.shadowOf;

import android.app.Application;
import android.content.Context;
import android.os.Bundle;
import android.os.Parcelable;
import android.preference.PreferenceManager;
import android.util.SparseArray;
import android.view.ContextThemeWrapper;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.inputmethod.EditorInfo;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.ProgressBar;
import android.widget.TextView;

import androidx.appcompat.app.AppCompatActivity;
import androidx.core.view.ViewCompat;
import androidx.core.view.accessibility.AccessibilityNodeInfoCompat;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;
import com.limelight.ui.AppTheme;
import com.limelight.ui.GlassPanelDrawable;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowDialog;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;
import java.util.Iterator;
import java.util.List;
import java.util.Set;

/**
 * Verifies {@link WorkspacePanel} rendering, exact action JSON envelopes, inline confirmations,
 * capability flags, stale callback rejection, D-pad/TalkBack accessibility, 48dp touch targets,
 * theme tokens, and non-persistence of drafts.
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class)
public class WorkspacePanelTest {

    public static final class TestScreen extends AppCompatActivity {
        @Override
        protected void onCreate(Bundle savedInstanceState) {
            setTheme(R.style.AppTheme);
            super.onCreate(savedInstanceState);
            setContentView(new FrameLayout(this));
        }
    }

    @Test
    public void startsHiddenWithNoFakeDataAndNullOrInvalidRenderClearsImmediately() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            WorkspacePanel panel = mount(activity, actions::add);

            assertEquals(View.GONE, panel.getVisibility());
            assertTrue(collectViews(panel, TextView.class).isEmpty());
            assertTrue(collectViews(panel, MaterialButton.class).isEmpty());

            panel.render(readyView("v1", true, true, true,
                    entry("k1", "Dev Desk", "development", 3, 2)));
            assertEquals(View.VISIBLE, panel.getVisibility());
            assertNotNull(findText(panel, "Dev Desk"));

            panel.render(null);
            assertEquals(View.GONE, panel.getVisibility());
            assertTrue(collectViews(panel, TextView.class).isEmpty());
            assertTrue(actions.isEmpty());

            panel.render(readyView("v2", true, true, true,
                    entry("k1", "Dev Desk", "development", 3, 2)));
            assertEquals(View.VISIBLE, panel.getVisibility());
            panel.clear();
            assertEquals(View.GONE, panel.getVisibility());
            assertTrue(collectViews(panel, TextView.class).isEmpty());

            // Malformed snapshots must fail closed by clearing and hiding.
            panel.render(readyView("v3", true, true, true));
            assertEquals(View.VISIBLE, panel.getVisibility());
            panel.render(new JSONObject().put("version", "").put("state", "ready"));
            assertEquals(View.GONE, panel.getVisibility());

            panel.render(readyView("v4", true, true, true));
            panel.render(new JSONObject().put("version", 123).put("state", "ready"));
            assertEquals(View.GONE, panel.getVisibility());

            panel.render(readyView("v5", true, true, true));
            panel.render(new JSONObject().put("version", "v6").put("state", "unknown_state"));
            assertEquals(View.GONE, panel.getVisibility());

            panel.render(readyView("v7", true, true, true));
            panel.render(new JSONObject().put("version", "v8").put("state", "ready").put("entries", "bad"));
            assertEquals(View.GONE, panel.getVisibility());

            // Empty/duplicate entry keys are ignored while valid entries render.
            JSONArray mixed = new JSONArray()
                    .put(entry("", "Ignored Empty Key", "general", 1, 1))
                    .put(entry("k-valid", "Primary", "office", 2, 1))
                    .put(entry("k-valid", "Duplicate Key", "creative", 9, 9));
            JSONObject withMixed = new JSONObject()
                    .put("version", "v9")
                    .put("state", "ready")
                    .put("can_save", false)
                    .put("can_update", false)
                    .put("can_restore", false)
                    .put("entries", mixed);
            panel.render(withMixed);
            assertEquals(View.VISIBLE, panel.getVisibility());
            assertNotNull(findText(panel, "Primary"));
            assertNull(findText(panel, "Ignored Empty Key"));
            assertNull(findText(panel, "Duplicate Key"));
        }
    }

    @Test
    public void readyStateRendersEntriesMetadataAndEmitsExactRefreshAction() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            WorkspacePanel panel = mount(activity, actions::add);

            panel.render(readyView("ver:opaque/1", true, true, true,
                    entry("key:opaque/a", "Coding Rig", "development", 4, 2),
                    entry("key:opaque/b", "Color Suite", "creative", 1, 3)));
            layout(panel, 412, 800);

            assertNotNull(findText(panel, activity.getString(R.string.ws_title)));
            assertNotNull(findText(panel, "Coding Rig"));
            assertNotNull(findText(panel, "Color Suite"));
            assertTrue(anyTextContaining(panel, activity.getString(R.string.ws_development),
                    activity.getString(R.string.ws_apps) + ": 4",
                    activity.getString(R.string.ws_displays) + ": 2"));
            assertTrue(anyTextContaining(panel, activity.getString(R.string.ws_creative),
                    activity.getString(R.string.ws_apps) + ": 1",
                    activity.getString(R.string.ws_displays) + ": 3"));

            MaterialButton refresh = findButton(panel, activity.getString(R.string.ws_refresh));
            assertNotNull(refresh);
            refresh.performClick();

            assertEquals(1, actions.size());
            JSONObject envelope = actions.get(0);
            assertExactKeys(envelope, "version", "action");
            assertEquals("ver:opaque/1", envelope.getString("version"));
            JSONObject action = envelope.getJSONObject("action");
            assertExactKeys(action, "op");
            assertEquals("refresh", action.getString("op"));
            assertNull(ShadowDialog.getLatestDialog());
            assertNull(shadowOf(activity).getNextStartedActivity());
        }
    }

    @Test
    public void saveNewWorkspaceFlowSelectsTemplateTrimsNameAndEmitsExactSavePayload() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            WorkspacePanel panel = mount(activity, actions::add);

            panel.render(readyView("v-empty", true, true, true));
            layoutDp(panel, 412, 800);

            assertNotNull(findText(panel, activity.getString(R.string.ws_empty)));
            findButton(panel, activity.getString(R.string.ws_save_workspace)).performClick();
            assertNull(ShadowDialog.getLatestDialog());

            EditText input = findSingleInput(panel);
            assertTrue(input.isFocused());
            assertEquals(activity.getString(R.string.ws_name), String.valueOf(input.getHint()));
            assertEquals(activity.getString(R.string.ws_name), String.valueOf(input.getContentDescription()));
            TextView generalChip = findChip(panel, activity.getString(R.string.ws_general));
            TextView officeChip = findChip(panel, activity.getString(R.string.ws_office));
            assertNotNull(generalChip);
            assertNotNull(officeChip);
            assertTrue(generalChip.isSelected());
            assertFalse(officeChip.isSelected());

            MaterialButton saveBtn = findButton(panel, activity.getString(R.string.ws_save));
            assertNotNull(saveBtn);
            assertFalse(saveBtn.isEnabled());

            // Whitespace-only input must stay disabled and emit nothing.
            input.setText("   ");
            assertFalse(saveBtn.isEnabled());
            saveBtn.performClick();
            assertTrue(actions.isEmpty());

            input.setText("界".repeat(42) + "ab");
            assertTrue(saveBtn.isEnabled());
            for (String invalid : new String[] {"界".repeat(43), "Work\u2028Desk", "\u00a0"}) {
                input.setText(invalid);
                assertFalse(saveBtn.isEnabled());
                assertNotNull(input.getError());
                input.onEditorAction(EditorInfo.IME_ACTION_DONE);
            }
            input.setText("  Morning Desk  ");
            assertNull(input.getError());
            assertTrue(saveBtn.isEnabled());
            officeChip.performClick();
            assertTrue(officeChip.isSelected());
            assertFalse(generalChip.isSelected());
            assertEquals("  Morning Desk  ", input.getText().toString());

            saveBtn.performClick();
            assertEquals(1, actions.size());
            JSONObject envelope = actions.get(0);
            assertExactKeys(envelope, "version", "action");
            assertEquals("v-empty", envelope.getString("version"));
            JSONObject action = envelope.getJSONObject("action");
            assertExactKeys(action, "op", "name", "template");
            assertEquals("save", action.getString("op"));
            assertEquals("Morning Desk", action.getString("name"));
            assertEquals("office", action.getString("template"));

            // Inline form closes after submission so no stale draft lingers.
            assertTrue(collectViews(panel, EditText.class).isEmpty());

            // Also test IME Done submission with Development template.
            findButton(panel, activity.getString(R.string.ws_save_workspace)).performClick();
            EditText secondInput = findSingleInput(panel);
            secondInput.setText("IDE");
            findChip(panel, activity.getString(R.string.ws_development)).performClick();
            secondInput.onEditorAction(EditorInfo.IME_ACTION_DONE);

            assertEquals(2, actions.size());
            JSONObject secondAction = actions.get(1).getJSONObject("action");
            assertExactKeys(secondAction, "op", "name", "template");
            assertEquals("save", secondAction.getString("op"));
            assertEquals("IDE", secondAction.getString("name"));
            assertEquals("development", secondAction.getString("template"));
        }
    }

    @Test
    public void renameEntryInlinePrefillsNameAndEmitsExactRenamePayload() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            WorkspacePanel panel = mount(activity, actions::add);

            panel.render(readyView("v-ren", true, true, true,
                    entry("k1", "Alpha", "general", 1, 1),
                    entry("k2", "Studio", "creative", 3, 2)));
            layout(panel, 412, 800);

            String renameStudioDesc = activity.getString(R.string.ws_rename) + ": Studio";
            MaterialButton renameStudio = findButtonByDescription(panel, renameStudioDesc);
            assertNotNull(renameStudio);
            renameStudio.performClick();
            assertNull(ShadowDialog.getLatestDialog());

            EditText input = findSingleInput(panel);
            assertEquals("Studio", input.getText().toString());
            assertTrue(input.isFocused());

            // Cancel discards draft without emitting and restores focus to Rename.
            input.setText("Discarded");
            findButton(panel, activity.getString(R.string.ws_cancel)).performClick();
            assertTrue(actions.isEmpty());
            assertTrue(collectViews(panel, EditText.class).isEmpty());
            MaterialButton restoredRename = findButtonByDescription(panel, renameStudioDesc);
            assertNotNull(restoredRename);
            assertTrue(restoredRename.isFocused());

            // Re-open Rename -> original name is shown, not "Discarded".
            restoredRename.performClick();
            EditText renameInput = findSingleInput(panel);
            assertEquals("Studio", renameInput.getText().toString());
            MaterialButton saveBtn = findButton(panel, activity.getString(R.string.ws_save));
            renameInput.setText("");
            assertFalse(saveBtn.isEnabled());
            renameInput.setText("Audio Suite");
            assertTrue(saveBtn.isEnabled());
            saveBtn.performClick();

            assertEquals(1, actions.size());
            JSONObject envelope = actions.get(0);
            assertExactKeys(envelope, "version", "action");
            assertEquals("v-ren", envelope.getString("version"));
            JSONObject action = envelope.getJSONObject("action");
            assertExactKeys(action, "op", "key", "name");
            assertEquals("rename", action.getString("op"));
            assertEquals("k2", action.getString("key"));
            assertEquals("Audio Suite", action.getString("name"));
        }
    }

    @Test
    public void updateRestoreAndDeleteRequireInlineConfirmationAndEmitExactPayloads() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            WorkspacePanel panel = mount(activity, actions::add);

            panel.render(readyView("v-conf", true, true, true,
                    entry("k-work", "Work Desk", "development", 5, 2)));
            layout(panel, 412, 800);

            // Update layout requires confirmation (replace placement for this device only).
            findButton(panel, activity.getString(R.string.ws_update)).performClick();
            assertTrue(actions.isEmpty());
            assertNull(ShadowDialog.getLatestDialog());
            assertNotNull(findText(panel, activity.getString(R.string.ws_confirm_update)));
            assertTrue(findButton(panel, activity.getString(R.string.ws_cancel)).isFocused());
            findButton(panel, activity.getString(R.string.ws_cancel)).performClick();
            assertTrue(actions.isEmpty());
            assertNull(findText(panel, activity.getString(R.string.ws_confirm_update)));

            findButton(panel, activity.getString(R.string.ws_update)).performClick();
            findButton(panel, activity.getString(R.string.ws_update)).performClick();
            assertEquals(1, actions.size());
            assertExactKeyAction(actions.get(0), "v-conf", "update", "k-work");

            // Restore requires confirmation (may reopen missing apps).
            findButton(panel, activity.getString(R.string.ws_restore)).performClick();
            assertEquals(1, actions.size());
            assertNull(ShadowDialog.getLatestDialog());
            assertNotNull(findText(panel, activity.getString(R.string.ws_confirm_restore)));
            findButton(panel, activity.getString(R.string.ws_restore)).performClick();
            assertEquals(2, actions.size());
            assertExactKeyAction(actions.get(1), "v-conf", "restore", "k-work");

            // Delete requires confirmation (all devices).
            findButton(panel, activity.getString(R.string.ws_delete)).performClick();
            assertEquals(2, actions.size());
            assertNull(ShadowDialog.getLatestDialog());
            assertNotNull(findText(panel, activity.getString(R.string.ws_confirm_delete)));
            assertTrue(findButton(panel, activity.getString(R.string.ws_cancel)).isFocused());
            findButton(panel, activity.getString(R.string.ws_delete)).performClick();
            assertEquals(3, actions.size());
            assertExactKeyAction(actions.get(2), "v-conf", "delete", "k-work");
        }
    }

    @Test
    public void autosaveToggleConfirmationIndicatesActiveSelectionAndEmitsExactPayload() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            WorkspacePanel panel = mount(activity, actions::add);

            panel.render(readyView("v-auto", true, true, true,
                    entryWithAutosave("k-on", "Active Desk", "development", 2, 1, true),
                    entry("k-off", "Other Desk", "office", 1, 2)));

            String stopDesc = activity.getString(R.string.ws_autosave_stop) + ": Active Desk";
            String enableDesc = activity.getString(R.string.ws_autosave) + ": Other Desk";
            MaterialButton stop = findButtonByDescription(panel, stopDesc);
            MaterialButton enable = findButtonByDescription(panel, enableDesc);
            assertNotNull(stop);
            assertNotNull(enable);
            assertEquals(activity.getString(R.string.ws_autosave_stop), String.valueOf(stop.getText()));
            assertEquals(activity.getString(R.string.ws_autosave), String.valueOf(enable.getText()));
            assertToggleAccessibility(stop, true);
            assertToggleAccessibility(enable, false);
            assertTrue(stop.isFocusable());
            assertTrue(enable.isFocusable());
            assertNull(findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave_stop) + ": Other Desk"));

            // Narrow phone layout keeps the autosave toggle reachable with >= 48dp targets.
            int minTouchPx = activity.getResources().getDimensionPixelSize(R.dimen.touch_target);
            int phoneW = layoutDp(panel, 320, 640);
            assertAllInteractiveTargetsMeetMinimum(panel, minTouchPx, phoneW);

            // D-pad focus reaches the toggle and center opens the inline confirmation.
            assertTrue(enable.requestFocus());
            dispatchKeyPress(panel, KeyEvent.KEYCODE_DPAD_CENTER);
            assertTrue(actions.isEmpty());
            assertNull(ShadowDialog.getLatestDialog());
            assertNotNull(findText(panel, activity.getString(R.string.ws_confirm_autosave)));
            MaterialButton cancel = findButton(panel, activity.getString(R.string.ws_cancel));
            assertNotNull(cancel);
            assertTrue(cancel.isFocused());

            cancel.performClick();
            assertTrue(actions.isEmpty());
            MaterialButton restoredEnable = findButtonByDescription(panel, enableDesc);
            assertNotNull(restoredEnable);
            assertTrue(restoredEnable.isFocused());

            restoredEnable.performClick();
            assertNotNull(findText(panel, activity.getString(R.string.ws_confirm_autosave)));
            assertEquals(0, actions.size());
            MaterialButton confirm = findButtonByDescription(panel, enableDesc);
            assertNotNull(confirm);
            confirm.performClick();

            assertEquals(1, actions.size());
            assertExactAutosaveAction(actions.get(0), "v-auto", "k-off", true);
        }
    }

    @Test
    public void autosaveStopIsImmediateAndAllowedWithoutUpdateWhileEnableRequiresUpdate() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            WorkspacePanel panel = mount(activity, actions::add);

            panel.render(readyView("v-stop", true, false, false,
                    entryWithAutosave("k-on", "Active Desk", "development", 2, 1, true),
                    entry("k-off", "Other Desk", "office", 1, 2)));
            layoutDp(panel, 320, 640);

            // Enabling requires can_update; stopping an active entry remains available.
            MaterialButton stop = findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave_stop) + ": Active Desk");
            assertNotNull(stop);
            assertNull(findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave) + ": Other Desk"));

            stop.performClick();
            assertNull(ShadowDialog.getLatestDialog());
            assertNull(findText(panel, activity.getString(R.string.ws_confirm_autosave)));
            assertEquals(1, actions.size());
            assertExactAutosaveAction(actions.get(0), "v-stop", "k-on", false);

            panel.render(readyView("v-enable", true, true, false,
                    entryWithAutosave("k-on", "Active Desk", "development", 2, 1, true),
                    entry("k-off", "Other Desk", "office", 1, 2)));
            MaterialButton enable = findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave) + ": Other Desk");
            assertNotNull(enable);
            enable.performClick();
            assertNotNull(findText(panel, activity.getString(R.string.ws_confirm_autosave)));
            assertEquals(1, actions.size());
            findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave) + ": Other Desk").performClick();
            assertEquals(2, actions.size());
            assertExactAutosaveAction(actions.get(1), "v-enable", "k-off", true);
        }
    }

    @Test
    public void autosaveStaleCallbacksAndConfirmationAreGuardedAcrossVersionStateAndClear() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            WorkspacePanel panel = mount(activity, actions::add);

            panel.render(readyView("v1", true, true, true,
                    entryWithAutosave("k1", "Active Desk", "development", 2, 1, true),
                    entry("k2", "Other Desk", "office", 1, 2)));
            MaterialButton oldStop = findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave_stop) + ": Active Desk");
            MaterialButton oldEnable = findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave) + ": Other Desk");
            assertNotNull(oldStop);
            assertNotNull(oldEnable);

            // Version change retires captured toggle callbacks.
            panel.render(readyView("v2", true, true, true,
                    entryWithAutosave("k1", "Active Desk", "development", 2, 1, true),
                    entry("k2", "Other Desk", "office", 1, 2)));
            oldStop.performClick();
            oldEnable.performClick();
            assertTrue(actions.isEmpty());
            assertNull(findText(panel, activity.getString(R.string.ws_confirm_autosave)));

            // Stale confirmation callback cannot emit after a version change.
            findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave) + ": Other Desk").performClick();
            MaterialButton oldConfirm = findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave) + ": Other Desk");
            assertNotNull(oldConfirm);
            panel.render(readyView("v3", true, true, true,
                    entryWithAutosave("k1", "Active Desk", "development", 2, 1, true),
                    entry("k2", "Other Desk", "office", 1, 2)));
            oldConfirm.performClick();
            assertTrue(actions.isEmpty());

            // Losing can_update on a same-version snapshot prunes the confirmation and its callback.
            findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave) + ": Other Desk").performClick();
            assertNotNull(findText(panel, activity.getString(R.string.ws_confirm_autosave)));
            MaterialButton oldConfirm2 = findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave) + ": Other Desk");
            assertNotNull(oldConfirm2);
            panel.render(readyView("v3", true, false, true,
                    entryWithAutosave("k1", "Active Desk", "development", 2, 1, true),
                    entry("k2", "Other Desk", "office", 1, 2)));
            assertNull(findText(panel, activity.getString(R.string.ws_confirm_autosave)));
            oldConfirm2.performClick();
            assertTrue(actions.isEmpty());

            // Leaving ready state or clearing the panel also retires the confirmation.
            panel.render(readyView("v4", true, true, true,
                    entry("k2", "Other Desk", "office", 1, 2)));
            findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave) + ": Other Desk").performClick();
            MaterialButton oldConfirm3 = findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave) + ": Other Desk");
            assertNotNull(oldConfirm3);
            panel.render(stateView("v4", "saving", true, true, true));
            oldConfirm3.performClick();
            assertTrue(actions.isEmpty());

            panel.render(readyView("v5", true, true, true,
                    entry("k2", "Other Desk", "office", 1, 2)));
            findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave) + ": Other Desk").performClick();
            MaterialButton oldConfirm4 = findButtonByDescription(panel,
                    activity.getString(R.string.ws_autosave) + ": Other Desk");
            assertNotNull(oldConfirm4);
            panel.clear();
            oldConfirm4.performClick();
            assertTrue(actions.isEmpty());
        }
    }

    @Test
    public void respectsCapabilityFlagsAndRestrictsMutationsToReadyState() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            WorkspacePanel panel = mount(activity, actions::add);

            panel.render(readyView("v-caps", false, false, false,
                    entry("k1", "Locked", "office", 2, 1)));
            assertNull(findButton(panel, activity.getString(R.string.ws_save_workspace)));
            assertNull(findButton(panel, activity.getString(R.string.ws_update)));
            assertNull(findButton(panel, activity.getString(R.string.ws_restore)));
            assertNotNull(findButton(panel, activity.getString(R.string.ws_refresh)));
            assertNotNull(findButton(panel, activity.getString(R.string.ws_rename)));
            assertNotNull(findButton(panel, activity.getString(R.string.ws_delete)));

            // Loading: spinner + text only, zero action buttons, no leaked entries.
            panel.render(stateView("v-load", "loading", true, true, true,
                    entry("k1", "Hidden Entry", "general", 1, 1)));
            assertNotNull(findText(panel, activity.getString(R.string.ws_loading)));
            assertEquals(1, collectViews(panel, ProgressBar.class).size());
            assertEquals(View.IMPORTANT_FOR_ACCESSIBILITY_NO,
                    collectViews(panel, ProgressBar.class).get(0).getImportantForAccessibility());
            assertTrue(collectViews(panel, MaterialButton.class).isEmpty());
            assertNull(findText(panel, "Hidden Entry"));

            // Saving: spinner + text only, zero action buttons.
            panel.render(stateView("v-save", "saving", true, true, true,
                    entry("k1", "Hidden Entry", "general", 1, 1)));
            assertNotNull(findText(panel, activity.getString(R.string.ws_saving)));
            assertEquals(1, collectViews(panel, ProgressBar.class).size());
            assertTrue(collectViews(panel, MaterialButton.class).isEmpty());
            assertNull(findText(panel, "Hidden Entry"));

            // Retry: interrupted message + Retry button only -> emits exact op:retry.
            panel.render(stateView("v-retry", "retry", true, true, true,
                    entry("k1", "Hidden Entry", "general", 1, 1)));
            assertNotNull(findText(panel, activity.getString(R.string.ws_interrupted)));
            assertNull(findText(panel, "Hidden Entry"));
            List<MaterialButton> retryButtons = collectViews(panel, MaterialButton.class);
            assertEquals(1, retryButtons.size());
            assertEquals(activity.getString(R.string.ws_retry), retryButtons.get(0).getText().toString());
            retryButtons.get(0).performClick();
            assertEquals(1, actions.size());
            assertExactSimpleAction(actions.get(0), "v-retry", "retry");

            // Conflict: conflict message + Refresh button only -> emits exact op:refresh.
            panel.render(stateView("v-conflict", "conflict", true, true, true));
            assertNotNull(findText(panel, activity.getString(R.string.ws_conflict)));
            List<MaterialButton> conflictButtons = collectViews(panel, MaterialButton.class);
            assertEquals(1, conflictButtons.size());
            assertEquals(activity.getString(R.string.ws_refresh), conflictButtons.get(0).getText().toString());
            conflictButtons.get(0).performClick();
            assertEquals(2, actions.size());
            assertExactSimpleAction(actions.get(1), "v-conflict", "refresh");

            // Failed: failed message + Refresh button only -> emits exact op:refresh.
            panel.render(stateView("v-failed", "failed", true, true, true));
            assertNotNull(findText(panel, activity.getString(R.string.ws_failed)));
            List<MaterialButton> failedButtons = collectViews(panel, MaterialButton.class);
            assertEquals(1, failedButtons.size());
            assertEquals(activity.getString(R.string.ws_refresh), failedButtons.get(0).getText().toString());
            failedButtons.get(0).performClick();
            assertEquals(3, actions.size());
            assertExactSimpleAction(actions.get(2), "v-failed", "refresh");
        }
    }

    @Test
    public void versionChangeClearsInlineEditsAndRetiresStaleCallbacks() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            WorkspacePanel panel = mount(activity, actions::add);

            panel.render(readyView("v1", true, true, true,
                    entry("k1", "Desk", "development", 2, 1)));
            findButton(panel, activity.getString(R.string.ws_save_workspace)).performClick();
            EditText oldInput = findSingleInput(panel);
            oldInput.setText("Stale Draft");
            MaterialButton oldSave = findButton(panel, activity.getString(R.string.ws_save));
            MaterialButton oldRefresh = findButton(panel, activity.getString(R.string.ws_refresh));

            // Re-rendering with a new version clears active edits and invalidates stale views.
            panel.render(readyView("v2", true, true, true,
                    entry("k1", "Desk", "development", 2, 1)));
            assertTrue(collectViews(panel, EditText.class).isEmpty());
            assertEquals("", oldInput.getText().toString());

            oldSave.performClick();
            oldRefresh.performClick();
            oldInput.onEditorAction(EditorInfo.IME_ACTION_DONE);
            assertTrue(actions.isEmpty());

            // Stale confirm button captured before clear() cannot fire.
            findButton(panel, activity.getString(R.string.ws_delete)).performClick();
            MaterialButton oldDeleteConfirm = findButton(panel, activity.getString(R.string.ws_delete));
            panel.clear();
            oldDeleteConfirm.performClick();
            assertTrue(actions.isEmpty());
        }
    }

    @Test
    public void reentrantRenderInsideListenerIsNotClobbered() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            WorkspacePanel[] holder = new WorkspacePanel[1];
            WorkspacePanel panel = mount(activity, action -> {
                try {
                    holder[0].render(stateView("v2-saving", "saving", false, false, false));
                } catch (JSONException e) {
                    throw new AssertionError(e);
                }
            });
            holder[0] = panel;

            panel.render(readyView("v1", true, true, true,
                    entry("k1", "Desk", "general", 1, 1)));
            findButton(panel, activity.getString(R.string.ws_delete)).performClick();
            findButton(panel, activity.getString(R.string.ws_delete)).performClick();

            assertNotNull(findText(panel, activity.getString(R.string.ws_saving)));
            assertTrue(collectViews(panel, MaterialButton.class).isEmpty());
        }
    }

    @Test
    public void noStateSavingAndNoLocalDraftsSurvivingCloseOrDetach() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            FrameLayout root = activity.findViewById(android.R.id.content);
            WorkspacePanel panel = new WorkspacePanel(activity, actions::add);
            root.addView(panel, new FrameLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

            JSONObject view = readyView("v1", true, true, true,
                    entry("k1", "Desk", "development", 2, 1));
            panel.render(view);

            // Instance state saving must persist zero state.
            findButton(panel, activity.getString(R.string.ws_save_workspace)).performClick();
            EditText saveInput = findSingleInput(panel);
            saveInput.setText("Private Draft");
            assertFalse(panel.isSaveEnabled());
            assertFalse(saveInput.isSaveEnabled());
            SparseArray<Parcelable> saved = new SparseArray<>();
            panel.saveHierarchyState(saved);
            assertEquals(0, saved.size());

            // Hiding the panel discards active inline draft immediately.
            panel.setVisibility(View.GONE);
            assertTrue(collectViews(panel, EditText.class).isEmpty());
            assertEquals("", saveInput.getText().toString());

            // Detaching from window discards active inline draft immediately.
            panel.render(view);
            findButton(panel, activity.getString(R.string.ws_rename)).performClick();
            EditText renameInput = findSingleInput(panel);
            renameInput.setText("Detached Draft");
            root.removeView(panel);
            assertTrue(collectViews(panel, EditText.class).isEmpty());
            assertEquals("", renameInput.getText().toString());
            assertTrue(actions.isEmpty());
        }
    }

    @Test
    public void dpadNavigationEscapeCancelAndTouchTargetsAtLeast48dp() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            WorkspacePanel panel = mount(activity, actions::add);

            panel.render(readyView("v-nav", true, true, true,
                    entry("k1", "Workspace One", "development", 3, 2)));

            // Narrow phone layout (320dp) wraps cleanly without clipping and keeps >= 48dp targets.
            int minTouchPx = activity.getResources().getDimensionPixelSize(R.dimen.touch_target);
            int phoneW = layoutDp(panel, 320, 640);
            assertAllInteractiveTargetsMeetMinimum(panel, minTouchPx, phoneW);

            // Escape with no inline form open must pass through unconsumed.
            assertFalse(panel.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_ESCAPE)));

            // Focus Save workspace and activate via actual D-pad center key press.
            MaterialButton saveWorkspace = findButton(panel, activity.getString(R.string.ws_save_workspace));
            assertTrue(saveWorkspace.requestFocus());
            View nextFocus = saveWorkspace.focusSearch(View.FOCUS_RIGHT);
            if (nextFocus == null) nextFocus = saveWorkspace.focusSearch(View.FOCUS_DOWN);
            assertNotNull(nextFocus);

            dispatchKeyPress(panel, KeyEvent.KEYCODE_DPAD_CENTER);
            layoutDp(panel, 320, 640);
            assertAllInteractiveTargetsMeetMinimum(panel, minTouchPx, phoneW);
            EditText input = findSingleInput(panel);
            assertTrue(input.isFocused());

            // Escape closes inline Save form and restores focus to Save workspace button.
            assertTrue(panel.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_ESCAPE)));
            assertTrue(panel.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_ESCAPE)));
            assertTrue(collectViews(panel, EditText.class).isEmpty());
            assertTrue(findButton(panel, activity.getString(R.string.ws_save_workspace)).isFocused());

            // Wide TV viewport (960x540dp) preserves >= 48dp targets inside confirmations and supports D-pad cancel.
            findButton(panel, activity.getString(R.string.ws_delete)).performClick();
            int tvW = layoutDp(panel, 960, 540);
            assertAllInteractiveTargetsMeetMinimum(panel, minTouchPx, tvW);
            assertTrue(findButton(panel, activity.getString(R.string.ws_cancel)).isFocused());
            dispatchKeyPress(panel, KeyEvent.KEYCODE_DPAD_CENTER);
            assertNull(findText(panel, activity.getString(R.string.ws_confirm_delete)));
            assertTrue(actions.isEmpty());
        }
    }

    @Test
    public void talkBackAccessibilityAndAllNightjarThemesWorkWithoutArbitraryColors() throws Exception {
        try (ActivityController<TestScreen> controller = Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            List<JSONObject> actions = new ArrayList<>();
            WorkspacePanel panel = mount(activity, actions::add);

            assertEquals(activity.getString(R.string.ws_title),
                    String.valueOf(ViewCompat.getAccessibilityPaneTitle(panel)));
            assertTrue(panel.getBackground() instanceof GlassPanelDrawable);

            panel.render(readyView("v-a11y", true, true, true,
                    entry("k1", "Alpha", "development", 2, 1),
                    entry("k2", "Beta", "office", 4, 2)));
            layoutDp(panel, 412, 800);

            TextView title = findText(panel, activity.getString(R.string.ws_title));
            assertNotNull(title);
            assertTrue(ViewCompat.isAccessibilityHeading(title));

            // Entry action buttons expose workspace-specific TalkBack descriptions.
            assertNotNull(findButtonByDescription(panel, activity.getString(R.string.ws_restore) + ": Alpha"));
            assertNotNull(findButtonByDescription(panel, activity.getString(R.string.ws_restore) + ": Beta"));
            assertNotNull(findButtonByDescription(panel, activity.getString(R.string.ws_delete) + ": Beta"));

            // Template chips expose checkable Button semantics to TalkBack.
            findButton(panel, activity.getString(R.string.ws_save_workspace)).performClick();
            TextView devChip = findChip(panel, activity.getString(R.string.ws_development));
            TextView genChip = findChip(panel, activity.getString(R.string.ws_general));
            assertNotNull(devChip);
            assertNotNull(genChip);
            assertChipAccessibility(genChip, true);
            assertChipAccessibility(devChip, false);
            devChip.performClick();
            assertChipAccessibility(devChip, true);
            assertChipAccessibility(genChip, false);

            // Confirmation and status messages use polite accessibility live regions.
            findButton(panel, activity.getString(R.string.ws_cancel)).performClick();
            findButtonByDescription(panel, activity.getString(R.string.ws_delete) + ": Alpha").performClick();
            TextView confirmMsg = findText(panel, activity.getString(R.string.ws_confirm_delete));
            assertNotNull(confirmMsg);
            assertEquals(ViewCompat.ACCESSIBILITY_LIVE_REGION_POLITE,
                    ViewCompat.getAccessibilityLiveRegion(confirmMsg));

            panel.render(stateView("v-conflict", "conflict", false, false, false));
            TextView conflictMsg = findText(panel, activity.getString(R.string.ws_conflict));
            assertNotNull(conflictMsg);
            assertEquals(ViewCompat.ACCESSIBILITY_LIVE_REGION_POLITE,
                    ViewCompat.getAccessibilityLiveRegion(conflictMsg));

            // Verify rendering across Dark, OLED Black, Stream, and High-Contrast themes.
            int[] themes = {
                    R.style.AppTheme,
                    R.style.DarkTheme,
                    R.style.OledBlackTheme,
                    R.style.Theme_Nightjar_Stream
            };
            for (int themeRes : themes) {
                Context themed = new ContextThemeWrapper(activity, themeRes);
                WorkspacePanel themedPanel = new WorkspacePanel(themed, actions::add);
                themedPanel.render(readyView("v-theme", true, true, true,
                        entry("k1", "Desk", "general", 1, 1)));
                layout(themedPanel, 412, 800);
                assertTrue(themedPanel.getBackground() instanceof GlassPanelDrawable);
                assertEquals(View.VISIBLE, themedPanel.getVisibility());
            }

            PreferenceManager.getDefaultSharedPreferences(activity)
                    .edit()
                    .putBoolean(AppTheme.HIGH_CONTRAST, true)
                    .commit();
            try {
                Context hc = new ContextThemeWrapper(
                        new ContextThemeWrapper(activity, R.style.OledBlackTheme),
                        R.style.ThemeOverlay_Nightjar_HighContrast);
                WorkspacePanel hcPanel = new WorkspacePanel(hc, actions::add);
                hcPanel.render(readyView("v-hc", true, true, true,
                        entry("k1", "Desk", "creative", 2, 2)));
                layout(hcPanel, 412, 800);
                assertTrue(hcPanel.getBackground() instanceof GlassPanelDrawable);
                assertEquals(View.VISIBLE, hcPanel.getVisibility());
            } finally {
                PreferenceManager.getDefaultSharedPreferences(activity)
                        .edit()
                        .remove(AppTheme.HIGH_CONTRAST)
                        .commit();
            }
        }
    }

    private static WorkspacePanel mount(TestScreen activity, WorkspacePanel.Listener listener) {
        FrameLayout root = activity.findViewById(android.R.id.content);
        WorkspacePanel panel = new WorkspacePanel(activity, listener);
        root.addView(panel, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        return panel;
    }

    private static int layoutDp(View view, int widthDp, int heightDp) {
        float density = view.getResources().getDisplayMetrics().density;
        int widthPx = Math.round(widthDp * density);
        int heightPx = Math.round(heightDp * density);
        layout(view, widthPx, heightPx);
        return widthPx;
    }

    private static void layout(View view, int widthPx, int heightPx) {
        view.measure(View.MeasureSpec.makeMeasureSpec(widthPx, View.MeasureSpec.EXACTLY),
                View.MeasureSpec.makeMeasureSpec(heightPx, View.MeasureSpec.AT_MOST));
        view.layout(0, 0, view.getMeasuredWidth(), view.getMeasuredHeight());
    }

    private static void dispatchKeyPress(View target, int keyCode) {
        target.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, keyCode));
        target.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, keyCode));
    }

    private static void assertAllInteractiveTargetsMeetMinimum(WorkspacePanel panel, int minTouchPx, int maxWidthPx) {
        List<View> interactive = new ArrayList<>();
        collectInteractive(panel, interactive);
        assertFalse(interactive.isEmpty());
        for (View view : interactive) {
            assertTrue("Interactive control must be focusable for D-pad: " + view, view.isFocusable());
            assertTrue("Touch width < 48dp: " + view.getMeasuredWidth() + " on " + view,
                    view.getMeasuredWidth() >= minTouchPx);
            assertTrue("Touch height < 48dp: " + view.getMeasuredHeight() + " on " + view,
                    view.getMeasuredHeight() >= minTouchPx);
            assertTrue("Control width exceeds viewport: " + view.getMeasuredWidth() + " > " + maxWidthPx,
                    view.getMeasuredWidth() <= maxWidthPx);
        }
    }

    private static void collectInteractive(View view, List<View> out) {
        if (view.getVisibility() != View.VISIBLE) return;
        if (view instanceof MaterialButton || view instanceof EditText || (view instanceof TextView && view.isClickable())) {
            out.add(view);
        }
        if (view instanceof ViewGroup) {
            ViewGroup group = (ViewGroup) view;
            for (int i = 0; i < group.getChildCount(); i++) {
                collectInteractive(group.getChildAt(i), out);
            }
        }
    }

    private static void assertChipAccessibility(TextView chip, boolean expectedChecked) {
        AccessibilityNodeInfoCompat info = AccessibilityNodeInfoCompat.obtain();
        try {
            ViewCompat.onInitializeAccessibilityNodeInfo(chip, info);
            assertEquals(Button.class.getName(), String.valueOf(info.getClassName()));
            assertTrue(info.isCheckable());
            assertEquals(expectedChecked, info.isChecked());
            assertEquals(expectedChecked, info.isSelected());
        } finally {
            info.recycle();
        }
    }

    private static JSONObject readyView(String version, boolean canSave, boolean canUpdate,
                                        boolean canRestore, JSONObject... entries) throws JSONException {
        return stateView(version, "ready", canSave, canUpdate, canRestore, entries);
    }

    private static JSONObject stateView(String version, String state, boolean canSave,
                                        boolean canUpdate, boolean canRestore,
                                        JSONObject... entries) throws JSONException {
        JSONArray list = new JSONArray();
        for (JSONObject entry : entries) {
            list.put(entry);
        }
        return new JSONObject()
                .put("version", version)
                .put("state", state)
                .put("can_save", canSave)
                .put("can_update", canUpdate)
                .put("can_restore", canRestore)
                .put("entries", list);
    }

    private static JSONObject entry(String key, String name, String template,
                                    int apps, int displays) throws JSONException {
        return new JSONObject()
                .put("key", key)
                .put("name", name)
                .put("template", template)
                .put("apps", apps)
                .put("displays", displays);
    }

    private static JSONObject entryWithAutosave(String key, String name, String template,
                                                 int apps, int displays, boolean autosave) throws JSONException {
        return entry(key, name, template, apps, displays).put("autosave", autosave);
    }

    private static void assertExactSimpleAction(JSONObject envelope, String version, String op) throws JSONException {
        assertExactKeys(envelope, "version", "action");
        assertEquals(version, envelope.getString("version"));
        JSONObject action = envelope.getJSONObject("action");
        assertExactKeys(action, "op");
        assertEquals(op, action.getString("op"));
    }

    private static void assertExactKeyAction(JSONObject envelope, String version,
                                             String op, String key) throws JSONException {
        assertExactKeys(envelope, "version", "action");
        assertEquals(version, envelope.getString("version"));
        JSONObject action = envelope.getJSONObject("action");
        assertExactKeys(action, "op", "key");
        assertEquals(op, action.getString("op"));
        assertEquals(key, action.getString("key"));
    }

    private static void assertExactAutosaveAction(JSONObject envelope, String version,
                                                  String key, boolean enabled) throws JSONException {
        assertExactKeys(envelope, "version", "action");
        assertEquals(version, envelope.getString("version"));
        JSONObject action = envelope.getJSONObject("action");
        assertExactKeys(action, "op", "key", "enabled");
        assertEquals("autosave", action.getString("op"));
        assertEquals(key, action.getString("key"));
        assertEquals(enabled, action.get("enabled"));
    }

    private static void assertToggleAccessibility(MaterialButton button, boolean expectedChecked) {
        AccessibilityNodeInfoCompat info = AccessibilityNodeInfoCompat.obtain();
        try {
            ViewCompat.onInitializeAccessibilityNodeInfo(button, info);
            assertTrue(info.isCheckable());
            assertEquals(expectedChecked, info.isChecked());
            assertEquals(expectedChecked, info.isSelected());
        } finally {
            info.recycle();
        }
    }

    private static void assertExactKeys(JSONObject object, String... expectedKeys) {
        Set<String> actual = new HashSet<>();
        Iterator<String> it = object.keys();
        while (it.hasNext()) {
            actual.add(it.next());
        }
        assertEquals(new HashSet<>(Arrays.asList(expectedKeys)), actual);
    }

    private static EditText findSingleInput(View root) {
        List<EditText> inputs = collectViews(root, EditText.class);
        assertEquals(1, inputs.size());
        return inputs.get(0);
    }

    private static MaterialButton findButton(View root, String text) {
        for (MaterialButton button : collectViews(root, MaterialButton.class)) {
            if (button.getVisibility() == View.VISIBLE && text.equals(String.valueOf(button.getText()))) {
                return button;
            }
        }
        return null;
    }

    private static MaterialButton findButtonByDescription(View root, String description) {
        for (MaterialButton button : collectViews(root, MaterialButton.class)) {
            if (button.getVisibility() == View.VISIBLE
                    && description.equals(String.valueOf(button.getContentDescription()))) {
                return button;
            }
        }
        return null;
    }

    private static TextView findChip(View root, String text) {
        for (TextView tv : collectViews(root, TextView.class)) {
            if (tv.getVisibility() == View.VISIBLE && !(tv instanceof MaterialButton)
                    && tv.isClickable() && text.equals(String.valueOf(tv.getText()))) {
                return tv;
            }
        }
        return null;
    }

    private static TextView findText(View root, String text) {
        for (TextView tv : collectViews(root, TextView.class)) {
            if (tv.getVisibility() == View.VISIBLE && text.equals(String.valueOf(tv.getText()))) {
                return tv;
            }
        }
        return null;
    }

    private static boolean anyTextContaining(View root, String... parts) {
        for (TextView tv : collectViews(root, TextView.class)) {
            if (tv.getVisibility() != View.VISIBLE) continue;
            String value = String.valueOf(tv.getText());
            boolean all = true;
            for (String part : parts) {
                if (!value.contains(part)) {
                    all = false;
                    break;
                }
            }
            if (all) return true;
        }
        return false;
    }

    private static <T extends View> List<T> collectViews(View root, Class<T> type) {
        List<T> out = new ArrayList<>();
        collectViewsRec(root, type, out);
        return out;
    }

    private static <T extends View> void collectViewsRec(View view, Class<T> type, List<T> out) {
        if (type.isInstance(view)) {
            out.add(type.cast(view));
        }
        if (view instanceof ViewGroup) {
            ViewGroup group = (ViewGroup) view;
            for (int i = 0; i < group.getChildCount(); i++) {
                collectViewsRec(group.getChildAt(i), type, out);
            }
        }
    }
}
