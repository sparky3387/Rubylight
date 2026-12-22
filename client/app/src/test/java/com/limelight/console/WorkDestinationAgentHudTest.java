/** Robolectric UI tests for {@link WorkDestinationView}'s live AI Agent HUD and all five supervision controls. */
package com.limelight.console;

import static com.limelight.nativeapi.NativeApiFixtures.nativeHost;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.os.Bundle;
import android.view.View;
import android.widget.FrameLayout;
import android.widget.ScrollView;

import androidx.appcompat.app.AppCompatActivity;

import com.limelight.R;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nativeapi.NativeWorkstationAgent;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.workstation.WorkHostState;
import com.limelight.workstation.WorkSessionController;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/** Verifies Awaiting Approval, Active, Paused, Killed, and Error states on {@link WorkDestinationView}. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class)
public class WorkDestinationAgentHudTest {
    public static final class HostScreen extends AppCompatActivity {
        @Override
        protected void onCreate(Bundle savedInstanceState) {
            setTheme(R.style.AppTheme);
            super.onCreate(savedInstanceState);
            setContentView(new FrameLayout(this));
        }
    }

    private static WorkHostState newState() {
        NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
        ComputerDetails host = nativeHost("pc", "Studio PC", true);
        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(host, "unique", NativeApiFixtures.crypto()));
        return new WorkHostState(client, Runnable::run, Runnable::run);
    }

    @Test
    public void rendersAllAgentStatesAndDispatchesApproveDenyPauseTakeoverAndReset() {
        try (ActivityController<HostScreen> controller =
                     Robolectric.buildActivity(HostScreen.class).setup().visible()) {
            HostScreen activity = controller.get();
            FrameLayout area = new FrameLayout(activity);
            ScrollView status = new ScrollView(activity);
            WorkDestinationView view = new WorkDestinationView(activity, area, status,
                    new WorkDestinationView.Callbacks() {
                        @Override public void onDetails() { }
                        @Override public void onRefresh() { }
                        @Override public void onGames() { }
                        @Override public void onPcs() { }
                    });
            WorkHostState state = newState();
            view.bindHostState(state);

            List<NativeWorkstationAgent.Action> dispatched = new ArrayList<>();
            view.setAgentActionHandler(dispatched::add);

            assertNotNull(view.agentBanner());
            assertEquals(View.GONE, view.agentBanner().getVisibility());

            // 1. Awaiting approval -> Approve + Deny visible.
            NativeWorkstationAgent.Status awaiting = new NativeWorkstationAgent.Status(
                    true, NativeWorkstationAgent.State.AWAITING_APPROVAL,
                    false, false, true, false,
                    "spectator-1", "MCP Computer Use", "Inspect IDE",
                    0, 10, "Ctrl+Alt+Esc", true, true, 0L,
                    Collections.singletonList(new NativeWorkstationAgent.AuditRow(
                            1000L, "agent_control", "allowed", "awaiting approval: Inspect IDE")));
            view.renderAgentStatus(awaiting, null, false);
            assertEquals(View.VISIBLE, view.agentBanner().getVisibility());
            assertEquals(View.VISIBLE, view.agentApproveButton().getVisibility());
            assertEquals(View.VISIBLE, view.agentDenyButton().getVisibility());
            assertEquals(View.GONE, view.agentPauseButton().getVisibility());
            assertEquals(View.GONE, view.agentTakeOverButton().getVisibility());
            assertEquals(View.GONE, view.agentResetButton().getVisibility());
            assertTrue(view.agentDetailView().getText().toString().contains("Inspect IDE"));

            view.agentApproveButton().performClick();
            view.agentDenyButton().performClick();
            assertTrue("Deny must release local input immediately", state.isInputReleased());

            // 2. Active -> Pause + Take over visible with action rate.
            state.takeLocalInput();
            NativeWorkstationAgent.Status active = new NativeWorkstationAgent.Status(
                    true, NativeWorkstationAgent.State.ACTIVE,
                    true, false, false, false,
                    "spectator-1", "MCP Computer Use", "Editing",
                    3, 10, "Ctrl+Alt+Esc", true, true, 0L,
                    Collections.emptyList());
            view.renderAgentStatus(active, null, false);
            assertTrue(view.agentTitleView().getText().toString().contains("Ctrl+Alt+Esc"));
            assertEquals("Ctrl+Alt+Esc", WorkSessionController.projectAgentHud(active).takeoverHotkey());
            NativeWorkstationAgent.Status unregistered = new NativeWorkstationAgent.Status(
                    true, NativeWorkstationAgent.State.ACTIVE, true, false, false, false,
                    "spectator-1", "MCP Computer Use", "Editing",
                    3, 10, "Ctrl+Alt+Esc", false, true, 0L, Collections.emptyList());
            view.renderAgentStatus(unregistered, null, false);
            assertEquals(activity.getString(R.string.ws_toolbar_agent_active), view.agentTitleView().getText());
            assertEquals("", WorkSessionController.projectAgentHud(unregistered).takeoverHotkey());
            assertEquals(View.VISIBLE, view.agentPauseButton().getVisibility());
            assertEquals(View.VISIBLE, view.agentTakeOverButton().getVisibility());
            assertEquals(View.GONE, view.agentApproveButton().getVisibility());
            assertTrue(view.agentDetailView().getText().toString().contains("3/10/s"));

            view.agentPauseButton().performClick();
            assertTrue("Pause must release local input immediately", state.isInputReleased());
            view.agentTakeOverButton().performClick();

            // 3. Killed -> Reset visible + error feedback displayed cleanly.
            NativeWorkstationAgent.Status killed = new NativeWorkstationAgent.Status(
                    true, NativeWorkstationAgent.State.KILLED,
                    false, false, false, true,
                    null, null, "panic hotkey triggered",
                    0, 10, "Ctrl+Alt+Esc", true, false, 0L,
                    Collections.emptyList());
            view.renderAgentStatus(killed, "Turn on Host control for this device.", true);
            assertEquals(View.VISIBLE, view.agentResetButton().getVisibility());
            assertEquals(View.GONE, view.agentPauseButton().getVisibility());
            assertEquals(View.VISIBLE, view.agentFeedbackView().getVisibility());
            assertEquals("Turn on Host control for this device.",
                    view.agentFeedbackView().getText().toString());

            view.agentResetButton().performClick();

            // A read-only binding still displays status for all three action-bearing states.
            view.setAgentActionHandler(null);
            for (NativeWorkstationAgent.Status snapshot : List.of(awaiting, active, killed)) {
                view.renderAgentStatus(snapshot, null, false);
                assertEquals(View.VISIBLE, view.agentBanner().getVisibility());
                assertEquals(View.VISIBLE, view.agentTitleView().getVisibility());
                assertEquals(View.GONE, view.agentApproveButton().getVisibility());
                assertEquals(View.GONE, view.agentDenyButton().getVisibility());
                assertEquals(View.GONE, view.agentPauseButton().getVisibility());
                assertEquals(View.GONE, view.agentTakeOverButton().getVisibility());
                assertEquals(View.GONE, view.agentResetButton().getVisibility());
            }

            // 4. Idle with no feedback hides the supervision banner cleanly.
            NativeWorkstationAgent.Status idle = new NativeWorkstationAgent.Status(
                    true, NativeWorkstationAgent.State.IDLE,
                    false, false, false, false,
                    null, null, null, 0, 10, "Ctrl+Alt+Esc", true, false, 0L,
                    Collections.emptyList());
            view.renderAgentStatus(idle, null, false);
            assertEquals(View.GONE, view.agentBanner().getVisibility());

            // 5. Feedback-only error on idle/null/unavailable status hides heading instead of showing "AI Agent active".
            assertEquals(androidx.core.view.ViewCompat.ACCESSIBILITY_LIVE_REGION_POLITE,
                    androidx.core.view.ViewCompat.getAccessibilityLiveRegion(view.agentFeedbackView()));
            view.renderAgentStatus(idle, "Turn on Host control for this device.", true);
            assertEquals(View.VISIBLE, view.agentBanner().getVisibility());
            assertEquals(View.GONE, view.agentTitleView().getVisibility());
            assertEquals("", view.agentTitleView().getText().toString());
            assertEquals(View.VISIBLE, view.agentFeedbackView().getVisibility());

            view.renderAgentStatus(null, "Agent request timed out.", true);
            assertEquals(View.VISIBLE, view.agentBanner().getVisibility());
            assertEquals(View.GONE, view.agentTitleView().getVisibility());
            assertEquals("", view.agentTitleView().getText().toString());
            assertEquals(View.VISIBLE, view.agentFeedbackView().getVisibility());

            assertEquals(List.of(
                    NativeWorkstationAgent.Action.APPROVE,
                    NativeWorkstationAgent.Action.DENY,
                    NativeWorkstationAgent.Action.PAUSE,
                    NativeWorkstationAgent.Action.TAKEOVER,
                    NativeWorkstationAgent.Action.RESET), dispatched);
        }
    }
}
