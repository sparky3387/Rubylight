/** Tests synchronous workstation agent authorization epoch tracking in {@link KnownCapabilities}. */
package com.limelight.nativeapi;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import org.junit.After;
import org.junit.Test;

import java.util.concurrent.atomic.AtomicLong;

/** Verifies synchronous epoch increments on agent-control withdrawal, disconnect, forget and clear. */
public class KnownCapabilitiesTest {
    private static String capsJson(String uuid, boolean agentFeature, boolean launch, boolean hostControl) {
        return "{\"api_version\":1,"
                + "\"host\":{\"name\":\"Work PC\",\"version\":\"8.0.0\",\"unique_id\":\"" + uuid + "\"},"
                + "\"features\":[\"workstation.control.v1\""
                + (agentFeature ? ",\"workstation_agent\"" : "")
                + "],\"permissions\":{\"list\":true,\"view\":true,"
                + "\"launch\":" + launch + ",\"host_control\":" + hostControl + "}}";
    }

    @After
    public void tearDown() {
        KnownCapabilities.clear();
    }

    @Test
    public void agentAuthEpochIncrementsSynchronouslyOnWithdrawalDisconnectForgetAndClear() {
        String pcA = "pc-alpha";
        String pcB = "pc-beta";

        KnownCapabilities.record(pcA, capsJson(pcA, true, true, true));
        KnownCapabilities.record(pcB, capsJson(pcB, true, true, true));
        assertTrue(KnownCapabilities.agentControlAllowed(pcA));
        assertTrue(KnownCapabilities.agentControlAllowed(pcB));

        long initialA = KnownCapabilities.agentAuthEpoch(pcA);
        long initialB = KnownCapabilities.agentAuthEpoch(pcB);

        // Routine refresh with unchanged authorization preserves the epoch.
        KnownCapabilities.record(pcA, capsJson(pcA, true, true, true));
        assertEquals(initialA, KnownCapabilities.agentAuthEpoch(pcA));
        assertTrue(KnownCapabilities.agentControlAllowed(pcA));

        // Observer sees the incremented epoch synchronously at mutation time.
        AtomicLong observedEpochDuringCallback = new AtomicLong(-1L);
        KnownCapabilities.Listener observer = id -> {
            if (pcA.equals(id)) {
                observedEpochDuringCallback.set(KnownCapabilities.agentAuthEpoch(pcA));
            }
        };
        KnownCapabilities.observe(observer);
        try {
            // 1. Dropping host_control bumps epoch synchronously; immediate re-grant keeps new epoch.
            KnownCapabilities.record(pcA, capsJson(pcA, true, true, false));
            long afterHostControlLoss = KnownCapabilities.agentAuthEpoch(pcA);
            assertFalse(KnownCapabilities.agentControlAllowed(pcA));
            assertTrue(afterHostControlLoss > initialA);
            assertEquals(afterHostControlLoss, observedEpochDuringCallback.get());
            assertEquals("Unrelated host epoch must not change",
                    initialB, KnownCapabilities.agentAuthEpoch(pcB));

            KnownCapabilities.record(pcA, capsJson(pcA, true, true, true));
            assertTrue(KnownCapabilities.agentControlAllowed(pcA));
            assertEquals(afterHostControlLoss, KnownCapabilities.agentAuthEpoch(pcA));

            // 2. Dropping launch bumps epoch synchronously.
            KnownCapabilities.record(pcA, capsJson(pcA, true, false, true));
            long afterLaunchLoss = KnownCapabilities.agentAuthEpoch(pcA);
            assertFalse(KnownCapabilities.agentControlAllowed(pcA));
            assertTrue(afterLaunchLoss > afterHostControlLoss);
            KnownCapabilities.record(pcA, capsJson(pcA, true, true, true));
            assertEquals(afterLaunchLoss, KnownCapabilities.agentAuthEpoch(pcA));

            // 3. Dropping workstation_agent bumps epoch synchronously.
            KnownCapabilities.record(pcA, capsJson(pcA, false, true, true));
            long afterFeatureLoss = KnownCapabilities.agentAuthEpoch(pcA);
            assertFalse(KnownCapabilities.agentControlAllowed(pcA));
            assertTrue(afterFeatureLoss > afterLaunchLoss);
            KnownCapabilities.record(pcA, capsJson(pcA, true, true, true));
            assertEquals(afterFeatureLoss, KnownCapabilities.agentAuthEpoch(pcA));

            // 4. Failed capability read (null listing) revokes current state and bumps epoch.
            KnownCapabilities.finish(pcA, KnownCapabilities.begin(pcA), null);
            long afterFailedRead = KnownCapabilities.agentAuthEpoch(pcA);
            assertFalse(KnownCapabilities.agentControlAllowed(pcA));
            assertTrue(afterFailedRead > afterFeatureLoss);
            KnownCapabilities.record(pcA, capsJson(pcA, true, true, true));
            assertEquals(afterFailedRead, KnownCapabilities.agentAuthEpoch(pcA));

            // 5. disconnected() revokes current state and bumps epoch.
            KnownCapabilities.disconnected(pcA);
            long afterDisconnect = KnownCapabilities.agentAuthEpoch(pcA);
            assertFalse(KnownCapabilities.agentControlAllowed(pcA));
            assertTrue(afterDisconnect > afterFailedRead);
            KnownCapabilities.record(pcA, capsJson(pcA, true, true, true));
            assertEquals(afterDisconnect, KnownCapabilities.agentAuthEpoch(pcA));

            // 6. forget() removes entry and bumps epoch; repeated forget() still keeps of/current null.
            KnownCapabilities.forget(pcA);
            long afterForget = KnownCapabilities.agentAuthEpoch(pcA);
            assertFalse(KnownCapabilities.agentControlAllowed(pcA));
            assertEquals(null, KnownCapabilities.of(pcA));
            assertEquals(null, KnownCapabilities.current(pcA));
            assertTrue(afterForget > afterDisconnect);
            KnownCapabilities.record(pcA, capsJson(pcA, true, true, true));
            assertEquals(afterForget, KnownCapabilities.agentAuthEpoch(pcA));

            // 7. clear() bumps every host monotonically (never resets to 0 / no ABA).
            KnownCapabilities.clear();
            long afterClearA = KnownCapabilities.agentAuthEpoch(pcA);
            long afterClearB = KnownCapabilities.agentAuthEpoch(pcB);
            assertFalse(KnownCapabilities.agentControlAllowed(pcA));
            assertFalse(KnownCapabilities.agentControlAllowed(pcB));
            assertTrue(afterClearA > afterForget);
            assertTrue(afterClearB > initialB);
        } finally {
            KnownCapabilities.removeObserver(observer);
        }
    }

    @Test
    public void forgetAndDisconnectedPreserveObserverAndPresenceSemantics() {
        String pc = "pc-presence";
        AtomicLong notifications = new AtomicLong(0L);
        KnownCapabilities.Listener observer = id -> {
            if (pc.equals(id)) notifications.incrementAndGet();
        };
        KnownCapabilities.observe(observer);
        try {
            KnownCapabilities.forget(pc);
            assertEquals(0L, notifications.get());
            KnownCapabilities.disconnected(pc);
            assertEquals(0L, notifications.get());

            KnownCapabilities.record(pc, capsJson(pc, true, true, true));
            assertEquals(1L, notifications.get());

            KnownCapabilities.forget(pc);
            assertEquals(2L, notifications.get());
            KnownCapabilities.forget(pc);
            assertEquals(2L, notifications.get());
            KnownCapabilities.disconnected(pc);
            assertEquals(2L, notifications.get());
        } finally {
            KnownCapabilities.removeObserver(observer);
        }
    }
}
