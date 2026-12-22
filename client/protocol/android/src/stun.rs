//! JNI bridge exports for `NightjarDiscoveryJni` RFC 5389 STUN packet encode/decode
//! (`nightjar_core::stun`).

use jni::JNIEnv;
use jni::objects::{JByteArray, JClass};
use jni::sys::{jbyteArray, jstring};
use nightjar_core::stun::{binding_request, mapped_address};

use crate::http::new_jstring;

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarDiscoveryJni_stunBindingRequest(
    env: JNIEnv,
    _: JClass,
    transaction: JByteArray,
) -> jbyteArray {
    let Some(tx_bytes) = crate::bridge::byte_array_vec(&env, &transaction) else {
        return std::ptr::null_mut();
    };
    let Ok(tx): Result<[u8; 12], _> = tx_bytes.try_into() else {
        return std::ptr::null_mut();
    };
    let req = binding_request(&tx);
    crate::bridge::new_byte_array(&env, &req)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_limelight_nvstream_jni_NightjarDiscoveryJni_stunMappedAddress(
    env: JNIEnv,
    _: JClass,
    response: JByteArray,
    transaction: JByteArray,
) -> jstring {
    let Some(resp_bytes) = crate::bridge::byte_array_vec(&env, &response) else {
        return std::ptr::null_mut();
    };
    let Some(tx_bytes) = crate::bridge::byte_array_vec(&env, &transaction) else {
        return std::ptr::null_mut();
    };
    let Ok(tx): Result<[u8; 12], _> = tx_bytes.try_into() else {
        return std::ptr::null_mut();
    };
    let Some(ip) = mapped_address(&resp_bytes, &tx) else {
        return std::ptr::null_mut();
    };
    new_jstring(&env, &ip.to_string())
}
