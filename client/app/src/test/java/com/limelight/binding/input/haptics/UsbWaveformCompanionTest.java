package com.limelight.binding.input.haptics;

import android.app.Application;
import android.content.Context;
import android.hardware.usb.UsbConfiguration;
import android.hardware.usb.UsbConstants;
import android.hardware.usb.UsbDevice;
import android.hardware.usb.UsbDeviceConnection;
import android.hardware.usb.UsbEndpoint;
import android.hardware.usb.UsbInterface;
import android.hardware.usb.UsbManager;
import android.hardware.usb.UsbRequest;
import android.os.Parcelable;

import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;

import com.limelight.binding.input.ControllerHandler;
import com.limelight.nvstream.NvConnection;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.preferences.PreferenceConfiguration;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.Implementation;
import org.robolectric.annotation.Implements;
import org.robolectric.shadow.api.Shadow;
import org.robolectric.shadows.ShadowUsbManager;
import org.robolectric.util.ReflectionHelpers;

import java.nio.ByteBuffer;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(
        sdk = 34,
        application = Application.class,
        shadows = {
                com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class,
                UsbWaveformCompanionTest.BlockingUsbManagerShadow.class,
                UsbWaveformCompanionTest.BlockingUsbConnectionShadow.class,
                UsbWaveformCompanionTest.FakeUsbRequestShadow.class
        },
        instrumentedPackages = "com.limelight.nvstream.jni")
public class UsbWaveformCompanionTest {
    private static volatile CountDownLatch controlEnteredLatch;
    private static volatile CountDownLatch releaseControlLatch;
    private static final AtomicReference<Thread> openThread = new AtomicReference<>();
    private static final AtomicInteger controlCallCount = new AtomicInteger();

    @Implements(UsbManager.class)
    public static class BlockingUsbManagerShadow extends ShadowUsbManager {
        @Override
        @Implementation
        protected UsbDeviceConnection openDevice(UsbDevice device) {
            return Shadow.newInstanceOf(UsbDeviceConnection.class);
        }
    }

    @Implements(UsbDeviceConnection.class)
    public static class BlockingUsbConnectionShadow {
        @Implementation
        protected boolean claimInterface(UsbInterface intf, boolean force) {
            return !force;
        }

        @Implementation
        protected boolean releaseInterface(UsbInterface intf) {
            return true;
        }

        @Implementation
        protected void close() {
        }

        @Implementation
        protected int controlTransfer(
                int requestType, int request, int value, int index,
                byte[] buffer, int length, int timeout) {
            controlCallCount.incrementAndGet();
            openThread.compareAndSet(null, Thread.currentThread());
            CountDownLatch entered = controlEnteredLatch;
            if (entered != null) {
                entered.countDown();
            }
            CountDownLatch gate = releaseControlLatch;
            if (gate != null) {
                try {
                    gate.await(5, TimeUnit.SECONDS);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            }
            return length;
        }
    }

    @Implements(UsbRequest.class)
    public static class FakeUsbRequestShadow {
        @Implementation
        protected boolean initialize(UsbDeviceConnection connection, UsbEndpoint endpoint) {
            return true;
        }

        @Implementation
        protected boolean queue(ByteBuffer buffer) {
            return true;
        }

        @Implementation
        protected boolean cancel() {
            return true;
        }

        @Implementation
        protected void close() {
        }
    }

    private Context context;
    private ShadowUsbManager shadowUsb;
    private ControllerHandler handler;
    private UsbWaveformCompanion companion;

    @Before
    public void setUp() {
        controlEnteredLatch = null;
        releaseControlLatch = null;
        openThread.set(null);
        controlCallCount.set(0);

        context = RuntimeEnvironment.getApplication();
        shadowUsb = Shadow.extract(context.getSystemService(Context.USB_SERVICE));
        NvConnection conn = new NvConnection(
                null,
                new ComputerDetails.AddressTuple("127.0.0.1", 47989),
                47984,
                "test",
                new StreamConfiguration.Builder().build(),
                null,
                null);
        handler = new ControllerHandler(
                Robolectric.buildActivity(android.app.Activity.class).create().get(),
                conn,
                null,
                new PreferenceConfiguration()) {
            @Override
            public short findUniqueInputSlotForUsb(int vendorId, int productId) {
                return (short) 0;
            }
        };
    }

    @After
    public void tearDown() {
        if (releaseControlLatch != null) {
            releaseControlLatch.countDown();
        }
        if (companion != null) {
            companion.stop();
        }
        UsbWaveformCompanion.clearForwardingHolds();
    }

    private static UsbDevice fakeKishiUltra(String deviceName) {
        UsbEndpoint endpoint = ReflectionHelpers.callConstructor(
                UsbEndpoint.class,
                ReflectionHelpers.ClassParameter.from(int.class, UsbConstants.USB_DIR_OUT | 0x04),
                ReflectionHelpers.ClassParameter.from(int.class, UsbConstants.USB_ENDPOINT_XFER_INT),
                ReflectionHelpers.ClassParameter.from(
                        int.class, WaveformBackendRegistry.KishiUsbHapticProfile.HAPTICS_MAX_PACKET_SIZE),
                ReflectionHelpers.ClassParameter.from(int.class, 1));

        UsbInterface iface = ReflectionHelpers.callConstructor(
                UsbInterface.class,
                ReflectionHelpers.ClassParameter.from(
                        int.class, WaveformBackendRegistry.KishiUsbHapticProfile.HAPTICS_INTERFACE_ID),
                ReflectionHelpers.ClassParameter.from(int.class, 0),
                ReflectionHelpers.ClassParameter.from(String.class, "Kishi Sensa"),
                ReflectionHelpers.ClassParameter.from(int.class, UsbConstants.USB_CLASS_HID),
                ReflectionHelpers.ClassParameter.from(int.class, 0),
                ReflectionHelpers.ClassParameter.from(int.class, 0));
        ReflectionHelpers.callInstanceMethod(
                iface,
                "setEndpoints",
                ReflectionHelpers.ClassParameter.from(Parcelable[].class, new Parcelable[]{endpoint}));

        UsbDevice device = Shadow.newInstanceOf(UsbDevice.class);
        ReflectionHelpers.setField(device, "mName", deviceName);
        ReflectionHelpers.setField(device, "mVendorId", WaveformBackendRegistry.VID_RAZER);
        ReflectionHelpers.setField(device, "mProductId", WaveformBackendRegistry.PID_KISHI_ULTRA);
        ReflectionHelpers.setField(device, "mConfigurations", new UsbConfiguration[0]);
        ReflectionHelpers.setField(device, "mInterfaces", new UsbInterface[]{iface});
        return device;
    }

    private static void awaitRouteReady(UsbWaveformCompanion companion, String deviceKey)
            throws InterruptedException {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
        while (System.nanoTime() < deadline) {
            for (WaveformBackendRegistry.RouteSnapshot snap : companion.getRoutes()) {
                if (deviceKey.equals(snap.deviceKey)
                        && snap.availability == WaveformBackendRegistry.Availability.READY) {
                    return;
                }
            }
            Thread.sleep(10);
        }
        fail("Timed out waiting for companion route READY for " + deviceKey + ": " + companion.getRoutes());
    }

    @Test
    public void refreshOffloadsBlockingUsbOpenOffCallerThread() throws Exception {
        UsbDevice kishi = fakeKishiUltra("/dev/bus/usb/001/050");
        shadowUsb.addOrUpdateUsbDevice(kishi, true);

        CountDownLatch entered = new CountDownLatch(1);
        CountDownLatch release = new CountDownLatch(1);
        controlEnteredLatch = entered;
        releaseControlLatch = release;

        companion = new UsbWaveformCompanion(context, handler, dev -> false);

        long startNs = System.nanoTime();
        companion.refresh();
        long refreshMs = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - startNs);
        assertTrue("refresh() blocked caller thread: " + refreshMs + "ms", refreshMs < 100L);
        assertTrue("USB open did not begin on background executor", entered.await(3, TimeUnit.SECONDS));
        assertNotNull(openThread.get());
        assertNotEquals("controlTransfer ran on caller thread", Thread.currentThread(), openThread.get());
        assertEquals("UsbWaveformCompanion", openThread.get().getName());

        release.countDown();
        awaitRouteReady(companion, kishi.getDeviceName());
    }

    @Test
    public void stopToggleTestAndCancelAllTestsNeverBlockCallerOnUsbControlTransfer() throws Exception {
        UsbDevice kishi = fakeKishiUltra("/dev/bus/usb/001/051");
        shadowUsb.addOrUpdateUsbDevice(kishi, true);

        companion = new UsbWaveformCompanion(context, handler, dev -> false);
        companion.start();
        awaitRouteReady(companion, kishi.getDeviceName());

        // Block any subsequent USB control transfers (test enable, test disable, motor off).
        CountDownLatch entered = new CountDownLatch(1);
        CountDownLatch release = new CountDownLatch(1);
        controlEnteredLatch = entered;
        releaseControlLatch = release;

        long t0 = System.nanoTime();
        companion.toggleTestPulse(kishi.getDeviceName());
        assertTrue(TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - t0) < 100L);
        assertTrue(entered.await(3, TimeUnit.SECONDS));

        long t1 = System.nanoTime();
        companion.cancelAllTests();
        companion.stop();
        long stopMs = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - t1);
        assertTrue("cancelAllTests()/stop() blocked caller thread: " + stopMs + "ms", stopMs < 150L);

        release.countDown();
    }

    @Test
    public void releaseDeviceForForwardingOffloadsTeardownAndMarksRouteBusyImmediately() throws Exception {
        UsbDevice kishi = fakeKishiUltra("/dev/bus/usb/001/052");
        shadowUsb.addOrUpdateUsbDevice(kishi, true);

        companion = new UsbWaveformCompanion(context, handler, dev -> false);
        companion.start();
        awaitRouteReady(companion, kishi.getDeviceName());

        CountDownLatch release = new CountDownLatch(1);
        releaseControlLatch = release;

        long startNs = System.nanoTime();
        UsbWaveformCompanion.releaseActiveDevice(kishi);
        long releaseMs = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - startNs);
        assertTrue("releaseActiveDevice() blocked caller thread: " + releaseMs + "ms", releaseMs < 100L);

        WaveformBackendRegistry.RouteSnapshot found = null;
        for (WaveformBackendRegistry.RouteSnapshot snap : companion.getRoutes()) {
            if (kishi.getDeviceName().equals(snap.deviceKey)) {
                found = snap;
            }
        }
        assertNotNull(found);
        assertEquals(WaveformBackendRegistry.Availability.BUSY, found.availability);

        release.countDown();
        assertTrue(UsbWaveformCompanion.awaitDeviceRelease(kishi, 3000L));
    }

    @Test
    public void kishiStopAsyncDoesNotJoinBlockedTestThread() throws Exception {
        UsbDevice kishi = fakeKishiUltra("/dev/bus/usb/001/053");
        shadowUsb.addOrUpdateUsbDevice(kishi, true);
        UsbManager usbManager = (UsbManager) context.getSystemService(Context.USB_SERVICE);
        KishiUsbHapticsSink sink = KishiUsbHapticsSink.open(usbManager, kishi);
        assertNotNull(sink);

        try {
            CountDownLatch entered = new CountDownLatch(1);
            CountDownLatch release = new CountDownLatch(1);
            controlEnteredLatch = entered;
            releaseControlLatch = release;

            sink.testChannels();
            assertTrue(entered.await(3, TimeUnit.SECONDS));

            long startNs = System.nanoTime();
            sink.stopAsync();
            long stopAsyncMs = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - startNs);
            assertTrue("stopAsync() blocked caller: " + stopAsyncMs + "ms", stopAsyncMs < 50L);
            assertFalse(sink.isOperational());
            assertFalse(sink.isTesting());

            release.countDown();
            assertTrue(sink.awaitShutdown(3000L));
        } finally {
            if (releaseControlLatch != null) {
                releaseControlLatch.countDown();
            }
            sink.stopAsync();
        }
    }
}
