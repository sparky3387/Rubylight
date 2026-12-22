/** Tests {@link WorkSessionController} remote host AI agent HUD polling and supervision actions. */
package com.limelight.workstation;

import static com.limelight.nativeapi.NativeApiFixtures.ok;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.app.Application;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;

import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.KnownCapabilities;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeApiException;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nativeapi.NativeApiTransport;
import com.limelight.nativeapi.NativeWorkstationAgent;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.Json;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Queue;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.Executor;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;

/** Verifies capability gating, status projection, immediate local input release, and remote actions. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class WorkSessionAgentTakeoverTest {
    private static final String STATUS_ACTIVE = "{"
            + "\"revision\":7,\"generation\":2,\"phase\":\"active\",\"ready\":true,"
            + "\"caller\":{\"role\":\"control\",\"wan\":false,\"control\":true,\"terminal\":false,"
            + "\"clipboard_read\":false,\"clipboard_write\":false,\"files_read\":false,\"files_write\":false,"
            + "\"notifications\":true,\"approval_required\":false,\"peripherals\":[]},"
            + "\"displays\":1,\"apps\":1}";

    private static final String AGENT_AWAITING_JSON = "{"
            + "\"available\":true,\"state\":\"awaiting_approval\",\"active\":false,\"paused\":false,"
            + "\"awaiting_approval\":true,\"killed\":false,\"pending_request_id\":\"req-1\","
            + "\"agent_name\":\"MCP Computer Use\","
            + "\"reason\":\"Run tests\",\"actions_per_sec\":0,\"max_actions_per_sec\":10,"
            + "\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"panic_hotkey_registered\":true,"
            + "\"spectator_isolated\":true,\"cooldown_remaining_ms\":0,"
            + "\"audit_tail\":[{\"timestamp_ms\":1000,\"tool\":\"agent_control\","
            + "\"outcome\":\"allowed\",\"summary\":\"awaiting approval: Run tests\"}]}";

    private static final String AGENT_AWAITING_2_JSON = "{"
            + "\"available\":true,\"state\":\"awaiting_approval\",\"active\":false,\"paused\":false,"
            + "\"awaiting_approval\":true,\"killed\":false,\"pending_request_id\":\"req-2\","
            + "\"agent_name\":\"MCP Computer Use\","
            + "\"reason\":\"Second request\",\"actions_per_sec\":0,\"max_actions_per_sec\":10,"
            + "\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"panic_hotkey_registered\":true,"
            + "\"spectator_isolated\":true,\"cooldown_remaining_ms\":0,"
            + "\"audit_tail\":[]}";

    private static final String AGENT_AWAITING_NO_ID_JSON = "{"
            + "\"available\":true,\"state\":\"awaiting_approval\",\"active\":false,\"paused\":false,"
            + "\"awaiting_approval\":true,\"killed\":false,\"agent_name\":\"MCP Computer Use\","
            + "\"reason\":\"Missing ID\",\"actions_per_sec\":0,\"max_actions_per_sec\":10,"
            + "\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"panic_hotkey_registered\":true,"
            + "\"spectator_isolated\":true,\"cooldown_remaining_ms\":0,\"audit_tail\":[]}";

    private static final String AGENT_ACTIVE_JSON = "{"
            + "\"available\":true,\"state\":\"active\",\"active\":true,\"paused\":false,"
            + "\"awaiting_approval\":false,\"killed\":false,\"agent_name\":\"MCP Computer Use\","
            + "\"reason\":\"Run tests\",\"actions_per_sec\":4,\"max_actions_per_sec\":10,"
            + "\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"panic_hotkey_registered\":true,"
            + "\"spectator_isolated\":true,\"cooldown_remaining_ms\":0,"
            + "\"audit_tail\":[{\"timestamp_ms\":1200,\"tool\":\"mouse_action\","
            + "\"outcome\":\"allowed\",\"summary\":\"click (10, 20)\"}]}";

    private static final String AGENT_PAUSED_JSON = "{"
            + "\"available\":true,\"state\":\"paused\",\"active\":false,\"paused\":true,"
            + "\"awaiting_approval\":false,\"killed\":false,\"cooldown_remaining_ms\":5000,"
            + "\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"audit_tail\":[]}";

    private static final String AGENT_KILLED_JSON = "{"
            + "\"available\":true,\"state\":\"killed\",\"active\":false,\"paused\":false,"
            + "\"awaiting_approval\":false,\"killed\":true,"
            + "\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"audit_tail\":[]}";

    private static final String AGENT_IDLE_JSON = "{"
            + "\"available\":true,\"state\":\"idle\",\"active\":false,\"paused\":false,"
            + "\"awaiting_approval\":false,\"killed\":false,"
            + "\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"audit_tail\":[]}";

    @After
    public void tearDown() {
        KnownCapabilities.clear();
    }

    private static final class RecordingHost implements WorkSessionController.Host {
        WorkHostState bound;
        NativeWorkstationAgent.Status lastAgentStatus;
        String lastFeedback;
        boolean lastFeedbackError;
        final List<NativeApiException> errors = new ArrayList<>();

        @Override public void bindWorkState(@Nullable WorkHostState state) { bound = state; }
        @Override public void onWorkError(@NonNull String action, @NonNull NativeApiException error) {
            errors.add(error);
        }
        @Override public void onWorkAgentStatusChanged(@Nullable NativeWorkstationAgent.Status status,
                                                       @Nullable String feedbackMessage,
                                                       boolean feedbackError) {
            lastAgentStatus = status;
            lastFeedback = feedbackMessage;
            lastFeedbackError = feedbackError;
        }
    }

    @Test
    public void olderHostWithoutCapabilityNeverCallsEndpointAndReleasesLocalInputOnly() {
        List<String> ops = new ArrayList<>();
        NativeApiTransport transport = (host, op, arg) -> {
            ops.add(op);
            if ("workstation.status".equals(op)) return ok(STATUS_ACTIVE);
            throw new AssertionError("unexpected op " + op);
        };
        ComputerDetails pc = NativeApiFixtures.nativeHost("legacy-pc", "Legacy PC", true);
        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()));
        RecordingHost host = new RecordingHost();
        WorkSessionController controller = new WorkSessionController(
                client, new WorkTestBridge(), new byte[]{1, 2, 3}, host,
                Runnable::run, Runnable::run);

        controller.refresh(true, false);
        assertFalse(controller.isWorkstationAgentOffered());
        assertFalse(controller.state().isInputReleased());

        controller.requestAgentTakeOver();
        assertTrue("Take over must immediately release local input on older hosts",
                controller.state().isInputReleased());
        assertFalse("Older host without workstation_agent must never call agent endpoints",
                ops.contains("workstation.agent") || ops.contains("workstation.agent.action"));
        controller.release();
    }

    @Test
    public void liveAgentPollingProjectsHudAndAllFiveRemoteActionsWorkWithImmediateInputRelease() {
        List<String> dispatchedActions = new ArrayList<>();
        final String[] currentAgent = {AGENT_AWAITING_JSON};
        final boolean[] refuseNext = {false};

        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) return ok(STATUS_ACTIVE);
            if ("workstation.agent".equals(op)) return ok(currentAgent[0]);
            if ("workstation.agent.action".equals(op)) {
                String action = Json.parseObject(arg).getString("action");
                dispatchedActions.add(action);
                if (refuseNext[0]) {
                    refuseNext[0] = false;
                    return "{\"error\":{\"kind\":\"api\",\"code\":\"host_control_required\","
                            + "\"http_status\":403,\"message\":\"Turn on Host control for this device in the Rubylight console.\"}}";
                }
                switch (action) {
                    case "approve": currentAgent[0] = AGENT_ACTIVE_JSON; break;
                    case "pause": currentAgent[0] = AGENT_PAUSED_JSON; break;
                    case "takeover": currentAgent[0] = AGENT_KILLED_JSON; break;
                    case "reset":
                    case "deny": currentAgent[0] = AGENT_IDLE_JSON; break;
                    default: throw new AssertionError("unknown action " + action);
                }
                return ok(currentAgent[0]);
            }
            throw new AssertionError("unexpected op " + op);
        };

        // Queue worker jobs so we verify local input releases BEFORE network completes!
        Queue<Runnable> deferredWorker = new ArrayDeque<>();
        Executor manualWorker = deferredWorker::add;

        ComputerDetails pc = NativeApiFixtures.nativeHost("work-pc", "Work PC", true);
        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()));
        RecordingHost host = new RecordingHost();
        WorkSessionController controller = new WorkSessionController(
                client, new WorkTestBridge(), new byte[]{1, 2, 3}, host,
                manualWorker, Runnable::run);

        assertEquals(controller, WorkSessionController.forState(controller.state()));

        controller.setAgentControlAllowed(true);
        controller.refresh(true, true);
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();

        assertNotNull(controller.agentStatus());
        assertEquals(NativeWorkstationAgent.State.AWAITING_APPROVAL, controller.agentStatus().state);
        assertEquals(NativeWorkstationAgent.State.AWAITING_APPROVAL, host.lastAgentStatus.state);

        // 1. Approve -> ACTIVE, projects onto WorkHostState.agentHud() with audit tail.
        controller.requestAgentApprove();
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        assertEquals(NativeWorkstationAgent.State.ACTIVE, controller.agentStatus().state);
        assertTrue(controller.state().agentHud().active());
        assertEquals(1, controller.state().agentHud().recentActions().size());
        assertEquals("mouse_action", controller.state().agentHud().recentActions().get(0).tool());

        controller.setAgentControlAllowed(false);
        assertEquals(NativeWorkstationAgent.State.ACTIVE, controller.agentStatus().state);
        assertFalse(controller.state().agentHud().active());
        controller.requestAgentReset();
        assertTrue(deferredWorker.isEmpty());
        controller.setAgentControlAllowed(true);
        assertTrue(controller.state().agentHud().active());

        // 2. Pause -> releases local input IMMEDIATELY BEFORE worker runs, then updates to PAUSED.
        assertFalse(controller.state().isInputReleased());
        controller.requestAgentPause();
        assertTrue("Pause must release local input before network completes",
                controller.state().isInputReleased());
        assertTrue("Network job must still be queued", !deferredWorker.isEmpty());
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        assertEquals(NativeWorkstationAgent.State.PAUSED, controller.agentStatus().state);
        assertTrue(controller.state().agentHud().paused());

        // 3. Takeover -> KILLED.
        controller.requestAgentTakeOver();
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        assertEquals(NativeWorkstationAgent.State.KILLED, controller.agentStatus().state);
        assertTrue(controller.agentStatus().killed);

        // 4. Reset -> IDLE.
        controller.requestAgentReset();
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        assertEquals(NativeWorkstationAgent.State.IDLE, controller.agentStatus().state);
        assertFalse(controller.state().agentHud().active());

        // 5. Deny -> IDLE.
        controller.requestAgentDeny();
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        assertEquals(NativeWorkstationAgent.State.IDLE, controller.agentStatus().state);

        // 6. Permission error surfaces visible feedback without crashing.
        currentAgent[0] = AGENT_AWAITING_2_JSON;
        controller.refreshAgentStatus();
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        refuseNext[0] = true;
        controller.requestAgentApprove();
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        assertTrue(host.lastFeedbackError);
        assertTrue(host.lastFeedback.contains("Host control"));
        assertFalse(host.errors.isEmpty());

        assertEquals(List.of("approve", "pause", "takeover", "reset", "deny", "approve"),
                dispatchedActions);

        controller.release();
        assertNull(WorkSessionController.forState(controller.state()));
    }

    @Test
    public void overlappingActionsKeepInFlightGuardAndCapabilityRevocationDropsStaleCompletion() {
        List<String> pollOps = new ArrayList<>();
        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) return ok(STATUS_ACTIVE);
            if ("workstation.agent".equals(op)) {
                pollOps.add(op);
                return ok(AGENT_AWAITING_JSON);
            }
            if ("workstation.agent.action".equals(op)) {
                String action = Json.parseObject(arg).getString("action");
                if ("approve".equals(action)) return ok(AGENT_ACTIVE_JSON);
                if ("takeover".equals(action)) return ok(AGENT_KILLED_JSON);
            }
            throw new AssertionError("unexpected op " + op);
        };

        Queue<Runnable> deferredWorker = new ArrayDeque<>();
        ComputerDetails pc = NativeApiFixtures.nativeHost("overlap-pc", "Overlap PC", true);
        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()));
        RecordingHost host = new RecordingHost();
        WorkSessionController controller = new WorkSessionController(
                client, new WorkTestBridge(), new byte[]{1, 2, 3}, host,
                deferredWorker::add, Runnable::run);

        controller.setAgentControlAllowed(true);
        controller.refresh(true, true);
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        int pollsAfterInit = pollOps.size();

        // Dispatch Approve then urgent Take Over before Approve completes.
        controller.requestAgentApprove();
        controller.requestAgentTakeOver();
        assertEquals(2, deferredWorker.size());

        // Complete earlier Approve first: stale result is dropped and activeAgentActions stays > 0.
        deferredWorker.poll().run();
        controller.refreshAgentStatus();
        assertEquals("Poll must be suppressed while urgent Take Over is still in flight",
                pollsAfterInit, pollOps.size());

        // Complete Take Over -> KILLED.
        deferredWorker.poll().run();
        assertEquals(NativeWorkstationAgent.State.KILLED, controller.agentStatus().state);

        // Capability revocation while an action is in flight drops its completion cleanly.
        controller.refreshAgentStatus();
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        controller.requestAgentApprove();
        assertEquals(1, deferredWorker.size());
        controller.setWorkstationAgentAdvertised(false);
        assertNull(controller.agentStatus());
        deferredWorker.poll().run();
        assertNull("Revoked capability must drop in-flight action completion",
                controller.agentStatus());

        controller.release();
    }

    @Test
    public void productionConstructorShutsDownOwnedWorkerAndStopsProjectedAgentPolling() {
        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) return ok(STATUS_ACTIVE);
            if ("workstation.agent".equals(op)) return ok(AGENT_ACTIVE_JSON);
            throw new AssertionError("unexpected op " + op);
        };
        ComputerDetails pc = NativeApiFixtures.nativeHost("prod-pc", "Prod PC", true);
        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()));
        RecordingHost host = new RecordingHost();
        WorkSessionController controller = new WorkSessionController(
                client, new WorkTestBridge(), new byte[]{1, 2, 3}, host);
        java.util.concurrent.ExecutorService worker =
                org.robolectric.util.ReflectionHelpers.getField(controller, "worker");
        ExecutorService safetyWorker =
                org.robolectric.util.ReflectionHelpers.getField(controller, "agentSafetyWorker");
        assertFalse(worker.isShutdown());
        assertFalse(safetyWorker.isShutdown());
        assertTrue("Production controller must separate agent safety executor from session worker",
                worker != safetyWorker);

        controller.setAgentControlAllowed(true);
        controller.refresh(true, true);
        assertTrue("Projected Work destination with workstation_agent must run live agent polling",
                controller.isAgentPolling());

        controller.onPause();
        assertFalse("onPause must stop periodic agent polling", controller.isAgentPolling());

        controller.onResume();
        assertTrue("onResume must resume periodic agent polling while projected",
                controller.isAgentPolling());

        controller.setWorkstationAgentAdvertised(false);
        assertFalse("Capability revocation must stop periodic agent polling",
                controller.isAgentPolling());

        controller.release();
        assertTrue("release() must shut down owned default worker executor", worker.isShutdown());
        assertTrue("release() must shut down owned agent safety executor", safetyWorker.isShutdown());
    }

    @Test
    public void emergencyTakeoverRunsWhileOrdinaryWorkIsBlockedAndCompletesAcrossImmediateRelease()
            throws Exception {
        CountDownLatch ordinaryWorkEntered = new CountDownLatch(1);
        CountDownLatch unblockOrdinaryWork = new CountDownLatch(1);
        CountDownLatch takeoverStarted = new CountDownLatch(1);
        CountDownLatch allowTakeoverToFinish = new CountDownLatch(1);
        CountDownLatch takeoverCompleted = new CountDownLatch(1);
        List<String> dispatchedActions = Collections.synchronizedList(new ArrayList<>());

        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) {
                ordinaryWorkEntered.countDown();
                try {
                    unblockOrdinaryWork.await(5, TimeUnit.SECONDS);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
                return ok(STATUS_ACTIVE);
            }
            if ("workstation.agent".equals(op)) {
                return ok(AGENT_ACTIVE_JSON);
            }
            if ("workstation.agent.action".equals(op)) {
                String action = Json.parseObject(arg).getString("action");
                dispatchedActions.add(action);
                takeoverStarted.countDown();
                try {
                    assertTrue("Expected test to allow takeover completion",
                            allowTakeoverToFinish.await(5, TimeUnit.SECONDS));
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    throw new AssertionError("Emergency takeover must not be interrupted by release()", e);
                }
                takeoverCompleted.countDown();
                return ok(AGENT_KILLED_JSON);
            }
            throw new AssertionError("unexpected op " + op);
        };

        ComputerDetails pc = NativeApiFixtures.nativeHost("safety-pc", "Safety PC", true);
        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()));
        RecordingHost host = new RecordingHost();
        WorkSessionController controller = new WorkSessionController(
                client, new WorkTestBridge(), new byte[]{1, 2, 3}, host);
        ExecutorService worker =
                org.robolectric.util.ReflectionHelpers.getField(controller, "worker");
        ExecutorService safetyWorker =
                org.robolectric.util.ReflectionHelpers.getField(controller, "agentTakeoverWorker");

        try {
            controller.setAgentControlAllowed(true);
            controller.refresh(true, true);
            assertTrue("Ordinary workstation.status must block the session worker",
                    ordinaryWorkEntered.await(5, TimeUnit.SECONDS));

            // Emergency takeover must execute on the dedicated safety worker without waiting on
            // the blocked ordinary worker or queued periodic polls.
            controller.requestAgentTakeOver();
            assertTrue("Takeover must release local input immediately",
                    controller.state().isInputReleased());
            assertTrue("Takeover must start while ordinary work is still blocked",
                    takeoverStarted.await(5, TimeUnit.SECONDS));

            // Leaving Work immediately must cancel ordinary work while letting takeover finish.
            controller.release();
            assertTrue(worker.isShutdown());
            assertTrue(safetyWorker.isShutdown());

            allowTakeoverToFinish.countDown();
            assertTrue("Accepted emergency takeover must complete after release()",
                    takeoverCompleted.await(5, TimeUnit.SECONDS));
            assertEquals(List.of("takeover"), dispatchedActions);
            assertTrue("Safety executor must terminate cleanly after draining takeover",
                    safetyWorker.awaitTermination(5, TimeUnit.SECONDS));
        } finally {
            allowTakeoverToFinish.countDown();
            unblockOrdinaryWork.countDown();
            controller.release();
        }
    }

    @Test
    public void emergencyTakeoverBypassesPauseBlockedBeyondTeardownDeadline()
            throws Exception {
        CountDownLatch pauseStarted = new CountDownLatch(1);
        CountDownLatch pauseReaped = new CountDownLatch(1);
        CountDownLatch takeoverCompleted = new CountDownLatch(1);
        List<String> dispatchedActions = Collections.synchronizedList(new ArrayList<>());

        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) return ok(STATUS_ACTIVE);
            if ("workstation.agent".equals(op)) return ok(AGENT_AWAITING_JSON);
            if ("workstation.agent.action".equals(op)) {
                String action = Json.parseObject(arg).getString("action");
                dispatchedActions.add(action);
                if ("pause".equals(action)) {
                    pauseStarted.countDown();
                    try {
                        assertTrue(pauseReaped.await(5, TimeUnit.SECONDS));
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                        pauseReaped.countDown();
                    }
                    return ok(AGENT_PAUSED_JSON);
                }
                if ("takeover".equals(action)) {
                    try {
                        // This successful POST must survive even the ordinary action reaper.
                        if (!pauseReaped.await(5, TimeUnit.SECONDS)) throw new AssertionError("Pause not reaped");
                    } catch (InterruptedException interrupted) {
                        throw new AssertionError("Takeover interrupted by ordinary reaper", interrupted);
                    }
                    takeoverCompleted.countDown();
                    return ok(AGENT_KILLED_JSON);
                }
                return ok(AGENT_ACTIVE_JSON);
            }
            throw new AssertionError("unexpected op " + op);
        };

        ComputerDetails pc = NativeApiFixtures.nativeHost("queued-pc", "Queued PC", true);
        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()));
        RecordingHost host = new RecordingHost();
        WorkSessionController controller = new WorkSessionController(
                client, new WorkTestBridge(), new byte[]{1, 2, 3}, host);
        ExecutorService safetyWorker =
                org.robolectric.util.ReflectionHelpers.getField(controller, "agentTakeoverWorker");

        try {
            controller.setAgentControlAllowed(true);
            controller.refresh(true, true);
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
            while (controller.agentStatus() == null && System.nanoTime() < deadline) {
                org.robolectric.Shadows.shadowOf(android.os.Looper.getMainLooper()).idle();
                Thread.sleep(5);
            }
            controller.requestAgentPause();
            assertTrue(pauseStarted.await(5, TimeUnit.SECONDS));

            controller.setAgentShutdownTimeoutsForTest(100L, 5000L);
            // Approve queues behind pause. Takeover must have its own lane.
            controller.requestAgentApprove();
            controller.requestAgentTakeOver();
            controller.release();

            assertTrue("Pause must remain blocked until reaped", pauseReaped.await(5, TimeUnit.SECONDS));
            assertTrue("Emergency takeover must run despite blocked pause",
                    takeoverCompleted.await(5, TimeUnit.SECONDS));
            assertEquals("Takeover must complete while unstarted approve is skipped on teardown",
                    List.of("pause", "takeover"), dispatchedActions);
            assertTrue("Safety executor must terminate cleanly after draining queue",
                    safetyWorker.awaitTermination(5, TimeUnit.SECONDS));
        } finally {
            pauseReaped.countDown();
            controller.release();
        }
    }

    @Test
    public void releaseSafetyReaperEnforcesBoundedTimeoutWithoutBlockingCaller() throws Exception {
        CountDownLatch takeoverStarted = new CountDownLatch(1);
        CountDownLatch takeoverInterrupted = new CountDownLatch(1);
        CountDownLatch hangForever = new CountDownLatch(1);

        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) return ok(STATUS_ACTIVE);
            if ("workstation.agent".equals(op)) return ok(AGENT_ACTIVE_JSON);
            if ("workstation.agent.action".equals(op)) {
                takeoverStarted.countDown();
                try {
                    hangForever.await(30, TimeUnit.SECONDS);
                } catch (InterruptedException e) {
                    takeoverInterrupted.countDown();
                    Thread.currentThread().interrupt();
                }
                return ok(AGENT_KILLED_JSON);
            }
            throw new AssertionError("unexpected op " + op);
        };

        ComputerDetails pc = NativeApiFixtures.nativeHost("hung-pc", "Hung PC", true);
        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()));
        RecordingHost host = new RecordingHost();
        WorkSessionController controller = new WorkSessionController(
                client, new WorkTestBridge(), new byte[]{1, 2, 3}, host);
        controller.setAgentShutdownTimeoutsForTest(80L, 80L);
        ExecutorService safetyWorker =
                org.robolectric.util.ReflectionHelpers.getField(controller, "agentTakeoverWorker");

        try {
            controller.setAgentControlAllowed(true);
            controller.refresh(true, true);
            controller.requestAgentTakeOver();
            assertTrue(takeoverStarted.await(5, TimeUnit.SECONDS));

            long startNs = System.nanoTime();
            controller.release();
            long elapsedMs = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - startNs);
            assertTrue("release() must not block caller waiting for hung safety action (took "
                    + elapsedMs + " ms)", elapsedMs < 2_000L);

            assertTrue("Bounded daemon reaper must interrupt hung safety action after timeout",
                    takeoverInterrupted.await(5, TimeUnit.SECONDS));
            assertTrue("Safety executor must terminate after bounded timeout",
                    safetyWorker.awaitTermination(5, TimeUnit.SECONDS));
        } finally {
            hangForever.countDown();
            controller.release();
        }
    }

    @Test
    public void queuedApproveBehindBlockedPauseIsNotDispatchedAfterPermissionRevocation()
            throws Exception {
        CountDownLatch pauseStarted = new CountDownLatch(1);
        CountDownLatch allowPauseToFinish = new CountDownLatch(1);
        List<String> dispatchedActions = Collections.synchronizedList(new ArrayList<>());
        List<String> statusPolls = Collections.synchronizedList(new ArrayList<>());

        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) return ok(STATUS_ACTIVE);
            if ("workstation.agent".equals(op)) {
                statusPolls.add(op);
                return ok(AGENT_AWAITING_JSON);
            }
            if ("workstation.agent.action".equals(op)) {
                String action = Json.parseObject(arg).getString("action");
                dispatchedActions.add(action);
                if ("pause".equals(action)) {
                    pauseStarted.countDown();
                    try {
                        assertTrue(allowPauseToFinish.await(5, TimeUnit.SECONDS));
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                        throw new AssertionError("Pause interrupted unexpectedly", e);
                    }
                    return ok(AGENT_PAUSED_JSON);
                }
                return ok(AGENT_ACTIVE_JSON);
            }
            throw new AssertionError("unexpected op " + op);
        };

        ComputerDetails pc = NativeApiFixtures.nativeHost("revoke-queued-pc", "Revoke PC", true);
        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()));
        RecordingHost host = new RecordingHost();
        ExecutorService serialSafetyWorker = Executors.newSingleThreadExecutor();
        WorkSessionController controller = new WorkSessionController(
                client, new WorkTestBridge(), new byte[]{1, 2, 3}, host,
                Runnable::run, serialSafetyWorker, Runnable::run, false, false);

        try {
            controller.setAgentControlAllowed(true);
            controller.refresh(true, true);
            int pollsBefore = statusPolls.size();

            // 1. Block Pause on the serial safety lane, queue Approve behind it, revoke permissions,
            //    and unblock Pause: queued Approve must NOT be dispatched.
            controller.requestAgentPause();
            assertTrue("Pause must start executing on safety lane",
                    pauseStarted.await(5, TimeUnit.SECONDS));
            controller.requestAgentApprove();
            controller.setAgentControlAllowed(false);

            allowPauseToFinish.countDown();
            serialSafetyWorker.submit(() -> { }).get(5, TimeUnit.SECONDS);
            assertEquals("Queued Approve behind blocked Pause must be skipped after permission revocation",
                    List.of("pause"), dispatchedActions);

            // In-flight action counter must return to 0 so read-only status polls remain unblocked.
            controller.refreshAgentStatus();
            assertEquals(pollsBefore + 1, statusPolls.size());
        } finally {
            allowPauseToFinish.countDown();
            controller.release();
            serialSafetyWorker.shutdownNow();
        }
    }

    @Test
    public void revokeThenRegrantStillSkipsStaleQueuedActionWhileFreshActionDispatches() {
        List<String> dispatchedActions = new ArrayList<>();
        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) return ok(STATUS_ACTIVE);
            if ("workstation.agent".equals(op)) return ok(AGENT_AWAITING_JSON);
            if ("workstation.agent.action".equals(op)) {
                String action = Json.parseObject(arg).getString("action");
                dispatchedActions.add(action);
                return ok(AGENT_ACTIVE_JSON);
            }
            throw new AssertionError("unexpected op " + op);
        };

        Queue<Runnable> deferredWorker = new ArrayDeque<>();
        ComputerDetails pc = NativeApiFixtures.nativeHost("regrant-pc", "Regrant PC", true);
        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()));
        RecordingHost host = new RecordingHost();
        WorkSessionController controller = new WorkSessionController(
                client, new WorkTestBridge(), new byte[]{1, 2, 3}, host,
                deferredWorker::add, Runnable::run);

        controller.setAgentControlAllowed(true);
        controller.refresh(true, true);
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();

        // Queue Approve, revoke permissions, then re-grant before worker drains.
        controller.requestAgentApprove();
        assertEquals(1, deferredWorker.size());
        controller.setAgentControlAllowed(false);
        controller.setAgentControlAllowed(true);
        deferredWorker.poll().run();
        assertTrue("Pre-revocation queued Approve must be skipped even after re-grant",
                dispatchedActions.isEmpty());

        // Same for capability revocation + re-advertisement.
        controller.requestAgentApprove();
        assertEquals(1, deferredWorker.size());
        controller.setWorkstationAgentAdvertised(false);
        controller.setWorkstationAgentAdvertised(true);
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        assertTrue("Pre-capability-revocation queued Approve must be skipped after re-advertisement",
                dispatchedActions.isEmpty());

        // A newly requested Approve after re-grant refreshes pending_request_id and executes normally.
        controller.refreshAgentStatus();
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        controller.requestAgentApprove();
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        assertEquals(List.of("approve"), dispatchedActions);

        controller.release();
    }

    private static void recordAgentCapabilities(ComputerDetails pc, boolean agentFeature,
                                                boolean launch, boolean hostControl) throws Exception {
        NativeApiFixtures.FakeTransport capsTransport = new NativeApiFixtures.FakeTransport();
        capsTransport.reply(pc.uuid, "capabilities", ok("{\"api_version\":1,"
                + "\"host\":{\"name\":\"" + pc.name + "\",\"version\":\"8.0.0\",\"unique_id\":\"" + pc.uuid + "\"},"
                + "\"features\":[\"workstation.control.v1\""
                + (agentFeature ? ",\"workstation_agent\"" : "")
                + "],\"permissions\":{\"list\":true,\"view\":true,"
                + "\"launch\":" + launch + ",\"host_control\":" + hostControl + "}}"));
        new NativeApiClient(capsTransport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()))
                .capabilities();
    }

    @Test
    public void knownCapabilitiesWithdrawAndImmediateRegrantSkipsStaleQueuedApproveWhileFreshDispatches()
            throws Exception {
        ComputerDetails pc = NativeApiFixtures.nativeHost("epoch-pc", "Epoch PC", true);
        recordAgentCapabilities(pc, true, true, true);

        final CountDownLatch[] pauseStarted = {new CountDownLatch(1)};
        final CountDownLatch[] allowPauseToFinish = {new CountDownLatch(1)};
        List<String> dispatchedActions = Collections.synchronizedList(new ArrayList<>());

        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) return ok(STATUS_ACTIVE);
            if ("workstation.agent".equals(op)) return ok(AGENT_AWAITING_JSON);
            if ("workstation.agent.action".equals(op)) {
                String action = Json.parseObject(arg).getString("action");
                dispatchedActions.add(action);
                if ("pause".equals(action)) {
                    pauseStarted[0].countDown();
                    try {
                        assertTrue(allowPauseToFinish[0].await(5, TimeUnit.SECONDS));
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                        throw new AssertionError("Pause interrupted unexpectedly", e);
                    }
                    return ok(AGENT_PAUSED_JSON);
                }
                return ok(AGENT_ACTIVE_JSON);
            }
            throw new AssertionError("unexpected op " + op);
        };

        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()));
        RecordingHost host = new RecordingHost();
        ExecutorService serialSafetyWorker = Executors.newSingleThreadExecutor();
        WorkSessionController controller = new WorkSessionController(
                client, new WorkTestBridge(), new byte[]{1, 2, 3}, host,
                Runnable::run, serialSafetyWorker, Runnable::run, false, false);
        controller.setAgentAuthEpochSupplier(() -> KnownCapabilities.agentAuthEpoch(pc.uuid));
        controller.setAgentAuthAllowedSupplier(() -> KnownCapabilities.agentControlAllowed(pc.uuid));

        try {
            controller.setAgentControlAllowed(true);
            controller.refresh(true, true);

            // Verify each withdrawal vector (hostControl, launch, workstation_agent) followed
            // immediately by re-grant WITHOUT ever calling controller.setAgentControlAllowed(false).
            boolean[][] withdrawals = new boolean[][]{
                    {true, true, false}, // host_control withdrawn
                    {true, false, true}, // launch withdrawn
                    {false, true, true}, // workstation_agent withdrawn
            };
            for (boolean[] w : withdrawals) {
                dispatchedActions.clear();
                pauseStarted[0] = new CountDownLatch(1);
                allowPauseToFinish[0] = new CountDownLatch(1);
                controller.refreshAgentStatus();

                controller.requestAgentPause();
                assertTrue("Pause must start executing on safety lane",
                        pauseStarted[0].await(5, TimeUnit.SECONDS));
                controller.requestAgentApprove();

                // Synchronously withdraw and immediately re-grant in KnownCapabilities before any
                // UI notification runs on controller.
                recordAgentCapabilities(pc, w[0], w[1], w[2]);
                recordAgentCapabilities(pc, true, true, true);

                allowPauseToFinish[0].countDown();
                serialSafetyWorker.submit(() -> { }).get(5, TimeUnit.SECONDS);
                assertEquals("Stale pre-withdrawal Approve must not dispatch after withdraw+regrant",
                        List.of("pause"), dispatchedActions);

                // A fresh Approve queued after re-grant executes normally once awaiting status is current.
                controller.refreshAgentStatus();
                controller.requestAgentApprove();
                serialSafetyWorker.submit(() -> { }).get(5, TimeUnit.SECONDS);
                assertEquals("Fresh Approve queued after re-grant must dispatch",
                        List.of("pause", "approve"), dispatchedActions);
            }
        } finally {
            allowPauseToFinish[0].countDown();
            controller.release();
            serialSafetyWorker.shutdownNow();
        }
    }

    @Test
    public void emergencyTakeoverCompletesAcrossReleaseWhenKnownCapabilitiesRemainAuthorized()
            throws Exception {
        ComputerDetails pc = NativeApiFixtures.nativeHost("takeover-epoch-pc", "Takeover PC", true);
        recordAgentCapabilities(pc, true, true, true);

        CountDownLatch takeoverStarted = new CountDownLatch(1);
        CountDownLatch allowTakeoverToFinish = new CountDownLatch(1);
        CountDownLatch takeoverCompleted = new CountDownLatch(1);
        List<String> dispatchedActions = Collections.synchronizedList(new ArrayList<>());

        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) return ok(STATUS_ACTIVE);
            if ("workstation.agent".equals(op)) return ok(AGENT_ACTIVE_JSON);
            if ("workstation.agent.action".equals(op)) {
                String action = Json.parseObject(arg).getString("action");
                dispatchedActions.add(action);
                takeoverStarted.countDown();
                try {
                    assertTrue(allowTakeoverToFinish.await(5, TimeUnit.SECONDS));
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    throw new AssertionError("Emergency takeover must not be interrupted", e);
                }
                takeoverCompleted.countDown();
                return ok(AGENT_KILLED_JSON);
            }
            throw new AssertionError("unexpected op " + op);
        };

        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()));
        RecordingHost host = new RecordingHost();
        WorkSessionController controller = new WorkSessionController(
                client, new WorkTestBridge(), new byte[]{1, 2, 3}, host);
        controller.setAgentAuthEpochSupplier(() -> KnownCapabilities.agentAuthEpoch(pc.uuid));
        controller.setAgentAuthAllowedSupplier(() -> KnownCapabilities.agentControlAllowed(pc.uuid));
        ExecutorService takeoverWorker =
                org.robolectric.util.ReflectionHelpers.getField(controller, "agentTakeoverWorker");

        try {
            controller.setAgentControlAllowed(true);
            controller.refresh(true, true);

            controller.requestAgentTakeOver();
            assertTrue(takeoverStarted.await(5, TimeUnit.SECONDS));

            // Ordinary controller teardown without revoking KnownCapabilities permissions.
            controller.release();
            allowTakeoverToFinish.countDown();
            assertTrue("Accepted emergency TAKEOVER must complete across ordinary teardown",
                    takeoverCompleted.await(5, TimeUnit.SECONDS));
            assertEquals(List.of("takeover"), dispatchedActions);
            assertTrue(takeoverWorker.awaitTermination(5, TimeUnit.SECONDS));
        } finally {
            allowTakeoverToFinish.countDown();
            controller.release();
        }
    }

    @Test
    public void approveCapturesPendingRequestIdAtEnqueueAndRefusesBlindApprovalWhenAbsent() {
        List<String> sentPayloads = new ArrayList<>();
        final String[] currentStatus = {AGENT_AWAITING_NO_ID_JSON};

        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) return ok(STATUS_ACTIVE);
            if ("workstation.agent".equals(op)) return ok(currentStatus[0]);
            if ("workstation.agent.action".equals(op)) {
                sentPayloads.add(arg);
                Json.Obj req = Json.parseObject(arg);
                String reqId = req.optString("request_id", "");
                if ("req-1".equals(reqId)) {
                    return "{\"error\":{\"kind\":\"api\",\"code\":\"revision_conflict\","
                            + "\"http_status\":409,\"message\":\"stale approval request_id\"}}";
                }
                if ("req-2".equals(reqId)) {
                    return ok(AGENT_ACTIVE_JSON);
                }
                throw new AssertionError("unexpected approve payload: " + arg);
            }
            throw new AssertionError("unexpected op " + op);
        };

        Queue<Runnable> deferredWorker = new ArrayDeque<>();
        ComputerDetails pc = NativeApiFixtures.nativeHost("bind-id-pc", "Bind ID PC", true);
        NativeApiClient client = new NativeApiClient(
                transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto()));
        RecordingHost host = new RecordingHost();
        WorkSessionController controller = new WorkSessionController(
                client, new WorkTestBridge(), new byte[]{1, 2, 3}, host,
                deferredWorker::add, Runnable::run);

        controller.setAgentControlAllowed(true);
        controller.refresh(true, true);
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();

        // 1. Awaiting status WITHOUT pending_request_id: Approve refuses cleanly with zero network traffic.
        assertNull(controller.agentStatus().pendingRequestId);
        controller.requestAgentApprove();
        assertTrue("Blind Approve without pending_request_id must not enqueue network work",
                deferredWorker.isEmpty());
        assertTrue(sentPayloads.isEmpty());
        assertTrue(host.lastFeedbackError);
        assertTrue(host.lastFeedback.contains("no longer pending"));

        // 2. Capture req-1 at enqueue; host returns 409 Conflict when requester was replaced by req-2.
        currentStatus[0] = AGENT_AWAITING_JSON;
        controller.refreshAgentStatus();
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        assertEquals("req-1", controller.agentStatus().pendingRequestId);

        controller.requestAgentApprove();
        assertEquals(1, deferredWorker.size());
        deferredWorker.poll().run();
        assertEquals(1, sentPayloads.size());
        assertEquals("req-1", Json.parseObject(sentPayloads.get(0)).getString("request_id"));
        assertTrue(host.lastFeedbackError);
        assertFalse(host.errors.isEmpty());
        assertEquals(409, host.errors.get(0).getHttpStatus());

        // 3. Refresh picks up req-2; Approve sends req-2 and succeeds!
        currentStatus[0] = AGENT_AWAITING_2_JSON;
        controller.refreshAgentStatus();
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        assertEquals("req-2", controller.agentStatus().pendingRequestId);

        controller.requestAgentApprove();
        while (!deferredWorker.isEmpty()) deferredWorker.poll().run();
        assertEquals(2, sentPayloads.size());
        assertEquals("req-2", Json.parseObject(sentPayloads.get(1)).getString("request_id"));
        assertEquals(NativeWorkstationAgent.State.ACTIVE, controller.agentStatus().state);
        assertNull(controller.agentStatus().pendingRequestId);

        // 4. Once active (pendingRequestId == null), another Approve refuses blindly with zero traffic.
        controller.requestAgentApprove();
        assertTrue(deferredWorker.isEmpty());
        assertEquals(2, sentPayloads.size());

        controller.release();
    }
}
