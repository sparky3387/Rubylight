/** Offline Robolectric tests for {@link WorkToolbar} AI agent badge, chip, feed and state. */
package com.limelight.workstation;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotEquals;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.fail;

import android.app.Application;
import android.os.Bundle;
import android.view.View;
import android.view.ViewGroup;
import android.widget.FrameLayout;
import android.widget.TextView;

import androidx.appcompat.app.AppCompatActivity;

import com.limelight.R;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nvstream.http.ComputerDetails;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;

/** Verifies zero-blur agent tokens, AgentHudInfo capping, and non-auto-hiding toolbar parity. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class WorkToolbarTest {
    public static final class TestScreen extends AppCompatActivity {
        @Override
        protected void onCreate(Bundle savedInstanceState) {
            setTheme(R.style.AppTheme);
            super.onCreate(savedInstanceState);
            setContentView(new FrameLayout(this));
        }
    }

    private WorkHostState newState() {
        NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
        ComputerDetails host = NativeApiFixtures.nativeHost("pc", "PC", true);
        HostEndpoint endpoint = HostEndpoint.of(host, "unique", NativeApiFixtures.crypto());
        NativeApiClient client = new NativeApiClient(transport, endpoint);
        return new WorkHostState(client, Runnable::run, Runnable::run);
    }

    private static List<WorkHostState.AgentActionItem> sampleActions(int count) {
        List<WorkHostState.AgentActionItem> items = new ArrayList<>();
        for (int i = 1; i <= count; i++) {
            items.add(new WorkHostState.AgentActionItem(
                    1000L * i, "tool_" + i, "summary " + i, "allowed"));
        }
        return items;
    }

    @Test
    public void agentTokensAreOpaqueAndDistinctFromRubyPlay() {
        int rubyPlay = 0xFFCE1E49;
        int[] tokens = {
                WorkStyle.AGENT_ACTIVE_BORDER,
                WorkStyle.AGENT_ACTIVE_FILL,
                WorkStyle.AGENT_ACTIVE_RIM,
                WorkStyle.AGENT_ACTIVE_INK,
                WorkStyle.AGENT_PAUSED_BORDER,
                WorkStyle.AGENT_PAUSED_FILL,
                WorkStyle.AGENT_PAUSED_RIM,
                WorkStyle.AGENT_PAUSED_INK
        };
        for (int color : tokens) {
            assertEquals("Agent token must be fully opaque", 0xFF, (color >>> 24) & 0xFF);
            assertNotEquals("Agent token must never reuse Ruby Play", rubyPlay, color);
        }
        assertNotEquals(WorkStyle.AGENT_ACTIVE_BORDER, WorkStyle.AGENT_PAUSED_BORDER);
    }

    @Test
    public void agentHudInfoDefaultsInactiveAndCapsRecentActionsToFive() {
        WorkHostState.AgentHudInfo inactive = WorkHostState.AgentHudInfo.INACTIVE;
        assertFalse(inactive.active());
        assertFalse(inactive.paused());
        assertEquals("", inactive.takeoverHotkey());
        assertTrue(inactive.recentActions().isEmpty());

        List<WorkHostState.AgentActionItem> seven = sampleActions(7);
        seven.add(null);
        WorkHostState.AgentHudInfo capped = new WorkHostState.AgentHudInfo(
                true, false, "Ctrl+Alt+Pause", seven);
        assertEquals(WorkHostState.AgentHudInfo.MAX_RECENT_ACTIONS,
                capped.recentActions().size());
        assertEquals("tool_3", capped.recentActions().get(0).tool());
        assertEquals("tool_7", capped.recentActions().get(4).tool());

        try {
            capped.recentActions().add(new WorkHostState.AgentActionItem(99, "x", "y", "denied"));
            fail("recentActions must be unmodifiable");
        } catch (UnsupportedOperationException expected) {
            // Expected immutable list.
        }

        WorkHostState.AgentHudInfo nullSafe = new WorkHostState.AgentHudInfo(
                false, true, null, null);
        assertEquals("", nullSafe.takeoverHotkey());
        assertTrue(nullSafe.recentActions().isEmpty());

        WorkHostState state = newState();
        AtomicInteger changes = new AtomicInteger();
        state.addListener(s -> changes.incrementAndGet());
        assertEquals(WorkHostState.AgentHudInfo.INACTIVE, state.agentHud());
        state.setAgentHud(capped);
        assertEquals(1, changes.get());
        assertEquals(capped, state.agentHud());
        // Duplicate equal snapshot should not notify again.
        state.setAgentHud(new WorkHostState.AgentHudInfo(true, false, "Ctrl+Alt+Pause", seven));
        assertEquals(1, changes.get());
        state.setAgentHud(null);
        assertEquals(2, changes.get());
        assertEquals(WorkHostState.AgentHudInfo.INACTIVE, state.agentHud());
    }

    @Test
    public void compactRowKeepsAgentBadgeTakeOverAndFeedWhenControlsAutoHidden() {
        try (ActivityController<TestScreen> controller =
                     Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            WorkHostState state = newState();
            AtomicInteger takeOvers = new AtomicInteger();
            AtomicInteger switches = new AtomicInteger();
            WorkToolbar toolbar = new WorkToolbar(activity, state, new WorkToolbar.Callbacks() {
                @Override
                public void onToggleWindowSwitcher() {
                    switches.incrementAndGet();
                }

                @Override
                public void onAgentTakeOver() {
                    takeOvers.incrementAndGet();
                }
            });

            // Inactive default: agent chrome hidden and border off.
            assertFalse(toolbar.isAgentBorderActive());
            assertEquals(View.GONE, toolbar.agentBadge().getVisibility());
            assertEquals(View.GONE, toolbar.agentTakeOverButton().getVisibility());
            assertEquals(View.GONE, toolbar.agentFeedToggleButton().getVisibility());
            assertEquals(View.GONE, toolbar.agentFeedContainer().getVisibility());

            // Compact row places badge and Take over chip right beside releaseButton.
            ViewGroup compact = (ViewGroup) toolbar.compactRow();
            assertEquals(toolbar.releaseInputButton(), compact.getChildAt(0));
            assertEquals(toolbar.agentBadge(), compact.getChildAt(1));
            assertEquals(toolbar.agentTakeOverButton(), compact.getChildAt(2));
            assertEquals(toolbar.agentFeedToggleButton(), compact.getChildAt(3));

            // Active state with 7 actions: capped to 5 rows when feed expands.
            state.setAgentHud(new WorkHostState.AgentHudInfo(
                    true, false, "Ctrl+Alt+Pause", sampleActions(7)));
            toolbar.render();
            toolbar.hideControls();

            assertTrue(toolbar.isAutoHidden());
            assertEquals(View.GONE, toolbar.controlsScroll().getVisibility());
            assertTrue(toolbar.isAgentBorderActive());
            assertEquals(View.VISIBLE, toolbar.compactRow().getVisibility());
            assertEquals(View.VISIBLE, toolbar.releaseInputButton().getVisibility());
            assertEquals(View.VISIBLE, toolbar.agentBadge().getVisibility());
            assertEquals("AI AGENT ACTIVE · Ctrl+Alt+Pause",
                    toolbar.agentBadge().getText().toString());
            assertEquals(View.VISIBLE, toolbar.agentTakeOverButton().getVisibility());
            assertEquals(View.VISIBLE, toolbar.agentFeedToggleButton().getVisibility());
            assertFalse(toolbar.agentBadge().isFocusable());
            assertTrue(toolbar.agentTakeOverButton().isFocusable());
            assertTrue(toolbar.agentFeedToggleButton().isFocusable());

            int minTouchPx = WorkStyle.dp(activity, 48);
            assertTrue(toolbar.agentTakeOverButton().getMinimumHeight() >= minTouchPx);
            assertTrue(toolbar.agentFeedToggleButton().getMinimumHeight() >= minTouchPx);

            toolbar.agentTakeOverButton().performClick();
            assertEquals(1, takeOvers.get());

            // Toggleable 5-row actions strip works even while controlsRow is auto-hidden.
            assertEquals(View.GONE, toolbar.agentFeedContainer().getVisibility());
            toolbar.agentFeedToggleButton().performClick();
            assertTrue(toolbar.isAgentFeedExpanded());
            assertEquals(View.VISIBLE, toolbar.agentFeedContainer().getVisibility());
            assertEquals(WorkHostState.AgentHudInfo.MAX_RECENT_ACTIONS,
                    toolbar.agentFeedContainer().getChildCount());
            TextView firstRowText = (TextView) ((ViewGroup) toolbar.agentFeedContainer()
                    .getChildAt(0)).getChildAt(0);
            assertEquals("tool_3 · summary 3", firstRowText.getText().toString());

            // Paused state keeps badge and feed visible, hides Take over chip.
            state.setAgentHud(new WorkHostState.AgentHudInfo(
                    false, true, "Ctrl+Alt+Pause", Arrays.asList(
                            new WorkHostState.AgentActionItem(5000L, "click", "x=10,y=20", "preempted"))));
            toolbar.render();
            assertTrue(toolbar.isAgentBorderActive());
            assertEquals(View.VISIBLE, toolbar.agentBadge().getVisibility());
            assertEquals("AI AGENT PAUSED", toolbar.agentBadge().getText().toString());
            assertEquals(View.GONE, toolbar.agentTakeOverButton().getVisibility());
            assertEquals(View.VISIBLE, toolbar.agentFeedToggleButton().getVisibility());
            assertEquals(1, toolbar.agentFeedContainer().getChildCount());

            // Returning to inactive collapses feed and hides all agent chrome.
            state.setAgentHud(WorkHostState.AgentHudInfo.INACTIVE);
            toolbar.render();
            assertFalse(toolbar.isAgentBorderActive());
            assertFalse(toolbar.isAgentFeedExpanded());
            assertEquals(View.GONE, toolbar.agentBadge().getVisibility());
            assertEquals(View.GONE, toolbar.agentTakeOverButton().getVisibility());
            assertEquals(View.GONE, toolbar.agentFeedToggleButton().getVisibility());
            assertEquals(View.GONE, toolbar.agentFeedContainer().getVisibility());
        }
    }

    @Test
    public void accentInkMeetsWcagContrastAndAgentFeedToggleTracksSelectedState() {
        try (ActivityController<TestScreen> controller =
                     Robolectric.buildActivity(TestScreen.class).setup().visible()) {
            TestScreen activity = controller.get();
            int surface = WorkStyle.surface(activity);
            int accentInk = WorkStyle.accentInk(activity);
            double contrast = androidx.core.graphics.ColorUtils.calculateContrast(
                    accentInk | 0xFF000000, surface | 0xFF000000);
            assertTrue("WorkToolbar accentInk contrast must be >= 4.5:1 (was " + contrast + ")",
                    contrast >= 4.5);

            WorkHostState state = newState();
            state.setAgentHud(new WorkHostState.AgentHudInfo(
                    true, false, "Ctrl+Alt+Pause", sampleActions(2)));
            WorkToolbar toolbar = new WorkToolbar(activity, state, new WorkToolbar.Callbacks() {
                @Override public void onToggleWindowSwitcher() {}
                @Override public void onAgentTakeOver() {}
            });
            assertFalse(toolbar.agentFeedToggleButton().isSelected());
            toolbar.agentFeedToggleButton().performClick();
            assertTrue("agentFeedToggleButton reflects expanded selected state",
                    toolbar.agentFeedToggleButton().isSelected());
        }
    }
}
