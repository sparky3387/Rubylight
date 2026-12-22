package com.limelight.nvstream.http;

import com.limelight.nativeapi.NativeApiFixtures;

import org.junit.BeforeClass;
import org.junit.Test;

import java.io.IOException;

import static org.junit.Assert.*;

public class PairingManagerTest {
    @BeforeClass
    public static void createIdentity() throws Exception {
        TestHttpServer.ensureIdentities();
    }

    @Test
    public void pairedCertificateCannotBeReplacedByAnotherCertificate() throws Exception {
        try (TestHttpServer wrongHost = new TestHttpServer(req -> TestHttpServer.Response.json(
                200, "{\"version\":1,\"sampled_at_unix_ms\":1791712800000,\"interval_ms\":1000,\"cpu\":{},\"gpus\":[]}"))) {
            NvHTTP http = new NvHTTP(
                    new ComputerDetails.AddressTuple("127.0.0.1", wrongHost.httpPort()),
                    wrongHost.httpsPort(),
                    "client",
                    TestHttpServer.otherCert(),
                    NativeApiFixtures.crypto());
            assertThrows(IOException.class, http::getHardwareMetrics);
            assertEquals(0, wrongHost.requests().size());
        }
    }

    @Test
    public void pairedLeafRemainsTrustedForHttpsHostCalls() throws Exception {
        try (TestHttpServer server = new TestHttpServer(req -> TestHttpServer.Response.xml(
                200, "<root status_code=\"200\"><uniqueid>host-1</uniqueid><state>SUNSHINE_SERVER_FREE</state><PairStatus>1</PairStatus></root>"))) {
            NvHTTP http = server.newClient(true);
            String reply = http.getServerInfo(true);
            assertTrue(reply.contains("<uniqueid>host-1</uniqueid>"));
            assertFalse(http.serverInfoFromAnotherCertificate());
            assertEquals("https", server.requests().get(0).scheme);
        }
    }

    @Test
    public void unpairedHostsCannotMakeAuthenticatedHttpsCalls() throws Exception {
        try (TestHttpServer server = new TestHttpServer(req -> TestHttpServer.Response.xml(
                200, "<root status_code=\"200\"><uniqueid>host-1</uniqueid><state>SUNSHINE_SERVER_FREE</state><PairStatus>1</PairStatus></root>"))) {
            NvHTTP http = server.newClient(false);
            assertTrue(http.getServerInfo(true).contains("host-1"));
            assertThrows(IOException.class, http::getHardwareMetrics);
        }
    }
}
