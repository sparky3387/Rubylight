package com.limelight.binding.input.haptics;

import android.hardware.usb.UsbConstants;

import org.junit.Test;

import java.util.Arrays;
import java.util.Collections;
import java.util.List;

import static com.limelight.binding.input.haptics.WaveformBackendRegistry.*;
import static org.junit.Assert.*;

/**
 * Unit tests for passive USB waveform haptics descriptor matching ({@link WaveformBackendRegistry}),
 * Razer Kishi anti-aliased 4 kHz HID-PCM encoding ({@link KishiPcmEncoder}), and opt-in
 * waveform-to-rumble conversion ({@link WaveformPcmToRumbleFallback}).
 */
public class WaveformHapticsTest {

    private static DeviceIdentity kishiHidPcmDevice(int pid, Transport transport, String name) {
        UsbEndpointDesc epOutInt64 = new UsbEndpointDesc(
                0x04, // OUT (bit 7 == 0)
                UsbConstants.USB_ENDPOINT_XFER_INT,
                64);
        UsbInterfaceDesc iface3 = new UsbInterfaceDesc(
                3, 0, UsbConstants.USB_CLASS_HID, 0, 0, Collections.singletonList(epOutInt64));
        return new DeviceIdentity(transport, VID_RAZER, pid, "/dev/bus/usb/001/002", name,
                Collections.singletonList(iface3));
    }

    private static DeviceIdentity dualSenseUsbDevice(int pid, Transport transport) {
        UsbEndpointDesc epIsoOut = new UsbEndpointDesc(
                0x03, // OUT
                UsbConstants.USB_ENDPOINT_XFER_ISOC,
                256);
        UsbInterfaceDesc audioStream = new UsbInterfaceDesc(
                1, 1, UsbConstants.USB_CLASS_AUDIO, 2, 0, Collections.singletonList(epIsoOut));
        return new DeviceIdentity(transport, VID_SONY, pid, "/dev/bus/usb/001/003", "DualSense",
                Collections.singletonList(audioStream));
    }

    private static byte[] stereoToneBytes(double freqHz, int frames, int leftAmp, int rightAmp) {
        byte[] pcm = new byte[frames * 4];
        for (int i = 0; i < frames; i++) {
            double s = Math.sin(2.0 * Math.PI * freqHz * i / 48_000.0);
            short l = (short) Math.round(s * leftAmp);
            short r = (short) Math.round(s * rightAmp);
            int off = i * 4;
            pcm[off] = (byte) (l & 0xFF);
            pcm[off + 1] = (byte) ((l >>> 8) & 0xFF);
            pcm[off + 2] = (byte) (r & 0xFF);
            pcm[off + 3] = (byte) ((r >>> 8) & 0xFF);
        }
        return pcm;
    }

    // --- 1. Passive USB Descriptor Registry & Activation Policy ---

    @Test
    public void registryMatchesAllFourKishiPidsAndRejectsSharedPidNameOnlyAndBluetooth() {
        WaveformBackendRegistry reg = new WaveformBackendRegistry();
        int[] validPids = {PID_KISHI_V2_USB_C, PID_KISHI_ULTRA, PID_KISHI_V2_PRO, PID_KISHI_V2_PRO_ALT};
        for (int pid : validPids) {
            Candidate c = reg.match(kishiHidPcmDevice(pid, Transport.USB, "Razer Kishi"));
            assertNotNull("expected Kishi match for pid 0x" + Integer.toHexString(pid), c);
            assertEquals(PROFILE_RAZER_KISHI_USB, c.capability.profileId);
            assertEquals(Ownership.OUTPUT_COMPANION, c.capability.ownership);
            assertTrue(c.capability.sinkSupported);
            assertEquals(4_000, c.capability.outputFormat.sampleRateHz);
            assertEquals(26, c.capability.minApiLevel);
        }

        // Excluded shared Razer PID 0x0037 must NEVER match.
        assertNull(reg.match(kishiHidPcmDevice(PID_RAZER_SHARED_EXCLUDED, Transport.USB, "Razer Kishi")));
        // Name-only match with unknown VID/PID must NEVER match.
        assertNull(reg.match(new DeviceIdentity(
                Transport.USB, 0x1234, 0x5678, "/dev/bus/usb/001/009", "Razer Kishi Ultra",
                kishiHidPcmDevice(PID_KISHI_ULTRA, Transport.USB, "Razer Kishi Ultra").interfaces)));
        // Bluetooth transport must NEVER match USB profiles.
        assertNull(reg.match(kishiHidPcmDevice(PID_KISHI_ULTRA, Transport.BLUETOOTH, "Razer Kishi Ultra")));
        assertNull(reg.match(dualSenseUsbDevice(PID_DUALSENSE, Transport.BLUETOOTH)));
    }

    @Test
    public void registryMatchesDualSenseAndDualSenseEdgeUsbUac() {
        WaveformBackendRegistry reg = new WaveformBackendRegistry();
        for (int pid : new int[]{PID_DUALSENSE, PID_DUALSENSE_EDGE}) {
            Candidate c = reg.match(dualSenseUsbDevice(pid, Transport.USB));
            assertNotNull(c);
            assertEquals(PROFILE_DUALSENSE_USB, c.capability.profileId);
            assertEquals(Ownership.INPUT_DRIVER, c.capability.ownership);
            assertTrue(c.capability.sinkSupported);
            assertEquals(48_000, c.capability.outputFormat.sampleRateHz);
        }
    }

    @Test
    public void activationPolicyAndRouteCatalogTokensEnforceGuards() {
        WaveformBackendRegistry reg = new WaveformBackendRegistry();
        Candidate kishi = reg.match(kishiHidPcmDevice(PID_KISHI_ULTRA, Transport.USB, "Razer Kishi Ultra"));
        assertNotNull(kishi);

        assertEquals(Availability.BUSY, ActivationPolicy.evaluate(kishi, 34, true, true, true));
        assertEquals(Availability.UNSUPPORTED_PATH, ActivationPolicy.evaluate(kishi, 25, true, true, false));
        assertEquals(Availability.NEEDS_ASSOCIATION, ActivationPolicy.evaluate(kishi, 34, true, false, false));
        assertEquals(Availability.NEEDS_PERMISSION, ActivationPolicy.evaluate(kishi, 34, false, true, false));
        assertEquals(Availability.INITIALIZING, ActivationPolicy.evaluate(kishi, 34, true, true, false));

        // Monotonic RouteCatalog tokens reject stale callbacks after re-registration.
        RouteCatalog catalog = new RouteCatalog();
        RouteSnapshot template = new RouteSnapshot(
                0L, "/dev/usb/1", PROFILE_RAZER_KISHI_USB, "Razer Kishi Ultra",
                TRANSPORT_KISHI_HID_PCM, Ownership.OUTPUT_COMPANION, Availability.INITIALIZING,
                (short) 0, false, false, false, false);
        long firstToken = catalog.register(template);
        long secondToken = catalog.register(template);
        assertTrue(secondToken > firstToken);
        assertFalse("stale token must be rejected",
                catalog.updateAvailability("/dev/usb/1", firstToken, Availability.FAILED, (short) 0, false, false));
        assertTrue("current token must succeed",
                catalog.updateAvailability("/dev/usb/1", secondToken, Availability.READY, (short) 0, false, true));
        assertEquals(Availability.READY, catalog.get("/dev/usb/1").availability);
    }

    // --- 2. Kishi 4 kHz Anti-Aliased HID-PCM Encoder ---

    @Test
    public void kishiEncoderProducesValid64BytePacketsWithStereoIsolationAndAntiAlias() {
        assertTrue(KishiPcmEncoder.isValidPacket(KishiPcmEncoder.silencePacket()));

        // Left-only 150 Hz tone: right channel must stay strictly zero across all encoded packets.
        KishiPcmEncoder encoder = new KishiPcmEncoder();
        byte[] leftOnly = stereoToneBytes(150.0, 2400, 28_000, 0);
        List<byte[]> packets = encoder.encode(leftOnly);
        assertFalse(packets.isEmpty());
        int maxLeft = 0;
        int maxRight = 0;
        for (byte[] pkt : packets) {
            assertTrue("packet header & XOR checksum must validate", KishiPcmEncoder.isValidPacket(pkt));
            for (int f = 0; f < KishiPcmEncoder.FRAMES_PER_PACKET; f++) {
                int off = 10 + f * 4;
                short l = (short) ((pkt[off] & 0xFF) | (pkt[off + 1] << 8));
                short r = (short) ((pkt[off + 2] & 0xFF) | (pkt[off + 3] << 8));
                maxLeft = Math.max(maxLeft, Math.abs(l));
                maxRight = Math.max(maxRight, Math.abs(r));
            }
        }
        assertTrue("left 150 Hz tone should pass with ~0.25x gain (got " + maxLeft + ")", maxLeft > 3_500 && maxLeft < 9_000);
        assertEquals("right channel must have zero cross-channel bleed", 0, maxRight);

        // Anti-aliasing: 10 kHz tone (well above 2 kHz Nyquist of 4 kHz output) must be strongly attenuated.
        encoder.reset();
        byte[] aliasTone = stereoToneBytes(10_000.0, 2400, 28_000, 28_000);
        List<byte[]> aliasPackets = encoder.encode(aliasTone);
        int maxAlias = 0;
        for (byte[] pkt : aliasPackets) {
            for (int f = 0; f < KishiPcmEncoder.FRAMES_PER_PACKET; f++) {
                int off = 10 + f * 4;
                short l = (short) ((pkt[off] & 0xFF) | (pkt[off + 1] << 8));
                maxAlias = Math.max(maxAlias, Math.abs(l));
            }
        }
        assertTrue("10 kHz tone should be strongly attenuated by anti-alias FIR (got " + maxAlias + " vs " + maxLeft + ")",
                maxAlias < maxLeft / 10);
    }

    // --- 3. Opt-In Waveform PCM-to-Rumble Fallback ---

    @Test
    public void waveformFallbackSeparatesLowAndHighBandsAndEnforcesMonotonicSequence() {
        WaveformPcmToRumbleFallback fallback = new WaveformPcmToRumbleFallback();

        // Malformed inputs rejected cleanly.
        assertNull(fallback.process((short) 0, 1, null));
        assertNull(fallback.process((short) 0, 1, new byte[0]));
        assertNull(fallback.process((short) 0, 1, new byte[3]));
        assertNull(fallback.process((short) 0, 1, new byte[964]));

        // Low-frequency 65 Hz authored waveform -> dominant heavy low motor.
        byte[] bassChunk = stereoToneBytes(65.0, 240, 26_000, 26_000);
        WaveformPcmToRumbleFallback.MotorLevel bassLevel = null;
        for (int seq = 1; seq <= 8; seq++) {
            bassLevel = fallback.process((short) 0, seq, bassChunk);
            assertNotNull(bassLevel);
        }
        int bassLow = bassLevel.low & 0xFFFF;
        int bassHigh = bassLevel.high & 0xFFFF;
        assertTrue("bass waveform should drive low motor strongly (" + bassLow + ")", bassLow > 20_000);
        assertTrue("bass waveform low motor should exceed high motor (" + bassLow + " vs " + bassHigh + ")",
                bassLow > bassHigh);

        // Duplicate and out-of-order sequences rejected.
        assertNull(fallback.process((short) 0, 8, bassChunk));
        assertNull(fallback.process((short) 0, 5, bassChunk));

        // High-frequency 900 Hz waveform on slot 1 -> dominant crisp high motor.
        byte[] crispChunk = stereoToneBytes(900.0, 240, 26_000, 26_000);
        WaveformPcmToRumbleFallback.MotorLevel crispLevel = null;
        for (int seq = 1; seq <= 8; seq++) {
            crispLevel = fallback.process((short) 1, seq, crispChunk);
            assertNotNull(crispLevel);
        }
        int crispLow = crispLevel.low & 0xFFFF;
        int crispHigh = crispLevel.high & 0xFFFF;
        assertTrue("crisp high-frequency waveform should drive high motor strongly (" + crispHigh + ")",
                crispHigh > 20_000);
        assertTrue("crisp waveform high motor should exceed low motor (" + crispHigh + " vs " + crispLow + ")",
                crispHigh > crispLow);

        // Signed wrap across 0xFFFFFFFF -> 0 accepted cleanly.
        WaveformPcmToRumbleFallback wrap = new WaveformPcmToRumbleFallback();
        assertNotNull(wrap.process((short) 2, -1, bassChunk));
        assertNotNull(wrap.process((short) 2, 0, bassChunk));
        assertNull(wrap.process((short) 2, -1, bassChunk));

        // Pure silence decays to zero.
        byte[] silence = new byte[960];
        WaveformPcmToRumbleFallback.MotorLevel silentLevel = null;
        for (int seq = 9; seq <= 40; seq++) {
            silentLevel = fallback.process((short) 0, seq, silence);
        }
        assertNotNull(silentLevel);
        assertEquals(0, silentLevel.low);
        assertEquals(0, silentLevel.high);
    }

    @Test
    public void kishiShutdownDisablesMotorsOnCleanStopAndSkipsOnTransportFailure() {
        assertTrue("Clean stop with armed motors must silence and disable motors",
                KishiUsbHapticsSink.shouldDisableMotorsOnShutdown(true, false));
        assertFalse("Failed USB transport must not block trying to write motor-off",
                KishiUsbHapticsSink.shouldDisableMotorsOnShutdown(true, true));
        assertFalse("Disarmed motors need no shutdown control transfer",
                KishiUsbHapticsSink.shouldDisableMotorsOnShutdown(false, false));
        assertFalse(KishiUsbHapticsSink.shouldDisableMotorsOnShutdown(false, true));
    }

    @Test
    public void kishiEncodeIntoMatchesAllocatingEncodeWithExactDecimationAndFallbackReuse() {
        for (int rate : new int[] {48000, 44100}) {
            KishiPcmEncoder allocEnc = new KishiPcmEncoder(rate);
            KishiPcmEncoder streamEnc = new KishiPcmEncoder(rate);
            byte[] pcm = new byte[960];
            for (int i = 0; i < 240; i++) {
                short l = (short) (Math.sin(i * 0.25) * 18000);
                short r = (short) (Math.cos(i * 0.15) * 14000);
                pcm[i * 4] = (byte) (l & 0xff);
                pcm[i * 4 + 1] = (byte) ((l >>> 8) & 0xff);
                pcm[i * 4 + 2] = (byte) (r & 0xff);
                pcm[i * 4 + 3] = (byte) ((r >>> 8) & 0xff);
            }
            java.util.List<byte[]> expected = new java.util.ArrayList<>();
            java.util.List<byte[]> actual = new java.util.ArrayList<>();
            for (int seq = 0; seq < 6; seq++) {
                expected.addAll(allocEnc.encode(pcm, 0, pcm.length));
                streamEnc.encodeInto(pcm, 0, pcm.length, pkt -> actual.add(pkt.clone()));
            }
            assertEquals("packet count must match at rate " + rate, expected.size(), actual.size());
            assertTrue("expected non-empty output at rate " + rate, !expected.isEmpty());
            for (int i = 0; i < expected.size(); i++) {
                assertArrayEquals("packet mismatch at index " + i + " rate " + rate, expected.get(i), actual.get(i));
            }
        }

        // Verify WaveformPcmToRumbleFallback slot reuse across fast-array (0..15) and overflow (99) indices.
        WaveformPcmToRumbleFallback fallback = new WaveformPcmToRumbleFallback();
        byte[] impulse = new byte[960];
        for (int i = 0; i < 240; i++) {
            short v = 24000;
            impulse[i * 4] = (byte) (v & 0xff);
            impulse[i * 4 + 1] = (byte) ((v >>> 8) & 0xff);
            impulse[i * 4 + 2] = (byte) (v & 0xff);
            impulse[i * 4 + 3] = (byte) ((v >>> 8) & 0xff);
        }
        WaveformPcmToRumbleFallback.MotorLevel a = fallback.process((short) 0, 1, impulse);
        assertSame("Same-slot repeated calls must reuse MotorLevel instance",
                a, fallback.process((short) 0, 2, impulse));
        WaveformPcmToRumbleFallback.MotorLevel b = fallback.process((short) 99, 1, impulse);
        assertSame("Overflow-slot repeated calls must reuse MotorLevel instance",
                b, fallback.process((short) 99, 2, impulse));
    }
}
