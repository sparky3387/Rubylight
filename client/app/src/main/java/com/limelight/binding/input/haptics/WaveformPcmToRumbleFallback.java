package com.limelight.binding.input.haptics;

import java.util.ArrayList;
import java.util.List;

/**
 * Opt-in converter turning incoming authored 48 kHz stereo S16LE DualSense waveform PCM packets
 * ({@code 0x5601}) into smooth dual-band standard gamepad rumble envelopes {@code (lowFreqMotor,
 * highFreqMotor)} for controllers without a hardware waveform haptics sink.
 *
 * <p>Uses a 1-pole crossover at {@value #CROSSOVER_HZ} Hz to separate heavy low-frequency impact
 * energy from crisp high-frequency texture energy, followed by asymmetric attack/release envelope
 * smoothing so 5 ms packets feel continuous without motor chatter. Enforces monotonic sequence
 * filtering (wrap-safe signed subtraction) and resets filter state on sequence gaps or expiry.
 *
 * <p>Design draws inspiration from {@code qiin2333/moonlight-vplus}
 * ({@code AuthoredPcmFallback.kt}, GPL-3.0).
 */
public final class WaveformPcmToRumbleFallback {
    public static final int SAMPLE_RATE_HZ = 48_000;
    public static final int MAX_PACKET_BYTES = 960;
    public static final double CROSSOVER_HZ = 140.0;

    private static final float LP_ALPHA = (float) (
            (2.0 * Math.PI * CROSSOVER_HZ) / (2.0 * Math.PI * CROSSOVER_HZ + SAMPLE_RATE_HZ));
    private static final float ATTACK = 0.45f;
    private static final float RELEASE = 0.22f;
    private static final float LOW_GAIN = 2.6f;
    private static final float HIGH_GAIN = 2.1f;
    private static final float NOISE_FLOOR = 0.015f;

    /** Resulting standard rumble motor values (unsigned 16-bit packed into Java {@code short}). */
    public static final class MotorLevel {
        public short low;
        public short high;

        public MotorLevel(short low, short high) {
            this.low = low;
            this.high = high;
        }
    }

    private static final int FAST_SLOTS = 16;

    private static final class SlotState {
        final short controllerNumber;
        final MotorLevel scratch = new MotorLevel((short) 0, (short) 0);
        boolean haveSequence;
        int lastSequence;
        float lpState;
        float envLow;
        float envHigh;

        SlotState(short controllerNumber) {
            this.controllerNumber = controllerNumber;
        }

        void resetFilters() {
            lpState = 0f;
            envLow = 0f;
            envHigh = 0f;
        }
    }

    private final SlotState[] fastSlots = new SlotState[FAST_SLOTS];
    private List<SlotState> extraSlots;

    private SlotState getOrCreateSlot(short controllerNumber) {
        if (controllerNumber >= 0 && controllerNumber < FAST_SLOTS) {
            SlotState state = fastSlots[controllerNumber];
            if (state == null) {
                state = new SlotState(controllerNumber);
                fastSlots[controllerNumber] = state;
            }
            return state;
        }
        if (extraSlots == null) {
            extraSlots = new ArrayList<>(4);
        }
        for (int i = 0; i < extraSlots.size(); i++) {
            SlotState state = extraSlots.get(i);
            if (state.controllerNumber == controllerNumber) {
                return state;
            }
        }
        SlotState state = new SlotState(controllerNumber);
        extraSlots.add(state);
        return state;
    }

    /**
     * Converts one authored waveform PCM packet for {@code controllerNumber} into smooth rumble
     * levels, or returns {@code null} if the packet is malformed, duplicate, or out of order.
     *
     * <p>Reuses a per-slot {@link MotorLevel} instance to avoid hot-path allocations; callers
     * should read {@code low} and {@code high} immediately without retaining the reference.
     */
    public synchronized MotorLevel process(short controllerNumber, int sequence, byte[] pcm) {
        if (pcm == null || pcm.length < 4 || pcm.length > MAX_PACKET_BYTES || (pcm.length & 3) != 0) {
            return null;
        }
        SlotState state = getOrCreateSlot(controllerNumber);
        // Signed subtraction safely handles uint32 sequence wrap.
        if (state.haveSequence && (sequence - state.lastSequence) <= 0) {
            return null;
        }
        if (state.haveSequence && sequence != state.lastSequence + 1) {
            state.resetFilters();
        }
        state.haveSequence = true;
        state.lastSequence = sequence;

        int frames = pcm.length / 4;
        double lowEnergy = 0.0;
        double highEnergy = 0.0;
        float lp = state.lpState;
        for (int f = 0; f < frames; f++) {
            int off = f * 4;
            short l = (short) ((pcm[off] & 0xFF) | (pcm[off + 1] << 8));
            short r = (short) ((pcm[off + 2] & 0xFF) | (pcm[off + 3] << 8));
            float mono = (l + r) * (0.5f / 32768f);
            lp += LP_ALPHA * (mono - lp);
            float hp = mono - lp;
            lowEnergy += (double) lp * lp;
            highEnergy += (double) hp * hp;
        }
        state.lpState = lp;

        float lowRms = (float) Math.sqrt(lowEnergy / frames);
        float highRms = (float) Math.sqrt(highEnergy / frames);

        float lowTarget = lowRms < NOISE_FLOOR ? 0f : softLimit(lowRms * LOW_GAIN);
        float highTarget = highRms < NOISE_FLOOR ? 0f : softLimit(highRms * HIGH_GAIN);

        state.envLow = smooth(state.envLow, lowTarget);
        state.envHigh = smooth(state.envHigh, highTarget);

        state.scratch.low = toMotor(state.envLow);
        state.scratch.high = toMotor(state.envHigh);
        return state.scratch;
    }

    /** Clears filter and sequence state for a controller slot (e.g. on detach or fallback expiry). */
    public synchronized void resetSlot(short controllerNumber) {
        if (controllerNumber >= 0 && controllerNumber < FAST_SLOTS) {
            fastSlots[controllerNumber] = null;
            return;
        }
        if (extraSlots != null) {
            for (int i = 0; i < extraSlots.size(); i++) {
                if (extraSlots.get(i).controllerNumber == controllerNumber) {
                    extraSlots.remove(i);
                    return;
                }
            }
        }
    }

    /** Clears all slot state (on stream stop or when fallback is toggled off). */
    public synchronized void clear() {
        for (int i = 0; i < FAST_SLOTS; i++) {
            fastSlots[i] = null;
        }
        if (extraSlots != null) {
            extraSlots.clear();
        }
    }

    private static float smooth(float current, float target) {
        float coeff = target > current ? ATTACK : RELEASE;
        float next = current + coeff * (target - current);
        return next < 0.008f ? 0f : next;
    }

    private static float softLimit(float x) {
        if (x <= 0f) return 0f;
        return x / (1f + 0.35f * x);
    }

    private static short toMotor(float level) {
        float clamped = Math.max(0f, Math.min(1f, level));
        return (short) Math.round(clamped * 65535f);
    }
}
