//! JNI input entry points for `com.limelight.nvstream.jni.NightjarJni` (mouse, keyboard,
//! touch, physical touchpad, pen, and controllers).

use jni::JNIEnv;
use jni::objects::{JByteArray, JClass, JFloatArray, JIntArray, JShortArray};
use jni::sys::{JNI_FALSE, jboolean, jbyte, jfloat, jint, jshort};

use nightjar_core::input::InputQueue;
use nightjar_core::input::queue::InputError;

use crate::{engine, extras, touchpad};

/// One decoded touch event of a batched [`Java_com_limelight_nvstream_jni_NightjarJni_sendTouchEvents`]
/// call. The event list arrives in sample-major order (each batched sample's pointers, then the
/// newest sample's pointers), and is sent in that exact order.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct TouchSample {
    event: u8,
    pointer_id: u32,
    x: f32,
    y: f32,
    pressure: f32,
    major: f32,
    minor: f32,
    rotation: u16,
}

/// Touch events decoded per stack chunk in the batched JNI entry point.
const TOUCH_EVENT_STACK: usize = 64;

fn valid_touch_batch_count(count: jint, array_lengths: &[Option<usize>]) -> Option<usize> {
    if count < 0 {
        return None;
    }
    let count = count as usize;
    if count > 0
        && array_lengths
            .iter()
            .any(|len| len.is_none_or(|len| len < count))
    {
        return None;
    }
    Some(count)
}

#[allow(clippy::too_many_arguments)]
fn read_touch_samples(
    env: &JNIEnv,
    events: &JByteArray,
    ids: &JIntArray,
    xs: &JFloatArray,
    ys: &JFloatArray,
    pressures: &JFloatArray,
    majors: &JFloatArray,
    minors: &JFloatArray,
    rotations: &JShortArray,
    start: usize,
    out: &mut [TouchSample],
) -> bool {
    let count = out.len();
    if count == 0 {
        return true;
    }
    let mut event_buf = [0i8; TOUCH_EVENT_STACK];
    let mut id_buf = [0i32; TOUCH_EVENT_STACK];
    let mut x_buf = [0f32; TOUCH_EVENT_STACK];
    let mut y_buf = [0f32; TOUCH_EVENT_STACK];
    let mut pressure_buf = [0f32; TOUCH_EVENT_STACK];
    let mut major_buf = [0f32; TOUCH_EVENT_STACK];
    let mut minor_buf = [0f32; TOUCH_EVENT_STACK];
    let mut rotation_buf = [0i16; TOUCH_EVENT_STACK];
    let start = start as i32;
    let ok = crate::bridge::clear_err(
        env,
        env.get_byte_array_region(events, start, &mut event_buf[..count]),
    )
    .is_some()
        && crate::bridge::clear_err(
            env,
            env.get_int_array_region(ids, start, &mut id_buf[..count]),
        )
        .is_some()
        && crate::bridge::clear_err(
            env,
            env.get_float_array_region(xs, start, &mut x_buf[..count]),
        )
        .is_some()
        && crate::bridge::clear_err(
            env,
            env.get_float_array_region(ys, start, &mut y_buf[..count]),
        )
        .is_some()
        && crate::bridge::clear_err(
            env,
            env.get_float_array_region(pressures, start, &mut pressure_buf[..count]),
        )
        .is_some()
        && crate::bridge::clear_err(
            env,
            env.get_float_array_region(majors, start, &mut major_buf[..count]),
        )
        .is_some()
        && crate::bridge::clear_err(
            env,
            env.get_float_array_region(minors, start, &mut minor_buf[..count]),
        )
        .is_some()
        && crate::bridge::clear_err(
            env,
            env.get_short_array_region(rotations, start, &mut rotation_buf[..count]),
        )
        .is_some();
    if !ok {
        return false;
    }
    for i in 0..count {
        out[i] = TouchSample {
            event: event_buf[i] as u8,
            pointer_id: id_buf[i] as u32,
            x: x_buf[i],
            y: y_buf[i],
            pressure: pressure_buf[i],
            major: major_buf[i],
            minor: minor_buf[i],
            rotation: rotation_buf[i] as u16,
        };
    }
    true
}

fn dispatch_touch_samples(
    samples: &[TouchSample],
    mut send: impl FnMut(&TouchSample) -> Result<(), InputError>,
) -> Result<(), InputError> {
    for sample in samples {
        send(sample)?;
    }
    Ok(())
}

/// Runs an input call on the session: 0 or the C API's error code (-2 without a stream).
fn input(f: impl FnOnce(&mut InputQueue) -> Result<(), nightjar_core::input::InputError>) -> jint {
    engine::with_input(-2, |q| extras::input_result(f(q)))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendMouseMove(
    _: JNIEnv,
    _: JClass,
    dx: jshort,
    dy: jshort,
) {
    input(|q| q.send_mouse_move(dx, dy));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendMousePosition(
    _: JNIEnv,
    _: JClass,
    x: jshort,
    y: jshort,
    width: jshort,
    height: jshort,
) {
    input(|q| q.send_mouse_position(x, y, width, height));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendMouseMoveAsMousePosition(
    _: JNIEnv,
    _: JClass,
    dx: jshort,
    dy: jshort,
    width: jshort,
    height: jshort,
) {
    input(|q| q.send_mouse_move_as_position(dx, dy, width, height));
}

/// `BUTTON_ACTION_PRESS` (0x07) or `BUTTON_ACTION_RELEASE` (0x08).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendMouseButton(
    _: JNIEnv,
    _: JClass,
    action: jbyte,
    button: jbyte,
) {
    input(|q| q.send_mouse_button(button as u8, action == 0x07));
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendMultiControllerInput(
    _: JNIEnv,
    _: JClass,
    controller: jshort,
    active_mask: jshort,
    buttons: jint,
    left_trigger: jbyte,
    right_trigger: jbyte,
    left_x: jshort,
    left_y: jshort,
    right_x: jshort,
    right_y: jshort,
) {
    input(|q| {
        q.send_controller(
            controller as u16,
            active_mask as u16,
            buttons as u32,
            left_trigger as u8,
            right_trigger as u8,
            (left_x, left_y),
            (right_x, right_y),
        )
    });
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendTouchEvent(
    _: JNIEnv,
    _: JClass,
    event: jbyte,
    pointer_id: jint,
    x: jfloat,
    y: jfloat,
    pressure: jfloat,
    contact_major: jfloat,
    contact_minor: jfloat,
    rotation: jshort,
) -> jint {
    input(|q| {
        q.send_touch(
            event as u8,
            pointer_id as u32,
            x,
            y,
            pressure,
            contact_major,
            contact_minor,
            rotation as u16,
        )
    })
}

/// Sends one MotionEvent's touch samples in sample-major order under one input lock and one
/// control-thread wake. Arrays shorter than `count` (or a negative `count`) are invalid (-3);
/// without a session the call returns -2 and a host without touch support `LI_ERR_UNSUPPORTED`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendTouchEvents(
    env: JNIEnv,
    _: JClass,
    events: JByteArray,
    ids: JIntArray,
    xs: JFloatArray,
    ys: JFloatArray,
    pressures: JFloatArray,
    majors: JFloatArray,
    minors: JFloatArray,
    rotations: JShortArray,
    count: jint,
) -> jint {
    if engine::session_id().is_none() {
        return -2;
    }
    let lengths = [
        crate::bridge::array_len(&env, &events),
        crate::bridge::array_len(&env, &ids),
        crate::bridge::array_len(&env, &xs),
        crate::bridge::array_len(&env, &ys),
        crate::bridge::array_len(&env, &pressures),
        crate::bridge::array_len(&env, &majors),
        crate::bridge::array_len(&env, &minors),
        crate::bridge::array_len(&env, &rotations),
    ];
    let Some(count) = valid_touch_batch_count(count, &lengths) else {
        return extras::input_result(Err(InputError::Invalid));
    };
    input(|q| {
        if count == 0 {
            return Ok(());
        }
        let mut samples = [TouchSample::default(); TOUCH_EVENT_STACK];
        let mut start = 0;
        while start < count {
            let n = (count - start).min(TOUCH_EVENT_STACK);
            if !read_touch_samples(
                &env,
                &events,
                &ids,
                &xs,
                &ys,
                &pressures,
                &majors,
                &minors,
                &rotations,
                start,
                &mut samples[..n],
            ) {
                return Err(InputError::Invalid);
            }
            dispatch_touch_samples(&samples[..n], |sample| {
                q.send_touch(
                    sample.event,
                    sample.pointer_id,
                    sample.x,
                    sample.y,
                    sample.pressure,
                    sample.major,
                    sample.minor,
                    sample.rotation,
                )
            })?;
            start += n;
        }
        Ok(())
    })
}

/// How the host takes a physical touchpad's fingers: `RustBridge.TOUCHPAD_NONE`, `_INDIVIDUAL`
/// or `_FRAME`; none without a session.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_touchpadTransport(
    _: JNIEnv,
    _: JClass,
) -> jint {
    engine::with_input(touchpad::TRANSPORT_NONE, |q| {
        touchpad::transport_code(q.feature_flags())
    })
}

/// One motion event of a physical touchpad: the first `count` fingers still on it (ids, and
/// positions on the touchpad's surface, 0-1), its click, and its size in millimetres (0 when
/// unknown). Returns 0, or the input error code.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_touchpadFrame(
    env: JNIEnv,
    _: JClass,
    device: jint,
    ids: JIntArray,
    xs: JFloatArray,
    ys: JFloatArray,
    pressures: JFloatArray,
    count: jint,
    button: jboolean,
    width_mm: jshort,
    height_mm: jshort,
) -> jint {
    let Some(session) = engine::session_id() else {
        return -2;
    };
    let count = count.clamp(0, 16) as usize;
    let mut id = [0i32; 16];
    let mut x = [0f32; 16];
    let mut y = [0f32; 16];
    let mut pressure = [0f32; 16];
    if count > 0
        && (!crate::bridge::read_ints(&env, &ids, &mut id[..count])
            || !crate::bridge::read_floats(&env, &xs, &mut x[..count])
            || !crate::bridge::read_floats(&env, &ys, &mut y[..count])
            || !crate::bridge::read_floats(&env, &pressures, &mut pressure[..count]))
    {
        return -3;
    }
    let contacts = touchpad::contacts(&id[..count], &x[..count], &y[..count], &pressure[..count]);
    let outs = touchpad::frame(
        session,
        device,
        contacts,
        button != JNI_FALSE,
        width_mm.max(0) as u16,
        height_mm.max(0) as u16,
    );
    input(|q| touchpad::send(outs, q))
}

/// Lifts the touchpad's fingers on the host (capture or focus lost).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_touchpadCancel(
    _: JNIEnv,
    _: JClass,
) -> jint {
    let Some(session) = engine::session_id() else {
        return -2;
    };
    let outs = touchpad::track(session, |t| t.cancel());
    input(|q| touchpad::send(outs, q))
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendPenEvent(
    _: JNIEnv,
    _: JClass,
    event: jbyte,
    tool: jbyte,
    buttons: jbyte,
    x: jfloat,
    y: jfloat,
    pressure: jfloat,
    contact_major: jfloat,
    contact_minor: jfloat,
    rotation: jshort,
    tilt: jbyte,
) -> jint {
    input(|q| {
        q.send_pen(
            event as u8,
            tool as u8,
            buttons as u8,
            x,
            y,
            pressure,
            contact_major,
            contact_minor,
            rotation as u16,
            tilt as u8,
            // Android's MotionEvent has no barrel roll axis: pens go as the stock packet.
            rubylight_protocol::pen::ROLL_UNKNOWN,
        )
    })
}

/// Which controller `controller` is, by its USB vendor and product: send it before the arrival.
/// The queue drops it for a host without `ControllerIdentityVersion`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendControllerIdentityEvent(
    _: JNIEnv,
    _: JClass,
    controller: jbyte,
    vendor: jint,
    product: jint,
) -> jint {
    input(|q| q.send_controller_identity(controller as u8, vendor as u16, product as u16))
}

/// Sends a physical Steam Controller (2026)'s 84-byte firmware attributes packet (`0x5500_0008`)
/// before its `LI_CTYPE_STEAM` arrival (on initial connect and reconnect).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendSteamAttributesEvent(
    env: JNIEnv,
    _: JClass,
    controller: jbyte,
    packet: JByteArray,
) -> jint {
    let Some(bytes) = crate::bridge::byte_array_vec(&env, &packet) else {
        return -3;
    };
    let Ok(mut attributes) = rubylight_protocol::steam_controller::SteamAttributes::decode(&bytes)
    else {
        return -3;
    };
    attributes.controller = controller as u8;
    input(|q| q.send_steam_attributes(attributes))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendControllerArrivalEvent(
    _: JNIEnv,
    _: JClass,
    controller: jbyte,
    active_mask: jshort,
    kind: jbyte,
    supported_buttons: jint,
    capabilities: jshort,
) -> jint {
    input(|q| {
        q.send_controller_arrival(
            controller as u8,
            active_mask as u16,
            kind as u8,
            supported_buttons as u32,
            capabilities as u16,
        )
    })
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendControllerTouchEvent(
    _: JNIEnv,
    _: JClass,
    controller: jbyte,
    event: jbyte,
    pointer_id: jint,
    x: jfloat,
    y: jfloat,
    pressure: jfloat,
) -> jint {
    // LiSendControllerTouchEvent is touchpad 0 of LiSendControllerTouchEvent2.
    input(|q| {
        q.send_controller_touch(
            controller as u8,
            event as u8,
            0,
            pointer_id as u32,
            x,
            y,
            pressure,
        )
    })
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendControllerTouchEvent2(
    _: JNIEnv,
    _: JClass,
    controller: jbyte,
    event: jbyte,
    touchpad: jbyte,
    pointer_id: jint,
    x: jfloat,
    y: jfloat,
    pressure: jfloat,
) -> jint {
    input(|q| {
        q.send_controller_touch(
            controller as u8,
            event as u8,
            touchpad as u8,
            pointer_id as u32,
            x,
            y,
            pressure,
        )
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendControllerMotionEvent(
    _: JNIEnv,
    _: JClass,
    controller: jbyte,
    kind: jbyte,
    x: jfloat,
    y: jfloat,
    z: jfloat,
) -> jint {
    input(|q| q.send_controller_motion(controller as u8, kind as u8, x, y, z))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendControllerBatteryEvent(
    _: JNIEnv,
    _: JClass,
    controller: jbyte,
    state: jbyte,
    percentage: jbyte,
) -> jint {
    input(|q| q.send_controller_battery(controller as u8, state as u8, percentage as u8))
}

/// `KEY_ACTION_DOWN` (0x03) or `KEY_ACTION_UP` (0x04).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendKeyboardInput(
    _: JNIEnv,
    _: JClass,
    key: jshort,
    action: jbyte,
    modifiers: jbyte,
    flags: jbyte,
) {
    input(|q| q.send_keyboard(key as u16, action == 0x03, modifiers as u8, flags as u8));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendMouseHighResScroll(
    _: JNIEnv,
    _: JClass,
    amount: jshort,
) {
    input(|q| q.send_high_res_scroll(amount));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendMouseHighResHScroll(
    _: JNIEnv,
    _: JClass,
    amount: jshort,
) {
    input(|q| q.send_high_res_hscroll(amount));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarJni_sendUtf8Text(
    env: JNIEnv,
    _: JClass,
    text: JByteArray,
) {
    let Some(bytes) = crate::bridge::byte_array_vec(&env, &text) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
    input(|q| q.send_text(&text));
}

#[cfg(test)]
mod tests {
    use super::*;
    use nightjar_core::control::HostCapabilities;
    use nightjar_core::control::negotiation::feature;

    fn sample(event: u8, pointer_id: u32, x: f32, y: f32) -> TouchSample {
        TouchSample {
            event,
            pointer_id,
            x,
            y,
            pressure: 0.5,
            major: 0.1,
            minor: 0.2,
            rotation: 90,
        }
    }

    fn send_all(
        samples: &[TouchSample],
        mut send: impl FnMut(&TouchSample) -> Result<(), InputError>,
    ) -> Result<(), InputError> {
        dispatch_touch_samples(samples, |sample| send(sample))
    }

    #[test]
    fn touch_batch_count_rejects_negative_and_short_arrays() {
        assert_eq!(valid_touch_batch_count(-1, &[]), None);
        assert_eq!(valid_touch_batch_count(0, &[]), Some(0));
        assert_eq!(valid_touch_batch_count(0, &[None; 8]), Some(0));
        assert_eq!(valid_touch_batch_count(3, &[Some(3); 8]), Some(3));
        assert_eq!(valid_touch_batch_count(3, &[Some(4); 8]), Some(3));
        assert_eq!(
            valid_touch_batch_count(
                3,
                &[
                    Some(3),
                    Some(2),
                    Some(3),
                    Some(3),
                    Some(3),
                    Some(3),
                    Some(3),
                    Some(3)
                ]
            ),
            None
        );
        assert_eq!(valid_touch_batch_count(3, &[None; 8]), None);
        assert_eq!(valid_touch_batch_count(65, &[Some(64); 8]), None);
        assert_eq!(valid_touch_batch_count(65, &[Some(65); 8]), Some(65));
    }

    #[test]
    fn touch_batch_dispatch_preserves_sample_major_order_and_stops_on_error() {
        // 3 pointers x 3 samples, sample-major: sample 0 pointers 0..2, sample 1, sample 2.
        let samples: Vec<TouchSample> = (0..3)
            .flat_map(|s| (0..3).map(move |p| sample(4, p, s as f32, p as f32)))
            .collect();
        let mut seen = Vec::new();
        assert_eq!(
            send_all(&samples, |sample| {
                seen.push((sample.pointer_id, sample.x, sample.y));
                Ok(())
            }),
            Ok(())
        );
        assert_eq!(
            seen,
            vec![
                (0, 0.0, 0.0),
                (1, 0.0, 1.0),
                (2, 0.0, 2.0),
                (0, 1.0, 0.0),
                (1, 1.0, 1.0),
                (2, 1.0, 2.0),
                (0, 2.0, 0.0),
                (1, 2.0, 1.0),
                (2, 2.0, 2.0),
            ]
        );

        let mut attempted = 0;
        let result = send_all(&samples, |sample| {
            attempted += 1;
            if sample.pointer_id == 1 && sample.x == 0.0 {
                Err(InputError::QueueFull)
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err(InputError::QueueFull));
        assert_eq!(attempted, 2, "dispatch stops at the first failing sample");
    }

    #[test]
    fn touch_batch_feature_gate_matches_single_touch_events() {
        let samples = vec![sample(4, 0, 0.25, 0.5), sample(4, 1, 0.75, 0.5)];
        let caps = HostCapabilities {
            feature_flags: 0,
            ..Default::default()
        };
        let mut unsupported = InputQueue::new(&caps);
        let result = send_all(&samples, |sample| {
            unsupported.send_touch(
                sample.event,
                sample.pointer_id,
                sample.x,
                sample.y,
                sample.pressure,
                sample.major,
                sample.minor,
                sample.rotation,
            )
        });
        assert_eq!(
            extras::input_result(result),
            extras::LI_ERR_UNSUPPORTED,
            "a host without PEN_TOUCH_EVENTS refuses the batch"
        );

        let caps = HostCapabilities {
            feature_flags: feature::PEN_TOUCH_EVENTS,
            ..Default::default()
        };
        let mut supported = InputQueue::new(&caps);
        let result = send_all(&samples, |sample| {
            supported.send_touch(
                sample.event,
                sample.pointer_id,
                sample.x,
                sample.y,
                sample.pressure,
                sample.major,
                sample.minor,
                sample.rotation,
            )
        });
        assert_eq!(extras::input_result(result), 0);
    }
}
