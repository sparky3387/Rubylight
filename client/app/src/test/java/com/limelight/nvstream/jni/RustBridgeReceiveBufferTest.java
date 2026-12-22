package com.limelight.nvstream.jni;

import android.app.Application;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import static org.junit.Assert.assertEquals;

/** The report's receive buffer comes through MoonBridge from the engine, with safe fallbacks when unavailable. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class,
        shadows = com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class RustBridgeReceiveBufferTest {
    @Test
    public void theReceiveBufferComesFromTheEngine() {
        NightjarJni.ensureLoaded();
        assertEquals(NightjarJni.getVideoReceiveBufferInfo(), MoonBridge.getVideoReceiveBufferInfo());
    }

    @Test
    public void unavailableLibraryReturnsSafeDefaultsWithoutThrowing() {
        NightjarJni.forceUnavailableForTest(new UnsatisfiedLinkError("no library"));
        try {
            assertEquals(0L, MoonBridge.getDecoderDrops());
            assertEquals(0L, MoonBridge.getWireBytesReceived());
            assertEquals(-1L, MoonBridge.getVideoReceiveBufferInfo());
            assertEquals(-1L, MoonBridge.getEstimatedRttInfo());
            assertEquals(Integer.MIN_VALUE, MoonBridge.getPhaseLockLeadUs());
            assertEquals(-1, MoonBridge.getHostPacked444Modes());
            assertEquals(MoonBridge.MIC_STATE_OFF, MoonBridge.getMicrophoneState());
        } finally {
            NightjarJni.forceUnavailableForTest(null);
        }
    }
}
