# Intel Quick Sync

[Rubylight docs](README.md) › [Hardware matrix](hardware-matrix.md)

The host probes each codec on the selected Intel GPU. See the [hardware matrix](hardware-matrix.md) for validation status.

## Choose a GPU

Install the Intel graphics driver and select **Automatic** on an Intel-only PC. On a PC with AMD or NVIDIA graphics as well, Automatic keeps the existing AMD or NVIDIA preference. To use Intel explicitly, select the Intel adapter under **Graphics card** and **Intel Quick Sync** under **Encoder**. In a configuration file the encoder name is `qsv`. Imported profiles may also use `quicksync`.

A named encoder must match the GPU. Windows Graphics Capture can help when the display is connected to another GPU. Desktop Duplication needs the GPU that drives the requested display. The selected encoder must open successfully for the stream to start.

## Codec availability

Setup accepts Intel graphics. The host checks individual codec modes on the selected GPU. Start with H.264 in SDR, then test HEVC or AV1 as available. Quick Sync currently uses 4:2:0. For HDR, use PQ or HLG on a supported 10-bit codec. Quick Sync cannot add Dolby Vision metadata. A display's HDR support or a client's ability to decode a codec says nothing about whether the host can encode it.

The [Intel runtime matrix](https://github.com/intel/libvpl#hardware-support) lists the older Intel Media SDK GPU runtime and its newer VPL counterpart. [Intel's dispatcher guide](https://github.com/intel/libvpl/blob/main/doc/spec/source/programming_guide/VPL_prg_session.rst) describes Windows driver-store discovery. Rubylight checks the selected adapter’s [driver-published runtime locations](https://github.com/intel/libvpl/blob/main/libvpl/src/windows/mfx_driver_store_loader.cpp) and installed driver package before System32. It uses the [DXGI adapter index](https://github.com/intel/libvpl/blob/main/libvpl/src/mfx_dispatcher_vpl_lowlatency.cpp) and binds the session to the capture device. A missing file in System32 alone cannot establish that Quick Sync is unavailable. If a probe fails, check the selected adapter and update the Intel driver. Use the driver or application installer for runtime files.

The current implementation uses hardware encoding with system-memory input. It converts frames to NV12 or P010 on the GPU, then copies the active picture into aligned input surfaces. It requires a complete output frame per submission. Drivers that require buffered input, return partial acceleration or change the requested format fail the probe. The driver must confirm a requested keyframe before Rubylight can use it to start or recover a stream. Rubylight checks the applied bitrate, frame rate, reference limit and low-delay settings. If a bitrate reset is unavailable or changes the stream format, Rubylight reopens the encoder on the same GPU and verifies the settings again.

## Verify the Windows encoder

Use an idle test PC and a release build. The synthetic performance probe does not need a capture of the user's desktop. For hybrid hardware pass `--config` with the path to a profile that selects the Intel adapter.

```powershell
.\butterpollo-performance.exe --encoder qsv --codec h264 --width 1280 --height 720 --fps 60 --seconds 3 --synthetic 8 --paced --idr-interval 60
```

Check the output for `encoder` equal to `qsv`, the Intel adapter name, completed frames, bytes and recovery keyframes. Repeat with `--codec hevc` and `--codec av1` for advertised modes. Record any driver refusal. With an AMD or NVIDIA adapter explicitly selected, the same `--encoder qsv` request must fail.

Follow with a real client on an isolated host. Check the first picture, color, bitrate changes, recovery after packet loss, disconnect and reconnect. Record the Windows build, graphics driver, GPU and codec for each test in the [hardware matrix](hardware-matrix.md). Throughput from synthetic frames does not measure end-to-end delay.
