package com.limelight.binding.audio;

import android.media.AudioDeviceInfo;

import org.junit.After;
import org.junit.Test;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

/**
 * The pure Bluetooth A/V-sync offset: measured latency past the wired baseline, bounded, and only
 * on Bluetooth routes. The presentation shift keeps epoch-0 timestamps untouched.
 */
public class AvSyncOffsetTest {
    @After public void clearOffset() {
        AvSyncOffset.clearAvOffset();
    }

    @Test public void bluetoothMeasuredLatencyDelaysVideoByTheExcessOverTheWiredBaseline() {
        assertEquals(130, AvSyncOffset.avOffsetMsForRoute(true, 150));
        assertEquals(1, AvSyncOffset.avOffsetMsForRoute(true, 21));
        assertEquals(0, AvSyncOffset.avOffsetMsForRoute(true, 20));
        assertEquals(0, AvSyncOffset.avOffsetMsForRoute(true, 10));
    }

    @Test public void bluetoothWithoutAMeasurementStaysUnshifted() {
        assertEquals(0, AvSyncOffset.avOffsetMsForRoute(true, 0));
        assertEquals(0, AvSyncOffset.avOffsetMsForRoute(true, -1));
    }

    @Test public void wiredRoutesNeverDelayVideo() {
        assertEquals(0, AvSyncOffset.avOffsetMsForRoute(false, 200));
        assertEquals(0, AvSyncOffset.avOffsetMsForRoute(false, 500));
    }

    @Test public void theOffsetIsClampedAtTheBound() {
        assertEquals(350, AvSyncOffset.avOffsetMsForRoute(true, 370));
        assertEquals(350, AvSyncOffset.avOffsetMsForRoute(true, 500));
    }

    @Test public void updateStoresTheOffsetUntilCleared() {
        assertEquals(130, AvSyncOffset.updateAvOffset(true, 150));
        assertEquals(130, AvSyncOffset.currentOffsetMs());
        assertEquals(0, AvSyncOffset.updateAvOffset(false, 200));
        assertEquals(0, AvSyncOffset.currentOffsetMs());
        assertEquals(130, AvSyncOffset.updateAvOffset(true, 150));
        AvSyncOffset.clearAvOffset();
        assertEquals(0, AvSyncOffset.currentOffsetMs());
    }

    @Test public void shiftingKeepsEpochZeroAndZeroOffsetUntouched() {
        assertEquals(0L, AvSyncOffset.shiftedPresentationNs(0L, 130));
        assertEquals(1_000_000L, AvSyncOffset.shiftedPresentationNs(1_000_000L, 0));
        assertEquals(1_000_000L, AvSyncOffset.shiftedPresentationNs(1_000_000L, -5));
        assertEquals(131_000_000L, AvSyncOffset.shiftedPresentationNs(1_000_000L, 130));
    }

    @Test public void theCurrentOffsetShiftsShownTimestampsByMilliseconds() {
        AvSyncOffset.updateAvOffset(true, 150);
        assertEquals(231_000_000L, AvSyncOffset.shiftedPresentationNs(101_000_000L));
        assertEquals(0L, AvSyncOffset.shiftedPresentationNs(0L));
    }

    @Test public void theAppliedOffsetLatchesAtTheFirstPresentedFrame() {
        AvSyncOffset.updateAvOffset(true, 150);
        assertEquals(231_000_000L, AvSyncOffset.shiftedPresentationNs(101_000_000L));
        // A mid-stream route change moves only the candidate: shown frames keep the latched
        // shift, so timestamps stay in order (no 130 -> 0 release) and never jump (no 0 -> 130).
        assertEquals(0, AvSyncOffset.updateAvOffset(false, 200));
        assertEquals(130, AvSyncOffset.appliedOffsetMs());
        assertEquals(232_000_000L, AvSyncOffset.shiftedPresentationNs(102_000_000L));
        assertEquals(130, AvSyncOffset.updateAvOffset(true, 150));
        assertEquals(233_000_000L, AvSyncOffset.shiftedPresentationNs(103_000_000L));
        // The next stream (setup/teardown clears) re-derives from scratch.
        AvSyncOffset.clearAvOffset();
        assertEquals(0, AvSyncOffset.appliedOffsetMs());
        assertEquals(104_000_000L, AvSyncOffset.shiftedPresentationNs(104_000_000L));
    }

    @Test public void theCandidateCanStillSettleBeforeTheFirstPresentedFrame() {
        // Route resolution retries run before it is known: they may still move the applied offset.
        AvSyncOffset.updateAvOffset(false, 200);
        assertEquals(0, AvSyncOffset.appliedOffsetMs());
        AvSyncOffset.updateAvOffset(true, 150);
        assertEquals(130, AvSyncOffset.appliedOffsetMs());
        assertEquals(231_000_000L, AvSyncOffset.shiftedPresentationNs(101_000_000L));
    }

    @Test public void anEpochZeroFrameDoesNotLatchTheAppliedOffset() {
        AvSyncOffset.updateAvOffset(true, 150);
        assertEquals(0L, AvSyncOffset.shiftedPresentationNs(0L));
        AvSyncOffset.updateAvOffset(false, 200);
        assertEquals(101_000_000L, AvSyncOffset.shiftedPresentationNs(101_000_000L));
    }

    @Test public void bluetoothDeviceKindsAreDetectedForOutputRoutes() {
        assertTrue(AudioDiagnostics.isBluetoothType(AudioDeviceInfo.TYPE_BLUETOOTH_A2DP));
        assertTrue(AudioDiagnostics.isBluetoothType(AudioDeviceInfo.TYPE_BLUETOOTH_SCO));
        assertTrue(AudioDiagnostics.isBluetoothType(23)); // hearing-aid (LE Audio)
        assertTrue(AudioDiagnostics.isBluetoothType(26)); // ble-headset
        assertTrue(AudioDiagnostics.isBluetoothType(27)); // ble-speaker
        assertTrue(AudioDiagnostics.isBluetoothType(30)); // ble-broadcast

        assertFalse(AudioDiagnostics.isBluetoothType(AudioDeviceInfo.TYPE_BUILTIN_SPEAKER));
        assertFalse(AudioDiagnostics.isBluetoothType(AudioDeviceInfo.TYPE_WIRED_HEADPHONES));
        assertFalse(AudioDiagnostics.isBluetoothType(AudioDeviceInfo.TYPE_WIRED_HEADSET));
        assertFalse(AudioDiagnostics.isBluetoothType(AudioDeviceInfo.TYPE_USB_HEADSET));
        assertFalse(AudioDiagnostics.isBluetoothType(AudioDeviceInfo.TYPE_HDMI));
        assertFalse(AudioDiagnostics.isBluetoothType(-1));
    }
}
