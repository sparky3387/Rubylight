---
name: check-nvenc
description: Review NVIDIA NVENC, CUDA, NVAPI, NGX and RTX code against headers and fake drivers.
---

# NVIDIA review

Author and independent reviewer each verify ABI and call order. Give the reviewer exact header paths. Report header/sample and fake-driver evidence separately from hardware assumptions. Never claim NVIDIA hardware testing. Fail visibly on unsupported formats, refused sessions or resource exhaustion. Never silently change encoders or downgrade chroma.

- Check `nvEncodeAPI.h` (SDK 13.0) and `dynlink_cuda.h` under `rust/windows/abi/include/` plus vendor samples. For RTX Video/TrueHDR inspect `rtx-video-sdk-1.1.0` after `rust\build.ps1 -Nvidia`. NVAPI headers are absent. Flag calls supported only by other hosts' code.
- Check every FFI signature, calling convention, struct layout, bitfield and version macro. Support API 11–13. AV1/D3D12 need 12.0 (driver 522.25+), block stats 12.1 (531.61+), split-frame 12.2.
- Inspect policy under `rust/core/media-policy/src/` and implementation under `rust/windows/graphics/src/`. Check registration, map/unmap, D3D12 fences, `nvEncSetIOCudaStreams` after initialization and teardown. Check D3D12 restrictions on weighted prediction, YUV444_10BIT and subframe readback, plus sticky D3D11 demotion after repeated D3D12 failure.
- Add fake-driver tests for each branch. Update parity and untested assumptions in [NVENC](../../../docs/nvenc.md#checking-nvidia-code).

Run `python3 tools/dev.py cargo -- nextest run --locked -p butterpollo-media-policy -E 'test(nvenc) | test(nvidia_)'`. On Windows include `-p butterpollo-win-graphics`. Run Clippy on the same packages with `--all-targets -- -D warnings` and `python3 tools/arch_check.py --check-stale`.
