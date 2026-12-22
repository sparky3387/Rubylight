/** A Files button must still refer to the same online pairing at selection time. */
package com.limelight.files;

import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.PairingManager;

import org.junit.Test;

import static org.junit.Assert.*;

public class FilePcPickerTest {
    @Test public void rechecksCurrentPairingEndpointAndNativeAvailability() {
        ComputerDetails pc = NativeApiFixtures.nativeHost("pc", "PC", true);
        ComputerDetails now = new ComputerDetails(pc);
        assertTrue(FilePcPicker.matches(pc, now));
        assertFalse(FilePcPicker.matches(pc, null));
        assertFalse(FilePcPicker.matches(pc, NativeApiFixtures.classicHost("pc", "PC")));
        assertFalse(FilePcPicker.matches(pc, NativeApiFixtures.nativeHost("pc", "PC", false)));
        now.uuid = "other";
        assertFalse(FilePcPicker.matches(pc, now));
        now = new ComputerDetails(pc);
        now.pairState = PairingManager.PairState.NOT_PAIRED;
        assertFalse(FilePcPicker.matches(pc, now));
        now = new ComputerDetails(pc);
        now.httpsPort++;
        assertFalse(FilePcPicker.matches(pc, now));
        now = new ComputerDetails(pc);
        now.serverCert = NativeApiFixtures.hostIdentity().certificate;
        assertFalse(FilePcPicker.matches(pc, now));
    }
}
