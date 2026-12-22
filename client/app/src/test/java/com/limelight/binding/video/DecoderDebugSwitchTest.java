package com.limelight.binding.video;

import android.app.Application;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowSystemProperties;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

/** debug.nightjar.* decoder switches: 1 and 0 override, anything else is the default. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class)
public class DecoderDebugSwitchTest {
    @After
    public void tearDown() {
        ShadowSystemProperties.reset();
    }

    @Test
    public void unsetIsTheDefault() {
        assertFalse(MediaCodecHelper.debugSwitch("test_switch", false));
        assertTrue(MediaCodecHelper.debugSwitch("test_switch", true));
    }

    @Test
    public void oneAndZeroOverrideEitherDefault() {
        ShadowSystemProperties.override("debug.nightjar.test_switch", "1");
        assertTrue(MediaCodecHelper.debugSwitch("test_switch", false));
        assertTrue(MediaCodecHelper.debugSwitch("test_switch", true));
        ShadowSystemProperties.override("debug.nightjar.test_switch", "0");
        assertFalse(MediaCodecHelper.debugSwitch("test_switch", false));
        assertFalse(MediaCodecHelper.debugSwitch("test_switch", true));
    }

    @Test
    public void anythingElseIsTheDefault() {
        ShadowSystemProperties.override("debug.nightjar.test_switch", "yes");
        assertFalse(MediaCodecHelper.debugSwitch("test_switch", false));
        assertTrue(MediaCodecHelper.debugSwitch("test_switch", true));
    }

    @Test
    public void debugPropertyTrimsAndLowercases() {
        assertEquals("", MediaCodecHelper.debugProperty("mtk_preset"));
        ShadowSystemProperties.override("debug.nightjar.mtk_preset", "  ULL ");
        assertEquals("ull", MediaCodecHelper.debugProperty("mtk_preset"));
    }

    @Test
    public void mediaTekDebugSwitchesRespectDefaultsAndOverrides() {
        boolean wasInit = org.robolectric.util.ReflectionHelpers.getStaticField(MediaCodecHelper.class, "initialized");
        org.robolectric.util.ReflectionHelpers.setStaticField(MediaCodecHelper.class, "initialized", true);
        try {
            android.media.MediaCodecInfo mtk = org.robolectric.shadows.MediaCodecInfoBuilder.newBuilder()
                    .setName("c2.mtk.hevc.decoder").build();
            android.media.MediaFormat base = android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080);
            assertTrue(MediaCodecHelper.setDecoderLowLatencyOptions(base, mtk, 0, true, true, true,
                    com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO, false));
            assertEquals(2, base.getInteger("vendor.mtk.vdec.input.max.queue.depth"));
            assertEquals(1, base.getInteger("vdec-lowlatency"));
            assertFalse(base.containsKey("vendor.mtk.vdec.ultra-low-latency"));
            assertFalse(base.containsKey(android.media.MediaFormat.KEY_PRIORITY));

            ShadowSystemProperties.override("debug.nightjar.mtk_preset", "full");
            ShadowSystemProperties.override("debug.nightjar.mtk_vdec_ll", "0");
            ShadowSystemProperties.override("debug.nightjar.mtk_priority", "1");
            android.media.MediaFormat full = android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080);
            MediaCodecHelper.setDecoderLowLatencyOptions(full, mtk, 0, true, true, true,
                    com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO, false);
            assertEquals(3, full.getInteger("vendor.mtk.vdec.input.max.queue.depth"));
            assertFalse(full.containsKey("vdec-lowlatency"));
            assertEquals(0, full.getInteger(android.media.MediaFormat.KEY_PRIORITY));

            ShadowSystemProperties.override("debug.nightjar.mtk_preset", "ull");
            android.media.MediaFormat ull = android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080);
            MediaCodecHelper.setDecoderLowLatencyOptions(ull, mtk, 0, true, true, true,
                    com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO, false);
            assertEquals(1, ull.getInteger("vendor.mtk.vdec.ultra-low-latency"));

            ShadowSystemProperties.override("debug.nightjar.mtk_preset", "off");
            android.media.MediaFormat off = android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080);
            MediaCodecHelper.setDecoderLowLatencyOptions(off, mtk, 0, true, true, true,
                    com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO, false);
            assertFalse(off.containsKey("vendor.mtk.vdec.low-latency.mode"));
            assertFalse(off.containsKey("vdec-lowlatency"));

            // User-facing MediaTek mode enum (with no system property overrides).
            ShadowSystemProperties.reset();
            android.media.MediaFormat boost = android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080);
            MediaCodecHelper.setDecoderLowLatencyOptions(boost, mtk, 0, true, true, true,
                    com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO,
                    com.limelight.preferences.PreferenceConfiguration.MTK_LOW_LATENCY_BOOST, false);
            assertEquals(1, boost.getInteger("vendor.mtk.vdec.ultra-low-latency"));
            assertEquals(1, boost.getInteger("media.low-latency.enable"));
            assertEquals(1, boost.getInteger("vendor.low-latency.enable"));
            assertEquals(0, boost.getInteger(android.media.MediaFormat.KEY_PRIORITY));
            assertEquals(1, boost.getInteger("vdec-lowlatency"));

            android.media.MediaFormat boostTry1 = android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080);
            MediaCodecHelper.setDecoderLowLatencyOptions(boostTry1, mtk, 1, true, true, true,
                    com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO,
                    com.limelight.preferences.PreferenceConfiguration.MTK_LOW_LATENCY_BOOST, false);
            assertEquals(1, boostTry1.getInteger("vdec-lowlatency"));
            assertEquals(1, boostTry1.getInteger(android.media.MediaFormat.KEY_LOW_LATENCY));
            assertEquals(0, boostTry1.getInteger(android.media.MediaFormat.KEY_PRIORITY));
            assertFalse(boostTry1.containsKey(android.media.MediaFormat.KEY_OPERATING_RATE));
            assertFalse(boostTry1.containsKey("vendor.mtk.vdec.ultra-low-latency"));
            assertFalse(boostTry1.containsKey("media.low-latency.enable"));
            assertEquals(3, boostTry1.getInteger("vendor.mtk.vdec.input.max.queue.depth"));
            java.util.List<String> boostTry1Requested = MediaCodecLowLatencyOptions.requestedTuningKeys(boostTry1, null);
            java.util.List<String> boostTry1Vendor = MediaCodecLowLatencyOptions.vendorAddedKeys(
                    boostTry1Requested,
                    android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080),
                    mtk, 1, true, true,
                    com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO,
                    com.limelight.preferences.PreferenceConfiguration.MTK_LOW_LATENCY_BOOST, null);
            assertFalse(boostTry1Vendor.contains(android.media.MediaFormat.KEY_LOW_LATENCY + "=1"));

            android.media.MediaFormat boostTry2 = android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080);
            MediaCodecHelper.setDecoderLowLatencyOptions(boostTry2, mtk, 2, true, true, true,
                    com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO,
                    com.limelight.preferences.PreferenceConfiguration.MTK_LOW_LATENCY_BOOST, false);
            assertFalse(boostTry2.containsKey(android.media.MediaFormat.KEY_LOW_LATENCY));
            assertEquals(0, boostTry2.getInteger(android.media.MediaFormat.KEY_PRIORITY));
            assertFalse(boostTry2.containsKey(android.media.MediaFormat.KEY_OPERATING_RATE));
            assertFalse(boostTry2.containsKey("vdec-lowlatency"));

            android.media.MediaFormat boostTry3 = android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080);
            MediaCodecHelper.setDecoderLowLatencyOptions(boostTry3, mtk, 3, true, true, true,
                    com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO,
                    com.limelight.preferences.PreferenceConfiguration.MTK_LOW_LATENCY_BOOST, false);
            assertFalse(boostTry3.containsKey(android.media.MediaFormat.KEY_PRIORITY));
            assertFalse(boostTry3.containsKey(android.media.MediaFormat.KEY_OPERATING_RATE));

            // MediaTek TV Codec2 decoders (declaring vendor.mtk-codec2.* without mobile
            // vendor.mtk.vdec.low-latency*) use clean low-latency=1 + priority=0 in Auto mode,
            // never send vendor.START.low-latency.enable, and still honor explicit Boost/preset overrides.
            java.util.Set<String> unprobeable =
                    org.robolectric.util.ReflectionHelpers.getStaticField(MediaCodecHelper.class, "unprobeableDecoders");
            boolean wasUnprobeable = unprobeable.remove("c2.mtk.hevc.decoder");
            java.util.Map<String, java.util.List<String>> vendorCache =
                    org.robolectric.util.ReflectionHelpers.getStaticField(MediaCodecHelper.class, "vendorParameterCache");
            java.util.List<String> tvParams = java.util.Arrays.asList(
                    "vendor.START.low-latency.enable",
                    "vendor.mtk-codec2.low-latency-mode",
                    "vendor.mtk-codec2.game-mode",
                    "vendor.low-latency.enable",
                    "vendor.mtk.vdec.cpu.boost.mode",
                    "vendor.mtk.vdec.thumbnail.mode.value");
            java.util.List<String> prevCached = vendorCache.put("c2.mtk.hevc.decoder", tvParams);
            try {
                android.media.MediaFormat tvAuto = android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080);
                MediaCodecHelper.setDecoderLowLatencyOptions(tvAuto, mtk, 0, true, true, true,
                        com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO, false);
                assertEquals(1, tvAuto.getInteger(android.media.MediaFormat.KEY_LOW_LATENCY));
                assertEquals(0, tvAuto.getInteger(android.media.MediaFormat.KEY_PRIORITY));
                assertFalse(tvAuto.containsKey(android.media.MediaFormat.KEY_OPERATING_RATE));
                assertFalse(tvAuto.containsKey("vdec-lowlatency"));
                assertFalse(tvAuto.containsKey("vendor.mtk.vdec.low-latency.mode"));
                assertFalse(tvAuto.containsKey("vendor.low-latency.enable"));
                assertFalse(tvAuto.containsKey("vendor.mtk.vdec.cpu.boost.mode"));
                assertFalse(tvAuto.containsKey("vendor.START.low-latency.enable"));
                assertFalse(tvAuto.containsKey("vendor.mtk-codec2.game-mode"));
                java.util.List<String> tvAutoRequested = MediaCodecLowLatencyOptions.requestedTuningKeys(tvAuto, tvParams);
                assertTrue(MediaCodecLowLatencyOptions.vendorAddedKeys(
                        tvAutoRequested,
                        android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080),
                        mtk, 0, true, true,
                        com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO,
                        com.limelight.preferences.PreferenceConfiguration.MTK_LOW_LATENCY_AUTO,
                        tvParams).isEmpty());

                // AV1 MediaTek TV decoder without FEATURE_LowLatency remains whitelisted via
                // detection-only vendor.mtk-codec2.low-latency-mode even though vendor.START.* is excluded.
                android.media.MediaCodecInfo av1NoFeature = org.robolectric.shadows.MediaCodecInfoBuilder.newBuilder()
                        .setName("c2.mtk.av1.decoder")
                        .setIsHardwareAccelerated(true)
                        .setCapabilities(org.robolectric.shadows.MediaCodecInfoBuilder.CodecCapabilitiesBuilder.newBuilder()
                                .setMediaFormat(android.media.MediaFormat.createVideoFormat("video/av01", 1920, 1080))
                                .setColorFormats(new int[] {android.media.MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface})
                                .build())
                        .build();
                boolean av1WasUnprobeable = unprobeable.remove("c2.mtk.av1.decoder");
                java.util.List<String> prevAv1Cached = vendorCache.put("c2.mtk.av1.decoder", java.util.Arrays.asList(
                        "vendor.START.low-latency.enable",
                        "vendor.mtk-codec2.low-latency-mode",
                        "vendor.mtk-codec2.color-range"));
                try {
                    assertFalse(MediaCodecCapabilities.decoderSupportsAndroidRLowLatency(av1NoFeature, "video/av01"));
                    assertTrue(MediaCodecCapabilities.isDecoderWhitelistedForAv1(av1NoFeature));
                } finally {
                    if (prevAv1Cached == null) vendorCache.remove("c2.mtk.av1.decoder");
                    else vendorCache.put("c2.mtk.av1.decoder", prevAv1Cached);
                    if (av1WasUnprobeable) unprobeable.add("c2.mtk.av1.decoder");
                }

                // Explicit Boost on a MediaTek TV still tries mobile preset on try 0 and keeps
                // low-latency=1 + priority=0 on try 1.
                android.media.MediaFormat tvBoost0 = android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080);
                MediaCodecHelper.setDecoderLowLatencyOptions(tvBoost0, mtk, 0, true, true, true,
                        com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO,
                        com.limelight.preferences.PreferenceConfiguration.MTK_LOW_LATENCY_BOOST, false);
                assertEquals(Short.MAX_VALUE, tvBoost0.getInteger(android.media.MediaFormat.KEY_OPERATING_RATE));
                assertEquals(0, tvBoost0.getInteger(android.media.MediaFormat.KEY_PRIORITY));
                assertEquals(1, tvBoost0.getInteger("vendor.mtk.vdec.ultra-low-latency"));

                // Explicit debug.nightjar.mtk_preset override still applies on Auto.
                ShadowSystemProperties.override("debug.nightjar.mtk_preset", "full");
                android.media.MediaFormat tvPresetFull = android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080);
                MediaCodecHelper.setDecoderLowLatencyOptions(tvPresetFull, mtk, 0, true, true, true,
                        com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO, false);
                assertEquals(3, tvPresetFull.getInteger("vendor.mtk.vdec.input.max.queue.depth"));
                assertEquals(Short.MAX_VALUE, tvPresetFull.getInteger(android.media.MediaFormat.KEY_OPERATING_RATE));
                ShadowSystemProperties.reset();
            } finally {
                if (prevCached == null) vendorCache.remove("c2.mtk.hevc.decoder");
                else vendorCache.put("c2.mtk.hevc.decoder", prevCached);
                if (wasUnprobeable) unprobeable.add("c2.mtk.hevc.decoder");
            }

            // AV1 Boost keeps switches + generic aliases without queue/preload/ull keys.
            android.media.MediaFormat boostAv1 = android.media.MediaFormat.createVideoFormat("video/av01", 1920, 1080);
            MediaCodecHelper.setDecoderLowLatencyOptions(boostAv1, mtk, 0, true, true, true,
                    com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO,
                    com.limelight.preferences.PreferenceConfiguration.MTK_LOW_LATENCY_BOOST, false);
            assertFalse(boostAv1.containsKey("vendor.mtk.vdec.input.max.queue.depth"));
            assertFalse(boostAv1.containsKey("vendor.mtk.vdec.ultra-low-latency"));
            assertEquals(1, boostAv1.getInteger("media.low-latency.enable"));

            android.media.MediaFormat modeOff = android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080);
            MediaCodecHelper.setDecoderLowLatencyOptions(modeOff, mtk, 0, true, true, true,
                    com.limelight.preferences.PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO,
                    com.limelight.preferences.PreferenceConfiguration.MTK_LOW_LATENCY_OFF, false);
            assertFalse(modeOff.containsKey("vendor.mtk.vdec.low-latency.mode"));
            assertFalse(modeOff.containsKey("vdec-lowlatency"));
        } finally {
            org.robolectric.util.ReflectionHelpers.setStaticField(MediaCodecHelper.class, "initialized", wasInit);
        }
    }

    @Test
    public void mediaTekMimeFilterRejectsAudioDecoders() {
        android.media.MediaCodecInfo audio = org.robolectric.shadows.MediaCodecInfoBuilder.newBuilder()
                .setName("c2.mtk.mp3.decoder")
                .setCapabilities(org.robolectric.shadows.MediaCodecInfoBuilder.CodecCapabilitiesBuilder.newBuilder()
                        .setMediaFormat(android.media.MediaFormat.createAudioFormat("audio/mpeg", 48000, 2))
                        .build())
                .build();
        android.media.MediaCodecInfo video = org.robolectric.shadows.MediaCodecInfoBuilder.newBuilder()
                .setName("c2.mtk.hevc.decoder")
                .setCapabilities(org.robolectric.shadows.MediaCodecInfoBuilder.CodecCapabilitiesBuilder.newBuilder()
                        .setMediaFormat(android.media.MediaFormat.createVideoFormat("video/hevc", 1920, 1080))
                        .setColorFormats(new int[] {android.media.MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface})
                        .build())
                .build();
        assertFalse(MediaCodecCapabilities.supportsVideoMime(audio));
        assertTrue(MediaCodecCapabilities.supportsVideoMime(video));
    }

    @Test
    public void followPcFrameTimingEnablesHostFrameTimesWithoutVrrOrUnlock() {
        assertFalse("Standard fixed-refresh 60 on 60 keeps hostFrameTimes off",
                DisplayFrameRatePolicy.usesHostFrameTimes(false, false, 60_000, 60f, false));
        assertTrue("Follow PC frame timing turns hostFrameTimes on for fixed-refresh 60 on 60",
                DisplayFrameRatePolicy.usesHostFrameTimes(false, false, 60_000, 60f, true));
        assertFalse("Fixed-refresh Follow PC frame timing keeps fixed-grid (non-adaptive) HostFrameClock",
                DisplayFrameRatePolicy.hostClockAdaptive(false, false, 60_000, 60f));
        assertTrue("Follow PC frame timing on Lowest latency routes into ScheduledRelease",
                FramePacingPolicy.schedulesFrames(true,
                        com.limelight.preferences.PreferenceConfiguration.FRAME_PACING_MIN_LATENCY));
    }
}
