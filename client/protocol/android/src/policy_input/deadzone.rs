//! JNI exports for `nightjar_policy::controller::deadzone`.

use jni::JNIEnv;
use jni::objects::{JClass, JFloatArray, JIntArray};
use jni::sys::jfloat;
use nightjar_policy::controller::deadzone::{
    apply_stick_deadzone, apply_stick_deadzone_range, normalize_usb_axes_with_outer,
};

use super::{write_floats, write_ints};

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_applyStickDeadzone(
    mut env: JNIEnv,
    _: JClass,
    x: jfloat,
    y: jfloat,
    deadzone_radius: jfloat,
    out: JFloatArray,
) {
    let (ox, oy) = apply_stick_deadzone(x, y, deadzone_radius);
    write_floats(&mut env, &out, &[ox, oy]);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_applyStickDeadzoneRange(
    mut env: JNIEnv,
    _: JClass,
    x: jfloat,
    y: jfloat,
    inner_radius: jfloat,
    outer_deadzone: jfloat,
    out: JFloatArray,
) {
    let (ox, oy) = apply_stick_deadzone_range(x, y, inner_radius, outer_deadzone);
    write_floats(&mut env, &out, &[ox, oy]);
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarInputJni_normalizeUsbAxes(
    mut env: JNIEnv,
    _: JClass,
    ls_x: jfloat,
    ls_y: jfloat,
    rs_x: jfloat,
    rs_y: jfloat,
    lt: jfloat,
    rt: jfloat,
    left_deadzone: jfloat,
    right_deadzone: jfloat,
    outer_deadzone: jfloat,
    trigger_deadzone: jfloat,
    out: JIntArray,
) {
    let ([lx, ly, rx, ry], [lt_u8, rt_u8]) = normalize_usb_axes_with_outer(
        ls_x,
        ls_y,
        rs_x,
        rs_y,
        lt,
        rt,
        left_deadzone,
        right_deadzone,
        outer_deadzone,
        trigger_deadzone,
    );
    write_ints(
        &mut env,
        &out,
        &[
            i32::from(lx),
            i32::from(ly),
            i32::from(rx),
            i32::from(ry),
            i32::from(lt_u8),
            i32::from(rt_u8),
        ],
    );
}
