/**
 * Focused regression tests for Wave 7 LOW findings in {@code com.limelight.nativeapi}:
 * AAU-52 DER/PEM caching in {@link HostEndpoint} and AAU-53 legacy migration caching in {@link HiddenStore}.
 */
package com.limelight.nativeapi;

import android.app.Application;
import android.content.Context;
import android.content.SharedPreferences;

import com.limelight.AppView;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.LimelightCryptoProvider;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.math.BigInteger;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.cert.X509Certificate;
import java.util.Collections;
import java.util.Date;
import java.util.concurrent.atomic.AtomicInteger;

import org.bouncycastle.asn1.x500.X500Name;
import org.bouncycastle.cert.jcajce.JcaX509CertificateConverter;
import org.bouncycastle.cert.jcajce.JcaX509v3CertificateBuilder;
import org.bouncycastle.operator.jcajce.JcaContentSignerBuilder;

import static org.junit.Assert.*;

/** Regression tests for AAU-52 and AAU-53 in {@code com.limelight.nativeapi}. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class NativeApiLowFixesTest {
    @After
    public void tearDown() {
        Application app = RuntimeEnvironment.getApplication();
        app.getSharedPreferences("HiddenGames", Context.MODE_PRIVATE).edit().clear().commit();
        app.getSharedPreferences(AppView.HIDDEN_APPS_PREF_FILENAME, Context.MODE_PRIVATE).edit().clear().commit();
    }

    @Test
    public void aau52_hostEndpointReusesEncodedDerPkcs8AndServerPem() throws Exception {
        ComputerDetails host = NativeApiFixtures.nativeHost("pc", "PC", true);
        LimelightCryptoProvider crypto = NativeApiFixtures.crypto();

        HostEndpoint first = HostEndpoint.of(host, "unique", crypto);
        HostEndpoint second = HostEndpoint.of(host, "unique", crypto);
        assertNotNull(first);
        assertNotNull(second);
        assertSame("identical server X509Certificate instance must reuse cached PEM",
                first.serverCertificatePem, second.serverCertificatePem);
        assertSame("identical client cert instance must reuse cached DER",
                first.clientCertificateDer, second.clientCertificateDer);
        assertSame("identical client key instance must reuse cached PKCS#8",
                first.clientPrivateKeyPkcs8, second.clientPrivateKeyPkcs8);

        com.limelight.nvstream.http.TestHttpServer.ensureIdentities();
        X509Certificate otherCert = com.limelight.nvstream.http.TestHttpServer.otherCert();
        host.serverCert = otherCert;
        HostEndpoint third = HostEndpoint.of(host, "unique", crypto);
        assertNotNull(third);
        assertNotEquals("new serverCert instance must recompute PEM",
                first.serverCertificatePem, third.serverCertificatePem);
    }

    @Test
    public void theEndpointCarriesTheHostTheIdentityAndAPemCertificate() {
        ComputerDetails host = NativeApiFixtures.nativeHost("pc", "PC", true);
        LimelightCryptoProvider crypto = NativeApiFixtures.crypto();
        HostEndpoint endpoint = HostEndpoint.of(host, "unique", crypto);
        assertNotNull(endpoint);
        assertEquals(host.activeAddress.address, endpoint.address);
        assertEquals(47989, endpoint.httpPort);
        assertEquals(47984, endpoint.httpsPort);
        assertEquals("unique", endpoint.uniqueId);
        assertTrue(endpoint.serverCertificatePem.startsWith("-----BEGIN CERTIFICATE-----\n"));
        assertTrue(endpoint.serverCertificatePem.endsWith("\n-----END CERTIFICATE-----\n"));
        for (String line : endpoint.serverCertificatePem.split("\n")) {
            assertTrue(line, line.length() <= 64 || line.startsWith("-----"));
        }
        assertTrue(endpoint.clientCertificateDer.length > 0);
        assertTrue(endpoint.clientPrivateKeyPkcs8.length > 0);
        HostEndpoint fixture = NativeApiFixtures.endpoint(host, "unique", crypto);
        assertNotNull(fixture);
        assertEquals("pure-JVM fixture PEM must match Android Base64 output exactly",
                endpoint.serverCertificatePem, fixture.serverCertificatePem);
        assertArrayEquals(endpoint.clientCertificateDer, fixture.clientCertificateDer);
        assertArrayEquals(endpoint.clientPrivateKeyPkcs8, fixture.clientPrivateKeyPkcs8);
        host.serverCert = null;
        assertNull(HostEndpoint.of(host, "unique", crypto));
        assertNull(NativeApiFixtures.endpoint(host, "unique", crypto));
    }

    @Test
    public void aau53_hiddenStoreCachesLegacyCheckAndInvalidatesOnLegacyWrite() {
        Application app = RuntimeEnvironment.getApplication();
        AtomicInteger getAllCalls = new AtomicInteger();
        SharedPreferences legacyPrefs = app.getSharedPreferences(AppView.HIDDEN_APPS_PREF_FILENAME, Context.MODE_PRIVATE);
        SharedPreferences countingLegacy = (SharedPreferences) java.lang.reflect.Proxy.newProxyInstance(
                SharedPreferences.class.getClassLoader(),
                new Class<?>[] {SharedPreferences.class},
                (proxy, method, args) -> {
                    if ("getAll".equals(method.getName())) {
                        getAllCalls.incrementAndGet();
                    }
                    return method.invoke(legacyPrefs, args);
                });
        Context wrapped = new android.content.ContextWrapper(app) {
            @Override public Context getApplicationContext() {
                return this;
            }
            @Override public SharedPreferences getSharedPreferences(String name, int mode) {
                if (AppView.HIDDEN_APPS_PREF_FILENAME.equals(name)) return countingLegacy;
                return super.getSharedPreferences(name, mode);
            }
        };

        HiddenStore.Preferences store = new HiddenStore.Preferences(wrapped);
        assertEquals(1, getAllCalls.get());
        store.of("pc");
        store.ids("pc");
        new HiddenStore.Preferences(wrapped);
        assertEquals("subsequent HiddenStore constructions without legacy writes must skip getAll()",
                1, getAllCalls.get());

        // Simulating a legacy write (matching test setups) invalidates legacyChecked.
        legacyPrefs.edit().putStringSet("pc", Collections.singleton("7")).commit();
        HiddenStore.Preferences afterWrite = new HiddenStore.Preferences(wrapped);
        assertEquals(2, getAllCalls.get());
        assertTrue(afterWrite.of("pc").contains(7));
    }
}
