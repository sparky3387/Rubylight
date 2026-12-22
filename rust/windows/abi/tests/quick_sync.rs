//! Windows x64 layout checks for the system-memory encoder ABI.
//!
//! Compared with Intel Media SDK 1.13–1.35 (api/include/mfxvideo.h) and Intel VPL
//! 2.17 (include/vpl/mfxvideo.h) using Clang's x86_64-pc-windows-msvc target.
//! Keep fields that were reserved in 1.13–1.35 zero for that runtime.
#![cfg(all(windows, target_arch = "x86_64"))]

use butterpollo_win_abi::qsv::*;
use std::mem::{offset_of, size_of};

#[test]
fn shared_encoder_structures_have_the_intel_x64_layout() {
    assert_eq!(size_of::<mfxFrameSurface1>(), 184);
    assert_eq!(size_of::<mfxFrameInfo>(), 68);
    assert_eq!(size_of::<mfxFrameData>(), 96);
    assert_eq!(size_of::<mfxEncodeCtrl>(), 56);
    assert_eq!(size_of::<mfxVideoParam>(), 208);
    assert_eq!(size_of::<mfxInfoMFX>(), 136);
    assert_eq!(size_of::<mfxFrameAllocRequest>(), 92);
    assert_eq!(size_of::<mfxBitstream>(), 72);
    assert_eq!(size_of::<mfxExtCodingOption>(), 64);
    assert_eq!(size_of::<mfxExtCodingOption2>(), 68);
    assert_eq!(size_of::<mfxExtCodingOption3>(), 512);
    assert_eq!(size_of::<mfxExtVideoSignalInfo>(), 20);
    assert_eq!(size_of::<mfxExtEncoderResetOption>(), 32);
    assert_eq!(offset_of!(mfxFrameSurface1, Info), 16);
    assert_eq!(offset_of!(mfxFrameSurface1, Data), 88);
    assert_eq!(offset_of!(mfxFrameData, TimeStamp), 32);
    assert_eq!(offset_of!(mfxFrameData, Locked), 44);
    assert_eq!(offset_of!(mfxFrameInfo, FourCC), 32);
    assert_eq!(offset_of!(mfxFrameInfo, FrameRateExtN), 48);
    assert_eq!(offset_of!(mfxVideoParam, IOPattern), 186);
    assert_eq!(offset_of!(mfxVideoParam, ExtParam), 192);
    assert_eq!(offset_of!(mfxInfoMFX, FrameInfo), 32);
    assert_eq!(offset_of!(mfxEncodeCtrl, FrameType), 32);
    assert_eq!(offset_of!(mfxBitstream, Data), 40);
    assert_eq!(offset_of!(mfxBitstream, DataLength), 52);
    assert_eq!(offset_of!(mfxBitstream, FrameType), 62);
}

#[test]
fn session_initializers_match_the_intel_x64_call_layouts() {
    // MFXInit receives a pointer to the packed version union. MFXInitialize
    // receives the VPL 2.x parameter structure by value, including the
    // adapter selector after a pointer-sized extension array.
    assert_eq!(size_of::<mfxVersion>(), 4);
    assert_eq!(offset_of!(mfxVersion, Version), 0);
    assert_eq!(size_of::<mfxInitializationParam>(), 40);
    assert_eq!(std::mem::align_of::<mfxInitializationParam>(), 8);
    assert_eq!(offset_of!(mfxInitializationParam, AccelerationMode), 0);
    assert_eq!(offset_of!(mfxInitializationParam, NumExtParam), 10);
    assert_eq!(offset_of!(mfxInitializationParam, ExtParam), 16);
    assert_eq!(offset_of!(mfxInitializationParam, VendorImplID), 24);
}
