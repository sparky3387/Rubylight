# Item 30: Native FFmpeg-Free Desktop Decoders (Windows & Linux) and Hot-Path Optimizations

Status: implemented and setting-gated (the desktop `native_decoders` setting, off by default; `NIGHTJAR_NATIVE_DECODER=1`/`=0` still overrides): Track A landed (`c2d8028aaf`); macOS VT-direct was already wired and gained HDR10+/DV extraction (its decode-side 4:4:4 code stays internally, but direct 4:4:4 pictures are refused in `direct_eligible` until a Metal presenter exists, with FFmpeg handling them); Phase 1 bitstream layer (`native_decode/`, cros-codecs H.264/HEVC/AV1 parsers + POC + 0-reorder DPB + HDR extraction); Phase 2 native Vulkan Video sessions (H.264/HEVC/AV1, shared SDL device pool, Linux in-place plane sampling presenter, 8/10-bit 4:2:0) behind the native-decoders switch (setting plus env override) with sticky FFmpeg fallback; Windows D3D12VA sessions (H.264/HEVC/AV1 at 8/10-bit: HEVC Main/Main10, AV1 Profile 0, via matched NV12/P010 presenter formats) + shared-handle presenter copy branch; Linux V4L2 session + dmabuf/EGL presenter rung; Linux native VA-API session (`native_decode/vaapi_decode.rs`, hand-FFI over dlopen'ed `libva.so.2`, no link-time libva/X11 dep) + pipeline rung after Vulkan (H.264/HEVC 8-bit NV12 only, HLG refused per AU, leases exported via the shared dmabuf sync+export helper).

## Hardware verification on 13 December 2026

Keep the native decoders opt-in and retain FFmpeg fallback. Run the hardware checks on additional adapters before removing it.

| Client | Evidence |
| --- | --- |
| Radeon 780M, D3D12 Video | Windows driver 32.0.32029.2010 passed first-picture readback for H.264, HEVC and AV1 in NV12 plus HEVC Main10 and AV1 Profile 0 in P010. Both planes of each presentation texture matched the decoded source byte for byte. The HEVC fixture also completed five passes of 24 pictures. These checks cover decode and copy. They exclude presentation at display refresh. |
| Radeon 780M, Vulkan Video | On 11 December the Windows laptop matched FFmpeg luma hashes for the H.264, HEVC and AV1 clips with validation enabled. |
| Intel NUC, VA-API | Both H.264 and HEVC passed one-minute headless streams with DMA-BUF export, EGL import and zero presentation drops. These runs exclude physical scanout. |

The initial Windows RX 7900 XT test crashed before the Vulkan fixes. Keep native GPU decode tests off that workstation. The fixes cover the session profile list on picture images, DPB format and usage, image-view usage, frame field flags, inactive setup bindings, a transient AV1 setup image for pictures without refreshed slots, and HEVC reference handling. The Radeon 780M results do not establish the crash cause on the RX 7900 XT. Windows NVIDIA and Intel adapters, Linux Vulkan Video and macOS require independent verification.

The D3D12 readback test must examine chroma separately. The single subresource copy in 7.8.8 copied only luma. On the 780M the NV12 presentation texture had an empty colour plane. Copying each plane by subresource index preserved both. The decode and copy queues wait on the previous signal whenever execution switches queues, keeping a single shared fence ordered.

## 1. Motivation & Audit Findings

Nightjar Desktop (`client/protocol/desktop-media`) currently links FFmpeg (`libavcodec`, `libavutil`) for **one job only**: video decoding and `AVFrame` metadata wrapping. Audio already decodes directly via `libopus` (`media/audio.rs`), MP4/DVR (`mp4.rs`) does not use `libavformat`, PyroWave bypasses FFmpeg (`stream/pyrowave_sdk/`), and macOS already has a standalone `VTDecompressionSession` bridge (`stream/macos_vt.rs` / `macos_vt.m`, awaiting `media::Frame` decoupling).

Keeping FFmpeg in the video decode hot path imposes five concrete costs across Windows and Linux:

1. **Per-frame Windows bridge & `AVFrame` overhead (`media/d3d11.rs`, `media/decoder_io.rs`, `media/frame.rs`):**
   - `DecodeBridge::acquire_slot` allocates a heap `Vec<(bool, u64)>` snapshot on every frame.
   - `DecodeBridge::export` allocates an `Arc<SlotLease>` on every frame, and `receive_picture` allocates `Box<ExportedMeta>` plus a heap `String` (`format_name`) and runs two `av_frame_get_side_data` DLL calls even on SDR frames where `nb_side_data == 0`.
   - Even after `DecodeBridge::export` releases FFmpeg's D3D11VA texture (`av_frame_unref`), `Frame` still holds an empty `NonNull<AVFrame>` from `FramePool` (acquiring `FramePool`'s mutex on receive, `reference()`, and drop) because `Frame` is not yet decoupled from `AVFrame`.
   - `DecodeBridge` performs a cross-device `CopySubresourceRegion` + monitored fence + `Flush()` on every frame to isolate decoder TDRs (`#154`) and avoid Intel `#112` concurrent array-slice binding.
2. **Linux Vulkan Video GPU copy & fragile FFmpeg ABI coupling (`vulkan_video/`):**
   - As measured in [`rust/PERFORMANCE.md`](../../rust/PERFORMANCE.md) (lines 761–778), FFmpeg's Vulkan Video frames are multi-planar (`G8_B8R8_2PLANE_420_UNORM`), so `vulkan_video::Planes::sample` skips them (sampling only per-surface mapped VA-API imports) and falls back to `Planes::copy` (`cmd_copy_image` + `SDL_FlushRenderer` + fence wait), yielding ~17–19 ms display p95 vs ~3 ms for mapped VA-API.
   - Sharing SDL's Vulkan device with FFmpeg requires hand-maintained ABI structs (`DeviceContext60` / `DeviceContext61`, `FramesContext`, `VkFrame`) that break across distro FFmpeg major upgrades (e.g. Arch FFmpeg 9 / `libavutil` 61).
   - `dmabuf::export` / `SurfaceImports::map` calls `vaSyncSurface()` synchronously on the CPU decoder thread instead of chaining DMA-BUF `sync_file` / Vulkan timeline semaphores on the GPU.
3. **Unwired native stubs from Item 21:**
   - Resolved since: `stream/macos_vt.rs` is wired end-to-end (direct `VTDecompressionSession` via `stream/pipeline/macos_vt_direct.rs`, presenting through `media::Picture::VtPixelBuffer` zero-copy); `stream/win_d3d12_decode.rs` and `stream/v4l2_m2m.rs` were pruned rather than wired.
4. **Distribution & build footprint:**
   - Windows ships ~21+ MB of FFmpeg DLLs (`avcodec-62.dll` 19.5 MB + `avutil-60.dll` 1.2 MB + transitive codec DLLs) and requires MSYS2 `clang` + `bindgen` at build time. Linux AppImage/Flatpak bundles FFmpeg `.so`s or fights distro `libavutil` ABI drift.
5. **Reference architecture (Punktfunk):**
   - Punktfunk (`pf-client-video`) eliminated FFmpeg from its Rust client completely using a shared stateless bitstream parser + DPB (`pf-bitstream`) feeding native hardware rungs: **Vulkan Video** (`pf-vkdecode`) + **DXVA / D3D11VA** (`pf-dxvadec`) on Windows, **Vulkan Video** -> **VA-API** (`pf-vaapi`) -> **V4L2** (`pf-v4l2dec`) on Linux, **VideoToolbox** on macOS, and lightweight software fallback (`openh264` + `rav1d`).
   - Why stateless hardware APIs over Windows Media Foundation (`IMFTransform`)? Vendor MFTs frequently introduce 1–3 frames of opaque internal buffering and unpredictable Reference Frame Invalidation (RFI) / long-term-reference handling, whereas stateless Vulkan Video / D3D11VA / D3D12VA / VA-API give deterministic 0-reorder low-latency output and explicit DPB/RFI control.

---

## 2. Protocol, Compatibility & Licensing Contract

- **Wire protocol:** Zero changes to `PROTOCOL_VERSION`, RTSP, control messages, `/serverinfo`, or Native API. Stock Moonlight and Rubylight interoperate unchanged.
- **No silent degradation:** Every native decoder rung logs its exact active path (`video path: ...`) and fails over visibly on unsupported profiles (e.g. HEVC RExt 4:4:4, Dolby Vision profile 5, missing driver extensions) with explicit env escape hatches (`NIGHTJAR_NATIVE_DECODER=0` while FFmpeg fallback remains compiled in during migration).
- **License compatibility (GPL-3.0-only):**
  - Permitted upstream crates (all GPL-3.0-compatible, credited in code comments, `NOTICE`, `rust/THIRD_PARTY.md`, and README — never in UI text or release notes):
    - `cros-codecs` (**BSD-3-Clause**, ChromeOS/crosvm): pure-Rust stateless H.264, H.265, and AV1 bitstream parsers + DPB management, built specifically to drive stateless hardware decoders (VA-API, V4L2, Vulkan Video, DXVA).
    - `rav1d` (**BSD-2-Clause**): Rust port of `dav1d` for AV1 software floor.
    - `openh264` (**BSD-2-Clause**): H.264 software floor (or keep optional FFmpeg feature flag only for HEVC software fallback until a GPL-compatible Rust/C HEVC floor is chosen).
    - `ash` (MIT/Apache-2.0, already in `desktop-media`), `windows` (MIT/Apache-2.0, already in `desktop-media`), `libloading` (ISC, already in `desktop-media`).
  - Avoid `rav1d-safe` (**AGPL-3.0-only** — incompatible with Rubylight's `GPL-3.0-only` unless relicensed).
- **Hardware honesty (`AGENTS.md`):**
  - Benchmark Windows native Vulkan Video and D3D11VA/D3D12VA paths on the Radeon 780M laptop using ABBA release builds. Defer native decoder checks on the RX 7900 XT until the crash investigation clears that workstation.
  - Linux native VA-API and Vulkan Video paths MUST be benchmarked on local Intel Iris Plus 655 (`ssh nuc`).
  - NVIDIA Windows/Linux, Intel Windows, Qualcomm ARM64, and Apple Silicon paths must be verified via unit/parser/header tests + CI only and never claimed locally hardware-benchmarked.

---

## 3. Two-Track Execution Plan

### Track A — Immediate Hot-Path Optimizations & `Frame` Decoupling (Lands Now)

Zero-risk wins that improve current Windows/Linux streaming latency and establish the FFmpeg-free `Frame` boundary:

1. **Decouple `media::Frame` from `NonNull<AVFrame>` (`media/frame.rs`, `media/decoder_io.rs`):**
   - Change `Frame::raw` from `NonNull<AVFrame>` to `Option<NonNull<AVFrame>>`.
   - On Windows `DecodeBridge::export`, snapshot metadata, immediately unref and return the `AVFrame` to `self.spare` (zero `FramePool` lock!), and emit a `Frame { raw: None, shared: Some(shared), exported: Some(meta), .. }`.
   - `Frame::reference()` and `Drop` on bridged/native frames perform **zero** `FramePool` mutex locks and **zero** `av_frame_alloc`/`av_frame_unref` FFI calls.
   - Any future native decoder (Vulkan Video, D3D11VA, D3D12VA, VA-API, VideoToolbox, V4L2) can construct `Frame` directly with `raw: None`.
2. **Zero-allocation Windows `DecodeBridge` hot path (`media/d3d11.rs`, `media/frame.rs`, `media/decoder_io.rs`):**
   - `DecodeBridge::acquire_slot`: replace per-frame heap `Vec` snapshot with fixed stack array `[(bool, u64); HARD_SLOT_CAP]`.
   - Replace per-frame `Arc<SlotLease>` heap allocation with an inline atomic lease counter (`SharedSlot::leases: AtomicU32`) and direct `SharedFrame { bridge: Arc<DecodeBridge>, slot: Arc<SharedSlot>, decode_value: u64 }` (`Clone` = atomic increment + refcount bumps, 0 allocations; last `Drop` runs reuse-fence flush and returns slot to pool).
   - Store `ExportedMeta` inline (`Option<ExportedMeta>`, removing `Box::new`) with `format_name: &'static str` (removing per-frame `String` allocation).
   - Fast-path `hdr10_plus_peak()` and `dolby_vision()`: check `raw.nb_side_data == 0` before calling `av_frame_get_side_data` across the DLL boundary (saves 2 FFI calls/frame on SDR and static-HDR streams).
3. **Release-build micro-benchmark coverage:**
   - Measure `DecodeBridge::export` + `Frame` receive/reference/drop throughput and bundled 1080p60 clip decode times on `HOMEPC` (RX 7900 XT) before/after.

### Track B — Phased Native FFmpeg-Free Decoder Stack (Punktfunk Architecture)

```text
                       Incoming Video Access Units (Annex-B / AV1 OBUs)
                                            │
                                            ▼
                     ┌─────────────────────────────────────────────┐
                     │   nightjar-bitstream (shared, pure Rust)    │
                     │  - H.264 / HEVC / AV1 header & slice parser │
                     │  - 0-reorder low-latency DPB + RFI tracker  │
                     │  - HDR10+ (ST 2094-40) & Dolby Vision RPU   │
                     │    SEI / OBU metadata extractor             │
                     └──────────────────────┬──────────────────────┘
                                            │
            ┌───────────────────────────────┼───────────────────────────────┐
            ▼                               ▼                               ▼
   [Shared Win + Linux]              [Windows Fallback]              [Linux Fallback]
   Native Vulkan Video               Native D3D11VA / D3D12VA        Native libva (VA-API)
   (VK_KHR_video_decode_queue)       (ID3D11VideoDecoder /           (libloading libva.so.2)
   - H.264, HEVC, AV1 (8/10-bit)      ID3D12VideoDecoder)            - Same DPB -> VA buffers
   - Timeline semaphore sync         - Intel, Win10, ARM64, 4:4:4    - DMA-BUF + sync_file ->
   - Direct plane-view sampling      - Dedicated decode device         Vulkan timeline sem
     (NO cmd_copy_image!)            - DXVA_PicParams_* from DPB       (NO CPU vaSyncSurface!)
   - Win32 NT-handle interop to                                      + Native V4L2 M2M (ARM)
     D3D11 (or Vulkan presenter)                                     + SW floor (rav1d/openh264)
```

#### Phase 1 — Shared Bitstream Parser, DPB & Dynamic HDR Metadata (`client/protocol/bitstream` or `desktop-media/src/native_decode/bitstream/`)
- Adopt or wrap `cros-codecs` (BSD-3-Clause) stateless parsers for H.264, H.265, and AV1, **plus** write a small (~300 LOC) pure-Rust SEI/OBU extractor for:
  - **HDR10+ (`ITU-T T.35` user data registered SEI / AV1 metadata OBU `METADATA_TYPE_ITUT_T35`, `0x003C` / `0x0001`):** extracts `maxscl` directly -> `Option<f32>` nits without `AV_FRAME_DATA_DYNAMIC_HDR_PLUS`.
  - **Dolby Vision RPU (HEVC NAL type 62 `UNSPEC62` / AV1 `ITU-T T.35` `0x003B`):** extracts `vdr_rpu_profile`, `bl_video_full_range_flag`, L1 `max_pq`, and `source_max_pq` -> `DolbyVision` without `AV_FRAME_DATA_DOVI_METADATA`.
- Enforce **strict low-latency DPB rules** for game streaming:
  - Zero B-frame reorder queue (`output immediately on decode`).
  - Explicit Long-Term Reference (LTR) / RFI invalidation tracking matching Rubylight/Moonlight `rfi` frames (tested against Rubylight's existing 64-frame omission test vectors in H.264, HEVC, and AV1!).
- Gate behind a unified `NativeVideoDecoder` trait returning `media::Frame` (`raw: None`).

#### Phase 2 — Native Vulkan Video Decoder (`VK_KHR_video_decode_queue`, Shared Across Windows & Linux!)
- **Why Vulkan Video first?** One single Rust implementation using `ash` (already linked!) covers **AMD RDNA2/3/4, NVIDIA Turing+, and Intel Arc/Gen12+** on **BOTH Windows and Linux** — zero FFmpeg, zero `libavutil` ABI struct drift (`DeviceContext60`/`DeviceContext61` deleted!).
- **Fixes the Linux 17 ms Vulkan Video display p95 bottleneck:**
  - Creates DPB / output images with `VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT | VK_IMAGE_CREATE_EXTENDED_USAGE_BIT` and `VK_IMAGE_USAGE_VIDEO_DECODE_DST_KHR | VK_IMAGE_USAGE_SAMPLED_BIT` (when driver supports `VK_VIDEO_DECODE_CAPABILITY_DPB_AND_OUTPUT_COINCIDE_BIT_KHR` / distinct output with `SAMPLED_BIT`).
  - Samples plane 0 (`VK_IMAGE_ASPECT_PLANE_0_BIT`, `R8`/`R16`) and plane 1 (`VK_IMAGE_ASPECT_PLANE_1_BIT`, `R8G8`/`R16G16`) **directly in place** using a single timeline semaphore wait from decode queue -> graphics queue — **eliminating `Planes::copy`'s full-frame `cmd_copy_image` and `SDL_FlushRenderer` stall!**
- **Windows interop:**
  - Option 1 (lowest latency on D3D11 presenter): allocate distinct decode output images with `VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT` (`VK_KHR_external_memory_win32`) and sync with `VK_KHR_external_semaphore_win32` (`ID3D11Fence`) directly into `stream/direct.rs` — **zero cross-device copy on `DecodeBridge`!**
  - Option 2 (unified presenter): allow SDL3 GPU Vulkan renderer on Windows when Vulkan Video is active.
- **Codec rollout order inside Phase 2:**
  1. H.264 (simplest `StdVideoDecodeH264PictureInfo` + SPS/PPS session parameters) — verify pixel-exact output against `H264_CLIP` on the Radeon 780M (Windows) + NUC (`ANV_DEBUG=video-decode`, Linux).
  2. HEVC 8-bit + Main10 HDR (`StdVideoDecodeH265PictureInfo`) — verify against `HEVC_CLIP` + 10-bit PQ fixture.
  3. AV1 Main 8-bit + 10-bit (`StdVideoDecodeAV1PictureInfo`) — verify against `AV1_CLIP` on the Radeon 780M.

#### Phase 3 — Native Windows Fallback (`ID3D11VideoDecoder` / `ID3D12VideoDecoder`)
- Reuses the **exact same** Phase 1 `nightjar-bitstream` parser + DPB to populate:
  - `DXVA_PicParams_H264` / `DXVA_PicParams_HEVC` / `DXVA_PicParams_AV1` + slice/tile buffers -> `ID3D11VideoContext::SubmitDecoderBuffers` (or `ID3D12VideoDecodeCommandList::DecodeFrame`, completing `win_d3d12_decode.rs` cleanly!).
- Covers older Windows 10/11 GPUs without Vulkan Video, Intel iGPUs, Qualcomm Snapdragon X ARM64 (Adreno), and native 4:4:4 (`AYUV`/`Y410`/`Y416`) when Vulkan Video lacks 4:4:4 profile support.

#### Phase 4 — Native Linux Fallback (`libva` VA-API + `V4L2 M2M`) & FFmpeg Removal
- **Native VA-API (`libloading` `libva.so.2`, already loaded in `dmabuf/linux.rs`):**
  - Reuses Phase 1 `nightjar-bitstream` parser + DPB -> `VAPictureParameterBuffer*` / `VASliceParameterBuffer*` -> `vaBeginPicture`/`vaRenderPicture`/`vaEndPicture`.
  - **Key Linux win over FFmpeg VA-API:** Replace CPU-blocking `vaSyncSurface()` with `DMA_BUF_IOCTL_EXPORT_SYNC_FILE` -> `vkImportSemaphoreFdKHR` (async GPU-to-GPU sync between VA-API decode and Vulkan/Wayland scanout, with safe fallback to `vaSyncSurface` on kernels `< 5.20` or drivers lacking implicit fence export).
  - **Landed (NV12 subset):** `native_decode/vaapi_decode.rs` + `stream/pipeline/vaapi_direct.rs` as the pipeline rung after Vulkan Video, before the FFmpeg ladder — same native-decoders switch, sticky fallback, lazy open on the first AU, surface-pool leases exported through the existing dmabuf importer (`upload_vaapi`). H.264 + HEVC 8-bit 4:2:0 only; AV1, 10-bit, interlaced/separate-colour and HEVC tile-entry-point streams refuse visibly, and HLG refuses per access unit. The fence-export win above is *not* in this wave (sync+export is the `vaSyncSurface` path). The Intel NUC completed headless H.264 and HEVC streams through EGL import. Physical scanout remains unverified.
- **macOS VideoToolbox is already wired** (`stream/macos_vt.rs` + `stream/pipeline/macos_vt_direct.rs` emit `media::Picture::VtPixelBuffer` directly, no `media::Frame`). **The Linux V4L2 rung has landed** as `stream/pipeline/v4l2_direct.rs` (decode session in `native_decode/v4l2_decode.rs`), replacing the pruned `stream/v4l2_m2m.rs`; it is setting-gated behind the same native-decoders switch (the `native_decoders` setting, off by default, with `NIGHTJAR_NATIVE_DECODER` as override) with sticky FFmpeg fallback on refusal. V4L2 remains unverified on hardware. See the table above for the Windows and Linux paths checked so far.
- **Software floor & FFmpeg retirement:**
  - Wire `rav1d` (AV1) + `openh264` (H.264) for headless/VM/CI fallback, then move FFmpeg behind an opt-in Cargo feature (`--features ffmpeg-fallback`, default OFF once H.264/HEVC/AV1 pass full hardware + soak matrices), eliminating `avcodec`/`avutil` DLL/SO bundling and `bindgen` from default Nightjar Desktop builds!

---

## 4. Risks & Mitigations

| Risk | Mitigation |
| --- | --- |
| **RFI / packet-loss DPB divergence** (black frames or artifacts after loss) | Run Rubylight's existing 64-frame omission fixtures (H.264, HEVC, AV1 with LTR recovery) comparing native decoder output frame-by-frame against FFmpeg before enabling by default. |
| **Driver quirks in Vulkan Video** (older AMD/Intel/NVIDIA drivers, DPB coincide vs distinct output flags, Win32 external memory support) | Probe `VkVideoCapabilitiesKHR` + `VkVideoDecodeCapabilitiesKHR` strictly at open; fall back visibly to D3D11VA (Win) or VA-API (Linux) on first init or decode refusal (`D3d12FallbackLatch` pattern). |
| **Dolby Vision / HDR10+ dynamic metadata parity** | Add byte-level unit tests comparing native SEI/OBU peak extraction against FFmpeg `AVDynamicHDRPlus` / `AVDOVIMetadata` on real fixtures. |
| **HEVC 4:4:4 RExt & software HEVC fallback** | Keep FFmpeg behind a feature flag (`ffmpeg-fallback`) during Phases 1–3 so edge profiles (HEVC SW, rare 4:4:4 drivers) never regress until native parity is proven. |

---

## 5. Verification Plan

1. **Track A (Immediate):**
   - `cargo test --manifest-path client/protocol/Cargo.toml -p nightjar-desktop-media --locked` (D3D11 bridge, frame pool, direct pass, latency bench, win/linux perf state machines).
   - Release-build micro-benchmark on `HOMEPC` (RX 7900 XT): `DecodeBridge::export` + `Frame` clone/drop + bundled 1080p60 clip decode times (`H264_CLIP`, `HEVC_CLIP`, `AV1_CLIP`).
   - `python tools/arch_check.py`, `python tools/code_map.py check`, `cargo clippy --manifest-path client/protocol/Cargo.toml -p nightjar-desktop-media --all-targets -- -D warnings`.
2. **Track B (Per Phase):**
   - Phase 1: Cross-platform bitstream/DPB/SEI unit tests on `H264_CLIP`, `HEVC_CLIP`, `AV1_CLIP` + Rubylight LTR loss vectors.
   - Phase 2 — Run Vulkan Video hash and PSNR checks and ABBA release-build latency measurements on the Radeon 780M and supported Linux hardware.
   - Phases 3–4 — Record ABBA runs in `rust/PERFORMANCE.md` for D3D11VA/D3D12VA on the 780M and VA-API on `nuc`.
