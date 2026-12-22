package com.limelight.computers;

import com.limelight.R;
import com.limelight.nvstream.http.PairingLink;
import com.limelight.nvstream.http.PairingManager.PairState;

import org.bouncycastle.asn1.x500.X500Name;
import org.bouncycastle.cert.jcajce.JcaX509CertificateConverter;
import org.bouncycastle.cert.jcajce.JcaX509v3CertificateBuilder;
import org.bouncycastle.operator.jcajce.JcaContentSignerBuilder;
import org.junit.Test;

import java.math.BigInteger;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.cert.X509Certificate;
import java.util.Date;

import static org.junit.Assert.*;

public class HostActionsLinkTest {
    @Test
    public void onlyReadableModelsAreNamedInThePairingInstructions() {
        assertEquals("moto g(60)", HostFlowRoutes.pairingModel("moto g(60)"));
        assertEquals("遊戲機 2", HostFlowRoutes.pairingModel("遊戲機 2"));
        for (String model : new String[] {null, "", "   ", " Unknown ", "\u00a0", "A\nB", "A\u2028B",
                "A\u202eB", "A<B", "A%B", "A`B", "A\\B", "A".repeat(65)}) {
            assertNull(model, HostFlowRoutes.pairingModel(model));
        }
    }

    @Test
    public void aLinkPairsAgainUntilACertificateIsPinned() throws Exception {
        com.limelight.nvstream.http.TestHttpServer.ensureIdentities();
        X509Certificate pinned = com.limelight.nvstream.http.TestHttpServer.hostCert();
        PairingLink link = PairingLink.parse("rubylight://pair?v=1&host=pc&port=47989&otp=1234&fp=" + "00".repeat(32));
        assertNotNull(link);

        // A PIN pairing keeps trusting the host's answer, as before.
        assertTrue(HostActions.alreadyPaired(PairState.PAIRED, null, null));
        // A link with nothing pinned pairs, so the link's fingerprint is checked before anything is trusted.
        assertFalse(HostActions.alreadyPaired(PairState.PAIRED, link, null));
        // With a certificate pinned, the pinned one is compared with the link instead.
        assertTrue(HostActions.alreadyPaired(PairState.PAIRED, link, pinned));
        assertFalse(link.matches(pinned));
        assertFalse(HostActions.alreadyPaired(PairState.NOT_PAIRED, link, pinned));
        assertFalse(HostActions.alreadyPaired(PairState.NOT_PAIRED, null, null));
    }

    @Test
    public void aRefusedPairingSaysWhatToDoInsteadOfBlamingTheNetwork() {
        // A replayed or expired QR code is refused by the host with an HTTP error; it used to show the
        // network and firewall advice.
        assertEquals(R.string.pair_qr_incorrect_pin, HostActions.refusalMessage(true, false));
        assertEquals(R.string.pair_otp_incorrect_pin, HostActions.refusalMessage(false, true));
        assertEquals(R.string.pair_fail, HostActions.refusalMessage(false, false));
        assertNotEquals(R.string.pair_connection_fix, HostActions.refusalMessage(true, false));
        // Only a refusal: the host's "no one-time pairing code is live" is status 400 (PairingManagerTest); a 503
        // or a 5xx is no answer.
        assertTrue(HostActions.refused(400));
        assertTrue(HostActions.refused(403));
        assertFalse(HostActions.refused(503));
        assertFalse(HostActions.refused(599));
    }

    @Test
    public void eachPairingFailureSaysWhatFailedAndAPcThatFailsItsCheckReadsAsASecurityFailure() {
        assertEquals(R.string.pair_incorrect_pin, HostActions.failureMessage(PairState.PIN_WRONG, false, false, false));
        assertEquals(R.string.pair_otp_incorrect_pin, HostActions.failureMessage(PairState.PIN_WRONG, false, true, false));
        assertEquals(R.string.pair_qr_incorrect_pin, HostActions.failureMessage(PairState.PIN_WRONG, true, false, false));
        assertEquals(R.string.pair_already_in_progress, HostActions.failureMessage(PairState.ALREADY_IN_PROGRESS, false, false, true));
        // Never the PC's game or an ended request: a PC that cannot prove who it is may be another device.
        assertEquals(R.string.pair_unverified, HostActions.failureMessage(PairState.SERVER_UNVERIFIED, false, false, true));
        assertEquals(R.string.pair_fail, HostActions.failureMessage(PairState.FAILED, false, false, false));
        assertEquals(R.string.pair_pc_ingame, HostActions.failureMessage(PairState.FAILED, false, false, true));
    }
}
