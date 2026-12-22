package com.limelight.binding.video;

import android.app.Application;
import android.content.Context;
import android.preference.PreferenceManager;

import com.limelight.preferences.PreferenceConfiguration;
import com.limelight.utils.DeviceResults;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.MediaCodecInfoBuilder;
import org.robolectric.util.ReflectionHelpers;
import org.robolectric.util.ReflectionHelpers.ClassParameter;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class)
public class DecoderBenchmarkCompatibilityTest {
    private static String key(int mode) {
        return ReflectionHelpers.callStaticMethod(DecoderBenchmark.class, "key",
                ClassParameter.from(int.class, mode));
    }

    @Test
    public void storedMeasurementsMatchCurrentKeyAndRejectStaleKey() {
        Application app = RuntimeEnvironment.getApplication();
        String name = "c2.amlogic.hevc.decoder";
        android.media.MediaCodecInfo decoder = MediaCodecInfoBuilder.newBuilder().setName(name).build();
        app.getSharedPreferences("decoder_benchmark", Context.MODE_PRIVATE).edit().clear()
                .putString("key", key(PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO))
                .putLong(name + "|video/hevc", 2500L).commit();
        assertEquals(2500L, DecoderBenchmark.result(app, decoder, "video/hevc"));
        assertNotNull(DecoderBenchmark.summary(app));
        DeviceResults results = new DeviceResults();
        DecoderBenchmark.addTo(app, results);
        assertTrue(results.decoderBenchmarkMeasured);
        assertEquals(1, results.decoders.size());

        // Switching the HEVC low-latency setting invalidates stored measurements.
        PreferenceManager.getDefaultSharedPreferences(app).edit()
                .putString(PreferenceConfiguration.HEVC_LOW_LATENCY_MODE_PREF_STRING, "on")
                .putBoolean(PreferenceConfiguration.DISABLE_HEVC_LOW_LATENCY_PREF_STRING, false)
                .commit();
        assertEquals(0L, DecoderBenchmark.result(app, decoder, "video/hevc"));
        assertNull(DecoderBenchmark.summary(app));
        PreferenceManager.getDefaultSharedPreferences(app).edit().clear().commit();

        app.getSharedPreferences("decoder_benchmark", Context.MODE_PRIVATE).edit()
                .putString("key", "stale-key").commit();
        assertEquals(0L, DecoderBenchmark.result(app, decoder, "video/hevc"));
        assertNull(DecoderBenchmark.summary(app));
        DeviceResults stale = new DeviceResults();
        DecoderBenchmark.addTo(app, stale);
        assertFalse(stale.decoderBenchmarkMeasured);
        assertEquals(0, stale.decoders.size());
    }

    @Test
    public void autoKeyKeepsExistingFormat() {
        assertTrue(key(PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO).endsWith("|hevc-low-latency-off=false"));
        assertTrue(key(PreferenceConfiguration.HEVC_LOW_LATENCY_OFF).endsWith("|hevc-low-latency-off=true"));
        assertTrue(key(PreferenceConfiguration.HEVC_LOW_LATENCY_ON)
                .endsWith("|hevc-low-latency-off=false|hevc-low-latency-on"));
    }

    @Test
    public void summaryRespectsMediaTekModeAndQuarantineAndInterruptedRemeasureClearsStaleEntries() {
        Application app = RuntimeEnvironment.getApplication();
        PreferenceManager.getDefaultSharedPreferences(app).edit().clear().commit();
        VendorKeyHangs.clear(app);
        android.content.SharedPreferences stored = app.getSharedPreferences("decoder_benchmark", Context.MODE_PRIVATE);
        String oldKey = key(PreferenceConfiguration.HEVC_LOW_LATENCY_AUTO);
        stored.edit().clear()
                .putString("key", oldKey)
                .putBoolean("complete", true)
                .putLong("c2.mtk.avc.decoder|video/avc", 2000L)
                .putLong("c2.mtk.hevc.decoder|video/hevc", 3000L)
                .putLong("c2.mtk.av1.decoder|video/av01", 4000L)
                .commit();
        assertNotNull(DecoderBenchmark.summary(app));

        // Switching MediaTek mode invalidates summary() as well as result().
        PreferenceManager.getDefaultSharedPreferences(app).edit()
                .putString(PreferenceConfiguration.MTK_LOW_LATENCY_MODE_PREF_STRING, "off")
                .commit();
        assertNull(DecoderBenchmark.summary(app));

        // Interrupted remeasurement under the new key (only H.264 finishes before a stream starts)
        // must drop previous-generation HEVC/AV1 timings atomically.
        String newKey = oldKey + "|mtk-low-latency-off";
        android.content.SharedPreferences.Editor editor = DecoderBenchmark.beginGeneration(stored, false);
        editor.putLong("c2.mtk.avc.decoder|video/avc", 2100L);
        DecoderBenchmark.commitGeneration(editor, newKey, false, true, false);

        assertEquals(newKey, stored.getString("key", ""));
        assertFalse(stored.getBoolean("complete", true));
        assertEquals(2100L, stored.getLong("c2.mtk.avc.decoder|video/avc", 0L));
        assertEquals(0L, stored.getLong("c2.mtk.hevc.decoder|video/hevc", 0L));
        assertEquals(0L, stored.getLong("c2.mtk.av1.decoder|video/av01", 0L));
        assertNotNull(DecoderBenchmark.summary(app));
        assertTrue(DecoderBenchmark.summary(app).contains("H.264"));
        assertFalse(DecoderBenchmark.summary(app).contains("HEVC"));

        // Recording a vendor hang quarantine invalidates summary() too.
        VendorKeyHangs.record(app, VendorKeyHangs.key("c2.mtk.hevc.decoder", "video/hevc"),
                java.util.Collections.singletonList("vendor.mtk.vdec.low-latency.mode=1"));
        assertNull(DecoderBenchmark.summary(app));

        VendorKeyHangs.clear(app);
        PreferenceManager.getDefaultSharedPreferences(app).edit().clear().commit();
    }
}
