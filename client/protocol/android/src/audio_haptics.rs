//! Lock-free Android audio-to-haptics PCM tap and JNI entry points backed by
//! `nightjar_policy::audio_haptics`.
//!
//! When audio-to-haptics is disabled (the default), [`tap_pcm`] performs a single relaxed atomic
//! load and returns immediately, adding zero allocations, zero locks, and zero latency to the
//! audio render thread (including the direct AAudio pointer fast path).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use jni::JNIEnv;
use jni::objects::{JClass, JIntArray, JShortArray};
use jni::sys::{JNI_TRUE, jboolean, jint, jlong};
use nightjar_policy::audio_haptics::{
    AudioHapticsConfig, AudioHapticsDsp, HapticFrame, OutputTarget, SceneMode, SpscPcmRing,
};

static AUDIO_HAPTICS_ACTIVE: AtomicBool = AtomicBool::new(false);
static DSP_RESET_PENDING: AtomicBool = AtomicBool::new(false);
static TAP_RING: OnceLock<SpscPcmRing> = OnceLock::new();
static DSP_STATE: OnceLock<Mutex<AudioHapticsDsp>> = OnceLock::new();

fn ring() -> &'static SpscPcmRing {
    TAP_RING.get_or_init(SpscPcmRing::new)
}

fn dsp() -> &'static Mutex<AudioHapticsDsp> {
    DSP_STATE.get_or_init(|| Mutex::new(AudioHapticsDsp::default()))
}

/// Wait-free, allocation-free PCM tap invoked from `renderers::Audio::play`.
#[inline]
pub fn tap_pcm(pcm: &[i16], channels: usize, sample_rate: u32) {
    if !AUDIO_HAPTICS_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    if let Some(r) = TAP_RING.get() {
        r.try_push_interleaved(pcm, channels, sample_rate);
    }
}

/// Wait-free cleanup invoked from `renderers::Audio::cleanup` on the audio producer thread.
/// Requests consumer-side ring drain and DSP reset without touching `read_pos` or locking `DSP_STATE`.
pub fn on_audio_cleanup() {
    if let Some(r) = TAP_RING.get() {
        r.request_clear();
    }
    DSP_RESET_PENDING.store(true, Ordering::Release);
}

fn configure_internal(
    enabled: bool,
    scene_ordinal: i32,
    target_ordinal: i32,
    intensity_pct: i32,
    noise_gate_pct: i32,
) {
    let config = AudioHapticsConfig {
        enabled,
        scene: SceneMode::from_ordinal(scene_ordinal),
        target: OutputTarget::from_ordinal(target_ordinal),
        intensity_pct: intensity_pct.clamp(10, 200) as u16,
        noise_gate_pct: noise_gate_pct.clamp(0, 100) as u8,
    };
    if !enabled {
        AUDIO_HAPTICS_ACTIVE.store(false, Ordering::Release);
    } else {
        let _ = ring();
    }
    {
        let mut guard = dsp().lock().unwrap_or_else(|e| e.into_inner());
        guard.set_config(config);
        if !enabled && let Some(r) = TAP_RING.get() {
            // Serialized with `step_internal` under `DSP_STATE`.
            r.clear();
        }
    }
    if enabled {
        AUDIO_HAPTICS_ACTIVE.store(true, Ordering::Release);
    }
}

fn step_internal(out: &mut [i32; 6]) -> usize {
    let Some(r) = TAP_RING.get() else {
        *out = [0; 6];
        return 0;
    };
    let mut scratch = [0i16; 1920];
    let mut guard = dsp().lock().unwrap_or_else(|e| e.into_inner());
    if DSP_RESET_PENDING.swap(false, Ordering::AcqRel) {
        guard.reset();
    }
    let (count, rate) = r.pop_into(&mut scratch);
    if count == 0 {
        *out = [0; 6];
        return 0;
    }
    let mut latest = HapticFrame::default();
    let mut any_transient = false;
    let mut max_trans_dur = 0u16;
    let mut max_device = 0u8;
    let mut max_low = 0u16;
    let mut max_high = 0u16;
    for chunk in scratch[..count].chunks(480) {
        let frame = guard.process_mono(chunk, rate);
        any_transient |= frame.has_transient;
        max_trans_dur = max_trans_dur.max(frame.transient_duration_ms);
        max_device = max_device.max(frame.device_amplitude);
        max_low = max_low.max(frame.gamepad_low);
        max_high = max_high.max(frame.gamepad_high);
        latest = frame;
    }
    out[0] = i32::from(max_device);
    out[1] = i32::from(max_low);
    out[2] = i32::from(max_high);
    out[3] = i32::from(any_transient);
    out[4] = i32::from(max_trans_dur);
    out[5] = latest.detected_scene.ordinal();
    count
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_audioHapticsConfigure(
    _: JNIEnv,
    _: JClass,
    enabled: jboolean,
    scene_ordinal: jint,
    target_ordinal: jint,
    intensity_pct: jint,
    noise_gate_pct: jint,
) {
    configure_internal(
        enabled == JNI_TRUE,
        scene_ordinal,
        target_ordinal,
        intensity_pct,
        noise_gate_pct,
    );
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_audioHapticsReset(
    _: JNIEnv,
    _: JClass,
) {
    AUDIO_HAPTICS_ACTIVE.store(false, Ordering::Release);
    DSP_RESET_PENDING.store(false, Ordering::Release);
    let mut guard = dsp().lock().unwrap_or_else(|e| e.into_inner());
    guard.reset();
    if let Some(r) = TAP_RING.get() {
        r.clear();
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_audioHapticsPushPcm(
    env: JNIEnv,
    _: JClass,
    pcm: JShortArray,
    length: jint,
    channels: jint,
    sample_rate: jint,
) -> jint {
    if !AUDIO_HAPTICS_ACTIVE.load(Ordering::Relaxed)
        || pcm.is_null()
        || length <= 0
        || channels <= 0
    {
        return 0;
    }
    let Ok(arr_len) = env.get_array_length(&pcm) else {
        let _ = env.exception_clear();
        return 0;
    };
    let len = (length as usize).min(arr_len.max(0) as usize).min(16_384);
    if len == 0 {
        return 0;
    }
    let mut stack = [0i16; 1920];
    let mut heap = Vec::new();
    let buf: &mut [i16] = if len <= stack.len() {
        &mut stack[..len]
    } else {
        heap.resize(len, 0);
        &mut heap
    };
    if env.get_short_array_region(&pcm, 0, buf).is_err() {
        let _ = env.exception_clear();
        return 0;
    }
    ring().try_push_interleaved(buf, channels as usize, sample_rate.max(8_000) as u32) as jint
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_audioHapticsStep(
    env: JNIEnv,
    _: JClass,
    out_ints: JIntArray,
) -> jint {
    if out_ints.is_null() {
        return 0;
    }
    let Ok(arr_len) = env.get_array_length(&out_ints) else {
        let _ = env.exception_clear();
        return 0;
    };
    if arr_len < 6 {
        return 0;
    }
    let mut out = [0i32; 6];
    let processed = step_internal(&mut out);
    if env.set_int_array_region(&out_ints, 0, &out).is_err() {
        let _ = env.exception_clear();
        return 0;
    }
    processed as jint
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_audioHapticsDroppedFrames(
    _: JNIEnv,
    _: JClass,
) -> jlong {
    TAP_RING
        .get()
        .map_or(0, |r| r.dropped_frames().min(i64::MAX as u64) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn tap_is_noop_when_disabled_and_streams_non_blockingly_when_enabled() {
        configure_internal(false, 0, 0, 100, 15);
        let sample = vec![20_000i16; 960];
        tap_pcm(&sample, 2, 48_000);
        let mut out = [0i32; 6];
        assert_eq!(step_internal(&mut out), 0);
        assert_eq!(out[0], 0);

        configure_internal(
            true,
            SceneMode::Game.ordinal(),
            OutputTarget::Both.ordinal(),
            100,
            10,
        );
        let mut stereo = Vec::with_capacity(4800 * 2);
        for i in 0..4800 {
            let v = ((2.0 * PI * 65.0 * i as f32 / 48_000.0).sin() * 28_000.0) as i16;
            stereo.push(v);
            stereo.push(v);
        }
        tap_pcm(&stereo, 2, 48_000);
        let mut peak_device = 0;
        let mut peak_low = 0;
        while step_internal(&mut out) > 0 {
            peak_device = peak_device.max(out[0]);
            peak_low = peak_low.max(out[1]);
        }
        assert!(peak_device > 100, "peak_device={peak_device}");
        assert!(peak_low > 25_000, "peak_low={peak_low}");
        configure_internal(false, 0, 0, 100, 15);
    }
}
