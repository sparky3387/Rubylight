package com.limelight.binding.video;

import org.junit.Test;

import java.util.Arrays;
import java.util.List;
import java.util.Map;

import static org.junit.Assert.*;

public class VendorLowLatencyKeysTest {
    @Test public void snapdragonEliteGetsLowLatencyPictureOrderAndSoftwareFence() {
        Map<String, Integer> keys = VendorLowLatencyKeys.forSupported("c2.qti.hevc.decoder.low_latency", Arrays.asList(
                "vendor.qti-ext-dec-low-latency.enable",
                "vendor.qti-ext-dec-picture-order.enable",
                "vendor.qti-ext-output-fence.enable",
                "vendor.qti-ext-output-fence.fence_type",
                "vendor.qti-ext-dec-heif-mode.value"));
        assertEquals(Integer.valueOf(1), keys.get("vendor.qti-ext-dec-low-latency.enable"));
        assertEquals(Integer.valueOf(1), keys.get("vendor.qti-ext-dec-picture-order.enable"));
        assertEquals(Integer.valueOf(1), keys.get("vendor.qti-ext-output-fence.enable"));
        assertEquals(Integer.valueOf(1), keys.get("vendor.qti-ext-output-fence.fence_type"));
        assertFalse(keys.containsKey("vendor.qti-ext-dec-heif-mode.value"));
    }

    @Test public void onlyDeclaredKeysAreSent() {
        Map<String, Integer> keys = VendorLowLatencyKeys.forSupported("c2.exynos.hevc.decoder",
                Arrays.asList("vendor.rtc-ext-dec-low-latency.enable"));
        assertEquals(1, keys.size());
        assertTrue(VendorLowLatencyKeys.forSupported("c2.qti.hevc.decoder",
                Arrays.<String>asList()).isEmpty());
    }

    @Test public void unknownVendorLowLatencySwitchesAreFoundByName() {
        Map<String, Integer> keys = VendorLowLatencyKeys.forSupported("c2.acme.hevc.decoder", Arrays.asList(
                "vendor.sprd-dec-low-latency.enable",
                "vendor.foo.lowlatency.mode",
                "vendor.foo.low-latency.disable",
                "vendor.foo.ultra-low-latency.enable",
                "vendor.START.low-latency.enable",
                "vendor.hisi-ext-low-latency-video-dec.video-scene-for-low-latency-rdy",
                "vendor.foo.low-latency.status"));
        assertEquals(2, keys.size());
        assertTrue(keys.containsKey("vendor.sprd-dec-low-latency.enable"));
        assertTrue(keys.containsKey("vendor.foo.lowlatency.mode"));
        assertFalse(keys.containsKey("vendor.START.low-latency.enable"));
        assertFalse(VendorLowLatencyKeys.looksLikeLowLatencySwitch("vendor.START.low-latency.enable"));
    }

    @Test public void coreSwitchesSurviveTheLastFallback() {
        assertTrue(VendorLowLatencyKeys.isCoreSwitch("vendor.qti-ext-dec-low-latency.enable"));
        assertTrue(VendorLowLatencyKeys.isCoreSwitch("vendor.mtk.vdec.low-latency.mode"));
        assertFalse(VendorLowLatencyKeys.isCoreSwitch("vendor.qti-ext-output-fence.fence_type"));
        assertFalse(VendorLowLatencyKeys.isCoreSwitch("vendor.qti-ext-dec-picture-order.enable"));
    }

    @Test public void snapdragonGetsItsFenceAndLowLatencyKeysEvenWhenUndeclared() {
        Map<String, Integer> keys = VendorLowLatencyKeys.qualcommKeys();
        assertEquals(Integer.valueOf(1), keys.get("vendor.qti-ext-dec-low-latency.enable"));
        assertEquals(Integer.valueOf(1), keys.get("vendor.qti-ext-dec-picture-order.enable"));
        assertEquals(Integer.valueOf(1), keys.get("vendor.qti-ext-output-sw-fence-enable.value"));
        assertEquals(Integer.valueOf(1), keys.get("vendor.qti-ext-output-fence.enable"));
        // 1 is the software fence.
        assertEquals(Integer.valueOf(1), keys.get("vendor.qti-ext-output-fence.fence_type"));
        assertEquals(5, keys.size());
    }

    @Test public void snapdragonExtrasGoOnlyToDecodersThatDeclareThem() {
        String[] extras = {"vendor.qti-ext-dec-info-misr.disable", "vendor.qti-ext-dec-instant-decode.enable",
                "vendor.qti-ext-dec-error-correction.conceal"};
        Map<String, Integer> declared = VendorLowLatencyKeys.forSupported("c2.qti.hevc.decoder", Arrays.asList(extras));
        Map<String, Integer> byName = VendorLowLatencyKeys.qualcommKeys();
        for (String key : extras) {
            assertEquals(key, Integer.valueOf(1), declared.get(key));
            assertFalse(key, byName.containsKey(key));
            assertFalse(key, VendorLowLatencyKeys.isCoreSwitch(key));
        }
        assertFalse(VendorLowLatencyKeys.forSupported("c2.qti.hevc.decoder",
                Arrays.asList("vendor.qti-ext-dec-low-latency.enable"))
                .containsKey("vendor.qti-ext-dec-instant-decode.enable"));
    }

    @Test public void snapdragonExtensionKeysGoOnlyToQualcommDecoders() {
        List<String> declared = Arrays.asList(
                "vendor.qti-ext-dec-low-latency.enable",
                "vendor.qti-ext-dec-picture-order.enable",
                "vendor.qti-ext-output-sw-fence-enable.value",
                "vendor.qti-ext-output-fence.enable",
                "vendor.qti-ext-output-fence.fence_type",
                "vendor.qti-ext-dec-info-misr.disable");
        for (String name : new String[] {"c2.qti.hevc.decoder.low_latency", "c2.qcom.hevc.decoder",
                "OMX.qcom.video.decoder.hevc"}) {
            Map<String, Integer> keys = VendorLowLatencyKeys.forSupported(name, declared);
            assertEquals(name, declared.size(), keys.size());
            for (String key : declared) {
                assertEquals(name + " " + key, Integer.valueOf(1), keys.get(key));
            }
        }
        // Dolby Vision's decoder on the Lenovo Legion Tab Y700 declares the picture-order and
        // output-fence keys and got them before (issue 129).
        for (String name : new String[] {"c2.dolby.decoder.hevc", "c2.dolby.decoder.dvhe"}) {
            Map<String, Integer> keys = VendorLowLatencyKeys.forSupported(name, declared);
            for (String key : declared) {
                assertFalse(name + " " + key, keys.containsKey(key));
            }
        }
        assertTrue(VendorLowLatencyKeys.isQualcommDecoder("OMX.qcom.video.decoder.hevc"));
        assertFalse(VendorLowLatencyKeys.isQualcommDecoder("c2.dolby.decoder.hevc"));
    }

    @Test public void detectsMediaTekTvCodec2ParameterFamilyOnlyWithoutMobileLowLatencyKeys() {
        assertFalse(VendorLowLatencyKeys.isMediaTekTvCodec2(null));
        assertFalse(VendorLowLatencyKeys.isMediaTekTvCodec2(Arrays.<String>asList()));
        assertFalse(VendorLowLatencyKeys.isMediaTekTvCodec2(Arrays.asList(
                "vendor.mtk.vdec.low-latency.mode",
                "vendor.mtk.vdec.cpu.boost.mode")));
        assertFalse(VendorLowLatencyKeys.isMediaTekTvCodec2(Arrays.asList(
                "vendor.mtk-codec2.low-latency-mode",
                "vendor.mtk.vdec.low-latency.mode")));
        assertTrue(VendorLowLatencyKeys.isMediaTekTvCodec2(Arrays.asList(
                "vendor.START.low-latency.enable",
                "vendor.mtk-codec2.low-latency-mode",
                "vendor.mtk-codec2.color-range",
                "vendor.mtk.vdec.thumbnail.mode.value")));
    }

    @Test public void detectsMediaTekTvLowLatencyCapabilityWithoutWritingKeys() {
        List<String> tvParams = Arrays.asList(
                "vendor.START.low-latency.enable",
                "vendor.mtk-codec2.low-latency-mode",
                "vendor.mtk-codec2.color-range");
        assertTrue(VendorLowLatencyKeys.forSupported("c2.mtk.av1.decoder", tvParams).isEmpty());
        assertEquals("vendor.mtk-codec2.low-latency-mode",
                VendorLowLatencyKeys.detectLowLatencyParameter("c2.mtk.av1.decoder", tvParams));
        assertEquals(Arrays.asList("vendor.mtk-codec2.low-latency-mode"),
                VendorLowLatencyKeys.reportedCapabilities("c2.mtk.av1.decoder", tvParams));
        assertEquals(Arrays.asList("vendor.low-latency.enable", "vendor.mtk-codec2.low-latency-mode"),
                VendorLowLatencyKeys.reportedCapabilities("c2.mtk.av1.decoder", Arrays.asList(
                        "vendor.START.low-latency.enable",
                        "vendor.low-latency.enable",
                        "vendor.mtk-codec2.low-latency-mode")));
        assertNull(VendorLowLatencyKeys.detectLowLatencyParameter("c2.mtk.av1.decoder",
                Arrays.asList("vendor.START.low-latency.enable", "vendor.mtk-codec2.color-range")));
    }
}
