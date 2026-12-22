package com.limelight.nvstream.http;

import com.limelight.nvstream.jni.Json;
import com.limelight.nvstream.jni.NightjarHttpJni;

import org.junit.Test;

import java.io.StringReader;
import java.util.LinkedList;
import java.util.concurrent.atomic.AtomicInteger;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;

public class NvHTTPTest {
    @Test
    public void liveServerInfoAddsMetadataWithoutReplacingTheManagersConfirmedEndpoint() throws Exception {
        String xml = "<root status_code=\"200\"><uniqueid>stable</uniqueid>"
                + "<state>MJOLNIR_STATE_SERVER_FREE</state><GfeVersion>3.23.0.74</GfeVersion>"
                + "<mac>00:00:00:00:00:00</mac><LocalIP>192.0.2.77</LocalIP></root>";
        Json.Obj raw = NvHttpJson.unwrapOkObj(NightjarHttpJni.parseServerInfoXml(xml, 47989, false), true);
        // A standalone lookup has only the PC's advertised address.
        assertEquals(new ComputerDetails.AddressTuple("192.0.2.77", 47989),
                NvHttpJson.detailsFromSnapshot(raw, 47989).localAddress);

        ComputerDetails merged = new ComputerDetails();
        ComputerDetails.AddressTuple confirmed = new ComputerDetails.AddressTuple("127.0.0.1", 48020);
        merged.localAddress = confirmed;
        merged.macAddress = "02:00:00:00:00:01";
        merged.pairState = PairingManager.PairState.PAIRED;
        NvHTTP.applyServerInfoSnapshot(merged, raw);

        assertSame(confirmed, merged.localAddress);
        assertEquals("02:00:00:00:00:01", merged.macAddress);
        assertEquals(PairingManager.PairState.PAIRED, merged.pairState);
        assertTrue(merged.sessionIdle);
        assertTrue(merged.nvidiaServer);
    }

    @Test
    public void appListStripsLegacyOrderZeroWidthPrefixFromAppTitle() throws Exception {
        LinkedList<NvApp> apps = NvHTTP.getAppListByReader(new StringReader(
                "<root status_code=\"200\">" +
                        "<App><ID>1</ID><AppTitle>&#x200b;&#x200c;MoonDeckStream</AppTitle></App>" +
                        "<App><ID>2</ID><AppTitle>Desktop</AppTitle></App>" +
                        "</root>"));
        assertEquals(2, apps.size());
        assertEquals("MoonDeckStream", apps.get(0).getAppName());
        assertEquals("Desktop", apps.get(1).getAppName());
    }

    @Test
    public void serverInfoGettersReuseParsedSnapshotUntilXmlChanges() throws Exception {
        String xmlA = "<root status_code=\"200\">" +
                "<appversion>7.1.431.-1</appversion>" +
                "<GfeVersion>3.23.0.74</GfeVersion>" +
                "<PairStatus>1</PairStatus>" +
                "<ServerCodecModeSupport>259</ServerCodecModeSupport>" +
                "<currentgame>42</currentgame>" +
                "<state>SUNSHINE_SERVER_BUSY</state>" +
                "</root>";
        String xmlB = "<root status_code=\"200\">" +
                "<appversion>7.1.432.-1</appversion>" +
                "<PairStatus>0</PairStatus>" +
                "<ServerCodecModeSupport>3</ServerCodecModeSupport>" +
                "<currentgame>0</currentgame>" +
                "</root>";

        AtomicInteger parseCalls = new AtomicInteger();
        try (NvHTTP http = new NvHTTP(new ComputerDetails.AddressTuple("127.0.0.1", 47989), 47984,
                "0123456789abcdef", null, null, (raw, port, strict) -> {
            parseCalls.incrementAndGet();
            return NightjarHttpJni.parseServerInfoXml(raw, port, strict);
        })) {
            assertEquals("7.1.431.-1", http.getServerVersion(xmlA));
            assertEquals(PairingManager.PairState.PAIRED, http.getPairState(xmlA));
            assertEquals(259L, http.getServerCodecModeSupport(xmlA));
            assertEquals(42, http.getCurrentGame(xmlA));
            assertEquals(1, parseCalls.get());

            assertEquals("7.1.432.-1", http.getServerVersion(xmlB));
            assertEquals(PairingManager.PairState.NOT_PAIRED, http.getPairState(xmlB));
            assertEquals(3L, http.getServerCodecModeSupport(xmlB));
            assertEquals(0, http.getCurrentGame(xmlB));
            assertEquals(2, parseCalls.get());
        }
    }
}
