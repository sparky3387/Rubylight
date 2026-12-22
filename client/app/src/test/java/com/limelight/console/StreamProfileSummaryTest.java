package com.limelight.console;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.content.Context;
import android.preference.PreferenceManager;

import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.preferences.AppStreamSettings;
import com.limelight.preferences.HostStreamProfile;

import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class StreamProfileSummaryTest {
    private Context context;

    @Before
    public void setUp() {
        context = RuntimeEnvironment.getApplication();
        PreferenceManager.getDefaultSharedPreferences(context).edit().clear().commit();
        context.getSharedPreferences("AppStreamSettings", Context.MODE_PRIVATE).edit().clear().commit();
    }

    @Test
    public void theValuesLineNamesResolutionFrameRateAndBitrate() {
        assertEquals("1920 × 1080, 60 FPS, 40 Mbps", StreamProfileSummary.values(context, 1920, 1080, 60, 40000));
        assertEquals("1280 × 720, 120 FPS, 12.5 Mbps", StreamProfileSummary.values(context, 1280, 720, 120, 12500));
    }

    @Test
    public void summaryUsesStableIdWhenNativeSourceHasNoAppUuid() {
        HostStreamProfile game = new HostStreamProfile();
        game.bitrate = 55000;
        AppStreamSettings.save(context, "pc1", "uuid-portal", 11, game);
        ComputerDetails host = new ComputerDetails();
        host.uuid = "pc1";
        host.caps = HostCapabilities.UNKNOWN;

        StreamProfileSummary summary = StreamProfileSummary.of(context, host, null, "uuid-portal", 99);
        assertTrue(summary.values, summary.values.contains("55"));
        assertNotNull(summary.layers);
    }
}
