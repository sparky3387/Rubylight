//! NVENC session configuration: codec profiles, native 4:4:4 capability checks,
//! rate control and VBV sizing, split-frame encoding, subframe readback, and CUDA IO streams.
//!
//! Frame budget guard, VBR rate control, fixed split-encode strips, codec check and spatial AQ
//! follow Foundation Sunshine (AlkaidLab/foundation-sunshine, GPL-3.0, src/nvenc/).
//! Native YUV 4:4:4 capability checks follow LizardByte Sunshine (LizardByte/Sunshine, GPL-3.0,
//! commit ec2676b60bb8220a1807fc761bc2157e5e6dba63, src/nvenc/nvenc_base.cpp).

use super::*;

impl Session {
    pub(super) fn configure(&mut self, tuning: &Tuning) -> Result<()> {
        let _guard = self.guard()?;
        self.stream.validate()?;
        self.check_codec()?;
        let max_width = self.cap(_NV_ENC_CAPS_NV_ENC_CAPS_WIDTH_MAX)?.max(0) as u32;
        let max_height = self.cap(_NV_ENC_CAPS_NV_ENC_CAPS_HEIGHT_MAX)?.max(0) as u32;
        if self.stream.width > max_width || self.stream.height > max_height {
            return Err(crate::encoder::SizeTooLarge {
                encoder: "NVENC",
                width: self.stream.width,
                height: self.stream.height,
                max: Some((max_width, max_height)),
            }
            .into());
        }
        if self.stream.ten_bit()
            && (!self.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_10BIT_ENCODE)
                || (self.stream.codec == 0 && !self.api.modern_depth()))
        {
            bail!("this NVENC driver/codec cannot encode 10-bit input");
        }
        // YUV 4:4:4 capability check ported from LizardByte Sunshine
        // src/nvenc/nvenc_base.cpp `validate_encoder_capabilities`
        // (ec2676b60bb8220a1807fc761bc2157e5e6dba63), GPL-3.0: the GPU's
        // answer for this codec decides, beside the 10-bit check above for a
        // 10-bit stream.
        if self.stream.yuv444 {
            refuse_native_444(&self.stream)?;
            if self.d3d12.is_some() && !supports_compute(&self.stream) {
                bail!("NVENC on D3D12 does not support 10-bit 4:4:4; use D3D11 with CUDA");
            }
            if !self.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_YUV444_ENCODE) {
                bail!(
                    "this NVIDIA GPU's NVENC reports no {} 4:4:4 encoding (NV_ENC_CAPS_SUPPORT_YUV444_ENCODE is 0). Turn off YUV 4:4:4 on the device to stream 4:2:0",
                    codec_name(self.stream.codec)
                );
            }
        }
        // Slice delivery reads a frame while it encodes. The driver writes
        // each slice as it finishes only in synchronous mode, polled without
        // waiting; every other stream keeps completion events.
        self.slice_blocks = tuning.slice_blocks;
        let split_plan = recovery_tuning::resolve_split_and_subframe(self, tuning);
        let engines = split_plan.engines;
        let split = split_plan.split;
        let split_reason = split_plan.split_reason;
        self.subframe = split_plan.subframe;
        self.subframe_slices = split_plan.subframe_slices;
        self.slice_offsets = if self.subframe {
            vec![0; (self.stream.width.div_ceil(16) * self.stream.height.div_ceil(16)) as usize]
        } else {
            Vec::new()
        };
        let split_context = split_plan.split_context;
        // A D3D12 session completes through its output fence.
        let asynchronous = !self.subframe
            && self.d3d12.is_none()
            && self.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_ASYNC_ENCODE_SUPPORT)
            && self.functions.nvEncRegisterAsyncEvent.is_some()
            && self.functions.nvEncUnregisterAsyncEvent.is_some();
        self.retained = if self.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_MULTIPLE_REF_FRAMES) {
            if self.stream.references > 0 {
                self.stream.references
            } else if self.stream.codec == 2 {
                8
            } else {
                5
            }
        } else {
            1
        };
        self.references.set_capacity(self.retained);
        self.surfaces_444.configure(&self.stream);
        self.invalidation = self.retained > 1
            && self.functions.nvEncInvalidateRefFrames.is_some()
            && self.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION);
        self.dynamic_bitrate = self.functions.nvEncReconfigureEncoder.is_some()
            && self.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_DYN_BITRATE_CHANGE);
        let mut preset = NV_ENC_PRESET_CONFIG {
            version: self.api.preset(),
            presetCfg: NV_ENC_CONFIG {
                version: self.api.config(),
                ..Default::default()
            },
            ..Default::default()
        };
        let budget = butterpollo_media_policy::nvenc::frame_budget(
            tuning.preset,
            (self.stream.width, self.stream.height),
            f64::from(self.stream.fps_millihz()) / 1000.,
            |preset| split_context.engages(preset),
            engines,
            tuning.frame_budget_guard,
        );
        if budget.effective < budget.configured {
            tracing::warn!(
                configured = budget.configured,
                effective = budget.effective,
                budget_ms = budget.budget_ms,
                configured_ms = budget.configured_ms,
                engines = budget.engines,
                split = budget.split,
                split_reason,
                over_at_floor = budget.over_at_floor,
                "NVENC frame budget guard lowered the preset so encoding keeps up with the frame rate. Lower the resolution or frame rate to allow a slower preset"
            );
        }
        self.budget = Some(budget);
        let guid = codec_guid(self.stream.codec)?;
        let preset_guid = preset_guid(budget.effective);
        let result = if let Some(get) = self.functions.nvEncGetEncodePresetConfigEx {
            // SAFETY: `get` is the driver's own preset entry, `self.raw` is the open session and
            // `preset` is versioned.
            unsafe {
                get(
                    self.raw,
                    guid,
                    preset_guid,
                    rate_control::ULTRA_LOW_LATENCY_TUNING,
                    &mut preset,
                )
            }
        } else {
            _NVENCSTATUS_NV_ENC_ERR_UNIMPLEMENTED
        };
        if result != SUCCESS {
            if let Some(get) = self.functions.nvEncGetEncodePresetConfig {
                tracing::warn!(
                    code = result,
                    "NVENC low-latency preset query failed; using a compatible preset with explicit low-latency settings. Update the NVIDIA driver if frame times worsen"
                );
                preset = NV_ENC_PRESET_CONFIG {
                    version: self.api.preset(),
                    presetCfg: NV_ENC_CONFIG {
                        version: self.api.config(),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                self.check(
                    // SAFETY: `get` is the driver's legacy preset entry for the open session and
                    // `preset` is versioned.
                    unsafe { get(self.raw, guid, preset_guid, &mut preset) },
                    "query compatible preset",
                )?;
            } else {
                self.check(result, "query low latency preset")?;
            }
        }
        *self.config = preset.presetCfg;
        self.config.version = self.api.config();
        let applied_rc = rate_control::configure_rate_control(self, tuning, budget);
        // Filler is a CBR option (nvEncodeAPI.h, enableFillerDataInsertion).
        // Padding VBR would defeat its bandwidth savings on simple frames.
        let filler = u32::from(tuning.filler && applied_rc.rate_control == RateControl::Cbr);
        let intra_refresh = recovery_tuning::resolve_intra_refresh(self);
        let ten = self.stream.ten_bit();
        let depth = if ten { 10 } else { 8 };
        let chroma = if self.stream.yuv444 { 3 } else { 1 };
        let metadata = self.stream.hdr && !self.stream.hlg() && self.api >= ApiVersion(13, 0);
        let cabac = !tuning.cavlc && self.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_SUPPORT_CABAC);
        let slice_mode = self.subframe || tuning.slice_mode(self.stream.slices, self.api, split);
        let slices = if self.subframe {
            self.subframe_slices
        } else {
            self.stream.slices.max(1)
        };
        if self.stream.hdr && !self.stream.hlg() && !metadata {
            tracing::warn!(
                "NVENC driver API cannot embed HDR mastering metadata; only control-channel metadata is available. Update the NVIDIA driver if HDR tone mapping is wrong"
            );
        }
        if self.stream.codec == 0 && !tuning.cavlc && !cabac {
            tracing::warn!(
                "NVENC CABAC unavailable; using CAVLC with lower compression efficiency. Update the NVIDIA driver or select HEVC or AV1"
            );
        }
        match self.stream.codec {
            0 => {
                self.config.profileGUID = if self.stream.yuv444 {
                    NV_ENC_H264_PROFILE_HIGH_444_GUID
                } else if ten {
                    NV_ENC_H264_PROFILE_HIGH_10_GUID
                } else {
                    NV_ENC_H264_PROFILE_HIGH_GUID
                };
                // SAFETY: The preset was queried for the H.264 GUID, so this union member is
                // active; it holds only integers and raw pointers.
                let codec = unsafe { &mut self.config.encodeCodecConfig.h264Config };
                codec.set_repeatSPSPPS(1);
                codec.idrPeriod = u32::MAX;
                if slice_mode {
                    codec.sliceMode = 3;
                    codec.sliceModeData = slices;
                }
                codec.chromaFormatIDC = chroma;
                codec.set_enableFillerDataInsertion(filler);
                codec.entropyCodingMode = if cabac {
                    _NV_ENC_H264_ENTROPY_CODING_MODE_NV_ENC_H264_ENTROPY_CODING_MODE_CABAC
                } else {
                    _NV_ENC_H264_ENTROPY_CODING_MODE_NV_ENC_H264_ENTROPY_CODING_MODE_CAVLC
                };
                codec.maxNumRefFrames = self.retained;
                codec.numRefL0 = 1;
                if self.api.modern_depth() {
                    codec.inputBitDepth = depth;
                    codec.outputBitDepth = depth;
                }
                codec.h264VUIParameters = vui(&self.stream);
                recovery_tuning::apply_h264_intra_refresh(codec, intra_refresh);
            }
            1 => {
                self.config.profileGUID = if self.stream.yuv444 {
                    NV_ENC_HEVC_PROFILE_FREXT_GUID
                } else if ten {
                    NV_ENC_HEVC_PROFILE_MAIN10_GUID
                } else {
                    NV_ENC_HEVC_PROFILE_MAIN_GUID
                };
                // SAFETY: The preset was queried for the HEVC GUID, so this union member is active;
                // it holds only integers and raw pointers.
                let codec = unsafe { &mut self.config.encodeCodecConfig.hevcConfig };
                codec.set_repeatSPSPPS(1);
                codec.idrPeriod = u32::MAX;
                if slice_mode {
                    codec.sliceMode = 3;
                    codec.sliceModeData = slices;
                }
                codec.set_chromaFormatIDC(chroma);
                codec.set_enableFillerDataInsertion(filler);
                codec.maxNumRefFramesInDPB = self.retained;
                codec.numRefL0 = 1;
                if self.api.modern_depth() {
                    codec.inputBitDepth = depth;
                    codec.outputBitDepth = depth;
                } else if ten {
                    codec.set_reserved3(2);
                }
                codec.hevcVUIParameters = vui(&self.stream);
                recovery_tuning::apply_hevc_intra_refresh(codec, intra_refresh);
                if self.api >= ApiVersion(13, 0) {
                    codec.set_outputMasteringDisplay(u32::from(metadata));
                    codec.set_outputMaxCll(u32::from(metadata));
                }
            }
            2 => {
                self.config.profileGUID = NV_ENC_AV1_PROFILE_MAIN_GUID;
                // SAFETY: The preset was queried for the AV1 GUID, so this union member is active;
                // it holds only integers and raw pointers.
                let codec = unsafe { &mut self.config.encodeCodecConfig.av1Config };
                codec.set_repeatSeqHdr(1);
                codec.idrPeriod = u32::MAX;
                codec.set_chromaFormatIDC(chroma);
                codec.set_enableBitstreamPadding(filler);
                codec.maxNumRefFramesInDPB = self.retained;
                codec.numFwdRefs = 1;
                if self.api.modern_depth() {
                    let av1_8_to_10 = butterpollo_media_policy::nvenc::av1_hw_8_to_10_input(
                        self.stream.codec,
                        self.api,
                        self.stream.sdr_10bit,
                        self.stream.hdr,
                        self.stream.yuv444,
                        self.chroma_packing,
                    );
                    codec.inputBitDepth = if av1_8_to_10 { 8 } else { depth };
                    codec.outputBitDepth = depth;
                } else if ten {
                    codec.set_enableTemporalSVC(1);
                    codec.set_reserved4(1);
                }
                let (primaries, transfer, matrix) = colors(&self.stream);
                codec.colorPrimaries = primaries;
                codec.transferCharacteristics = transfer;
                codec.matrixCoefficients = matrix;
                codec.colorRange = u32::from(self.stream.full_range());
                codec.chromaSamplePosition = u32::from(!self.stream.yuv444);
                if self.stream.slices > 1 {
                    let power = (self.stream.slices as f64).log2();
                    codec.numTileRows = 1 << (power / 2.).ceil() as u32;
                    codec.numTileColumns = 1 << (power / 2.).floor() as u32;
                }
                if self.api >= ApiVersion(13, 0) {
                    codec.set_outputMasteringDisplay(u32::from(metadata));
                    codec.set_outputMaxCll(u32::from(metadata));
                }
            }
            _ => unreachable!(),
        }
        *self.initialize = NV_ENC_INITIALIZE_PARAMS {
            version: self.api.initialize(),
            encodeGUID: guid,
            presetGUID: preset_guid,
            encodeWidth: self.stream.width,
            encodeHeight: self.stream.height,
            // NVIDIA's sample sets both maximums to the encode extent
            // (`Samples/NvCodec/NvEncoder/NvEncoder.cpp`, `CreateDefaultEncoderParams`);
            // the D3D12 interface refuses H.264 with `NV_ENC_ERR_INVALID_PARAM` when they
            // are 0 (Rubylight #190).
            maxEncodeWidth: self.stream.width,
            maxEncodeHeight: self.stream.height,
            darWidth: self.stream.width,
            darHeight: self.stream.height,
            frameRateNum: self.stream.fps_millihz(),
            frameRateDen: 1000,
            enableEncodeAsync: u32::from(asynchronous),
            enablePTD: 1,
            tuningInfo: rate_control::ULTRA_LOW_LATENCY_TUNING,
            encodeConfig: self.config.as_mut(),
            ..Default::default()
        };
        // The D3D12 interface has no weighted prediction (`nvEncodeAPI.h`).
        if tuning.weighted_prediction && self.d3d12.is_some() {
            tracing::warn!(
                "nvenc_weighted_prediction is on, but NVENC on the D3D12 conversion cannot use it; encoding without it"
            );
        }
        if self.d3d12.is_some() {
            // Read only by the D3D12 interface.
            self.initialize.bufferFormat = self.input_buffer_format();
        }
        recovery_tuning::apply_split_and_subframe(
            self.api,
            self.stream.codec,
            &split_plan,
            self.initialize.as_mut(),
        )?;
        if tuning.qp_map {
            self.config.rcParams.qpMapMode = _NV_ENC_QP_MAP_MODE_NV_ENC_QP_MAP_DELTA;
            self.qp_map = true;
        }
        // Per-block QP for `encoder_focus_verify` and the focus probe.
        self.block_stats = tuning.block_stats
            && self.api.block_stats()
            && self.optional_cap(_NV_ENC_CAPS_NV_ENC_CAPS_OUTPUT_BLOCK_STATS);
        if self.block_stats {
            self.initialize.set_enableOutputStats(1);
            self.initialize.outputStatsLevel =
                _NV_ENC_OUTPUT_STATS_LEVEL_NV_ENC_OUTPUT_STATS_BLOCK_LEVEL;
        }
        // SAFETY: `validate` checked nvEncInitializeEncoder; `initialize` and the config it points
        // to are boxed in `self`, so both addresses stay valid for the session.
        let status = unsafe {
            (self.functions.nvEncInitializeEncoder.unwrap())(self.raw, self.initialize.as_mut())
        };
        self.check(status, "initialize encoder")?;
        self.initialized = true;
        if let (Some(cuda), Some(set_streams)) = (&self.cuda, self.functions.nvEncSetIOCudaStreams)
            && let Some(stream_ptr) = cuda.stream_ptr()
        {
            // SAFETY: `self.raw` is initialized, `stream_ptr` points to the live `CUstream` in
            // `Rc<cuda::Context>` (`NV_ENC_CUSTREAM_PTR` = `CUstream*`, nvEncodeAPI.h:116,3532),
            // and `self.cuda` drops only after `nvEncDestroyEncoder`.
            let status = unsafe { set_streams(self.raw, stream_ptr, stream_ptr) };
            match self.check(status, "set IO CUDA streams") {
                Ok(()) => cuda.mark_stream_bound(),
                Err(error) => tracing::warn!(
                    %error,
                    "NVENC refused non-blocking CUDA IO stream; falling back to default stream"
                ),
            }
        }
        tracing::info!(
            api_major = self.api.0,
            api_minor = self.api.1,
            preset = budget.effective,
            rate_control = ?applied_rc.rate_control,
            multipass = applied_rc.multipass,
            temporal_aq = applied_rc.temporal_aq,
            vbv_ceiling = applied_rc.vbv_ceiling,
            d3d12_max_in_flight = self.d3d12_max_in_flight(),
            engines,
            configured_split = tuning.split,
            split,
            split_reason,
            split_effective = budget.split,
            asynchronous,
            d3d12 = self.d3d12.is_some(),
            subframe_slices = self.subframe_slices,
            references = self.retained,
            rfi = self.invalidation,
            width = self.stream.width,
            height = self.stream.height,
            ten_bit = ten,
            yuv444 = self.stream.yuv444,
            "Rust native NVENC initialized"
        );
        Ok(())
    }
}
