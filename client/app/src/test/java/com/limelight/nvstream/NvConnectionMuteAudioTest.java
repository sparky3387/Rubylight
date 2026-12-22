/** Per-launch passthrough eligibility, route changes and negotiated Opus feedback. */
package com.limelight.nvstream;

import com.limelight.R;
import com.limelight.binding.audio.AndroidAudioRenderer;
import com.limelight.binding.audio.SilentAudioRenderer;
import com.limelight.nvstream.av.audio.AudioRenderer;
import com.limelight.nvstream.http.NvApp;
import com.limelight.preferences.PreferenceConfiguration;

import org.junit.Test;

import static com.limelight.nvstream.jni.MoonBridge.*;
import static org.junit.Assert.*;

public class NvConnectionMuteAudioTest {
    private final PreferenceConfiguration prefs = new PreferenceConfiguration();
    private final AudioRenderer output = new AndroidAudioRenderer(null, false);
    private final NvApp game = new NvApp("Game");

    private void assertDisabled(NvApp app, AudioRenderer renderer) {
        NvConnectionAudio.Passthrough request = NvConnectionAudio.passthrough(
                prefs, app, renderer, 6, channels -> { throw new AssertionError("probed silent output"); });
        assertEquals(0, request.codecs());
        assertEquals(0, request.fallbackMessage(AUDIO_CODEC_OPUS));
    }

    @Test public void disabledMutedAndInputOnlyLaunchesNeverProbeOrWarn() {
        prefs.audioPassthroughCodec = AUDIO_CODEC_AC3;
        assertDisabled(game, output);
        prefs.audioPassthrough = true;
        // A PC or game can mute a globally audible stream.
        assertDisabled(game, new SilentAudioRenderer());
        assertDisabled(NvApp.micOnly("Mic"), new SilentAudioRenderer());
        assertDisabled(new NvApp("Input", 2147483506, false), output);
        game.setSmallStreamInputOnly(true);
        assertDisabled(game, output);
    }

    @Test public void defaultMediaRouteCannotAuthorizeAnUnverifiedPreferredOutput() {
        prefs.audioPassthrough = true;
        for (String device : new String[] {"bluetooth", "usb"}) {
            // The renderer has an explicit output, but it is unavailable at launch.
            AudioRenderer preferred = new AndroidAudioRenderer(null, false, null, device);
            for (int selected : new int[] {AUDIO_CODEC_AC3, AUDIO_CODEC_EAC3}) {
                prefs.audioPassthroughCodec = selected;
                NvConnectionAudio.Passthrough request = NvConnectionAudio.passthrough(
                        prefs, game, preferred, 6, channels -> selected);
                assertEquals(0, request.codecs());
                assertEquals(R.string.audio_passthrough_output_fallback, request.fallbackMessage(AUDIO_CODEC_OPUS));
            }
            prefs.audioPassthroughCodec = 0;
            int direct = AUDIO_CODEC_PCM | AUDIO_CODEC_AC3;
            assertEquals(direct, NvConnectionAudio.passthrough(prefs, game, preferred, 6, channels -> direct).codecs());
        }
    }

    @Test public void unmutedOverrideRechecksTheRouteAndReportsOnlyConfirmedOpus() {
        prefs.audioPassthrough = true;
        prefs.audioPassthroughCodec = AUDIO_CODEC_AC3;
        prefs.muteAudio = true; // Global mute overridden by the PC or game that selected output.
        NvConnectionAudio.Passthrough first = NvConnectionAudio.passthrough(prefs, game, output, 6,
                channels -> AUDIO_CODEC_PCM | AUDIO_CODEC_AC3 | AUDIO_CODEC_EAC3);
        assertEquals(AUDIO_CODEC_AC3, first.codecs());
        assertEquals(0, first.fallbackMessage(0));
        assertEquals(0, first.fallbackMessage(AUDIO_CODEC_AC3));
        assertEquals(R.string.audio_passthrough_host_fallback, first.fallbackMessage(AUDIO_CODEC_OPUS));

        NvConnectionAudio.Passthrough resume = NvConnectionAudio.passthrough(prefs, game, output, 6,
                channels -> AUDIO_CODEC_PCM | AUDIO_CODEC_EAC3);
        assertEquals(0, resume.codecs());
        assertEquals(R.string.audio_passthrough_output_fallback, resume.fallbackMessage(AUDIO_CODEC_OPUS));
        assertDisabled(game, new SilentAudioRenderer());

        prefs.audioPassthroughCodec = 0;
        NvConnectionAudio.Passthrough automatic = NvConnectionAudio.passthrough(prefs, game, output, 6,
                channels -> AUDIO_CODEC_PCM | AUDIO_CODEC_EAC3);
        assertEquals(AUDIO_CODEC_PCM | AUDIO_CODEC_EAC3, automatic.codecs());
        assertEquals(0, automatic.fallbackMessage(AUDIO_CODEC_OPUS));
    }
}
