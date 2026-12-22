package com.limelight.nvstream.http;

import com.limelight.nativeapi.NativeApiFixtures;

import org.junit.Test;

import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.security.cert.Certificate;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLServerSocket;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

/**
 * Another certificate than the pinned one at a PC's address (another PC took its lease, or a second
 * streaming app answers on the same ports): serverinfo says so, so the poll keeps the pairing
 * instead of taking that answer's PairStatus 0 as the PC forgetting this device.
 */
public class ServerInfoCertificateTest {
    private static final String SERVERINFO = "<?xml version=\"1.0\" encoding=\"utf-8\"?><root status_code=\"200\">"
            + "<hostname>Other</hostname><uniqueid>other</uniqueid><HttpsPort>47984</HttpsPort>"
            + "<PairStatus>0</PairStatus><currentgame>0</currentgame><state>SUNSHINE_SERVER_FREE</state></root>";

    @Test
    public void streamAndRefreshUseTheFullKeyOnlyAfterAnExactIdentityMatch() throws Exception {
        try (TestHttpServer server = new TestHttpServer(req -> TestHttpServer.Response.xml(200, SERVERINFO));
             NvHTTP stream = server.newClient()) {
            stream.expectPairedHost("other#48989", "other");
            ComputerDetails initial = stream.getComputerDetails(stream.getServerInfo(true));
            assertEquals("other#48989", initial.uuid);
            assertEquals("other", initial.serverId());
            assertEquals("other#48989", stream.getComputerDetails(true).uuid);
            assertThrows(IOException.class, () -> stream.getComputerDetails(
                    SERVERINFO.replace(">other<", ">other#48989<")));
            stream.expectPairedHost("other#48989", null);
            assertThrows(IOException.class, () -> stream.getServerInfo(true));
            assertThrows(IOException.class, () -> stream.getComputerDetails(true));
        }
    }

    @Test
    public void anotherCertificateIsReportedAndPlainHttpIsNot() throws Exception {
        ExecutorService workers = Executors.newFixedThreadPool(4);
        InetAddress loopback = InetAddress.getLoopbackAddress();
        try (SSLServerSocket tls = otherHostTls(loopback); ServerSocket http = new ServerSocket(0, 4, loopback)) {
            workers.submit(() -> {
                // The handshake fails on the client's pin; nothing else is said.
                while (!tls.isClosed()) {
                    try (Socket socket = tls.accept()) {
                        socket.getInputStream().read();
                    } catch (Exception ignored) {
                    }
                }
                return null;
            });
            workers.submit(() -> {
                while (!http.isClosed()) {
                    try (Socket socket = http.accept()) {
                        BufferedReader reader = new BufferedReader(
                                new InputStreamReader(socket.getInputStream(), StandardCharsets.US_ASCII));
                        String line;
                        while ((line = reader.readLine()) != null && !line.isEmpty()) { }
                        byte[] body = SERVERINFO.getBytes(StandardCharsets.UTF_8);
                        socket.getOutputStream().write(("HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\n"
                                + "Content-Length: " + body.length + "\r\nConnection: close\r\n\r\n")
                                .getBytes(StandardCharsets.US_ASCII));
                        socket.getOutputStream().write(body);
                        socket.getOutputStream().flush();
                    } catch (Exception ignored) {
                    }
                }
                return null;
            });
            ComputerDetails.AddressTuple address =
                    new ComputerDetails.AddressTuple(loopback.getHostAddress(), http.getLocalPort());

            // Pinned to this PC's certificate, another one answers over HTTPS.
            NvHTTP pinned = new NvHTTP(address, tls.getLocalPort(), "1234567890abcdef",
                    NativeApiFixtures.certificate(), NativeApiFixtures.crypto());
            String reply = pinned.getServerInfo(true);
            assertTrue(reply.contains("<uniqueid>other</uniqueid>"));
            assertTrue("another certificate is reported", pinned.serverInfoFromAnotherCertificate());

            pinned.expectPairedHost("other#48989", "other");
            assertThrows(IOException.class, () -> pinned.getServerInfo(true));
            assertThrows(IOException.class, () -> pinned.getComputerDetails(true));

            // Nothing pinned: plain HTTP, as for a PC not paired yet.
            NvHTTP plain = new NvHTTP(address, tls.getLocalPort(), "1234567890abcdef", null, NativeApiFixtures.crypto());
            plain.getServerInfo(true);
            assertFalse(plain.serverInfoFromAnotherCertificate());
        } finally {
            workers.shutdownNow();
        }
    }

    /** A TLS server with its own certificate, not the one the client pins. */
    private static SSLServerSocket otherHostTls(InetAddress at) throws Exception {
        NativeApiFixtures.TlsIdentity other = NativeApiFixtures.otherIdentity();
        char[] password = "test".toCharArray();
        KeyStore store = KeyStore.getInstance("PKCS12");
        store.load(null, null);
        store.setKeyEntry("host", other.keys.getPrivate(), password, new Certificate[] {other.certificate});
        KeyManagerFactory managers = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        managers.init(store, password);
        SSLContext context = SSLContext.getInstance("TLS");
        context.init(managers.getKeyManagers(), null, null);
        return (SSLServerSocket) context.getServerSocketFactory().createServerSocket(0, 4, at);
    }
}
