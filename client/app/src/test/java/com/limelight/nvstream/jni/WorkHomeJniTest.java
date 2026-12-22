/** Android's Work page selection through the shared home policy. */
package com.limelight.nvstream.jni;

import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import org.junit.Test;

public class WorkHomeJniTest {
    @Test
    public void onlyRestoresWorkWithALiveOffer() {
        assertFalse(NightjarJni.openWorkHome(false, false));
        assertFalse(NightjarJni.openWorkHome(true, false));
        assertFalse(NightjarJni.openWorkHome(false, true));
        assertTrue(NightjarJni.openWorkHome(true, true));
    }

    @Test
    public void unavailablePolicyFallsBackToGames() {
        NightjarJni.forceUnavailableForTest(new UnsatisfiedLinkError("no library"));
        try {
            assertFalse(NightjarJni.openWorkHome(true, true));
        } finally {
            NightjarJni.forceUnavailableForTest(null);
        }
    }
}
