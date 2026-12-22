# Nightjar release notes

Full GitHub release notes for Nightjar across Android, Android TV, Windows, Linux, SteamOS, macOS, iOS/iPadOS, Apple TV, and LG webOS.

When `release.yml` publishes a tag `vX.Y.Z`, `scripts/extract_release_notes.py` uses the matching `## New in X.Y.Z` section from this file as the GitHub release body (falling back to the 500-character Google Play changelog in `fastlane/metadata/android/en-US/changelogs/<versionCode>.txt` only when no matching section is filled in here).

- Keep pending notes in `notes.d/<topic>.md` on feature branches rather than editing this file directly.
- Structure each `## New in X.Y.Z` section into three tiers: a 1–2 sentence upgrade summary, `## What's new` / `## Fixes` (with contributor credits `Thanks to **Name** (@login, #N).` above the fold), and `<details><summary>Under the hood</summary>`.
- Use full GitHub URLs (`https://github.com/RamazanKara/Rubylight/issues/N`) whenever referencing an issue or PR in the Rubylight host repository.

## New in 8.0.1

**Nightjar 8.0.1 delivers a major upgrade for MediaTek Android TVs, fixes Desktop 5.1/7.1 surround sound downmixing, adds a unified lowest-latency release method selector with Follow PC frame timing, unlocks 256-button virtual controller presets with History & Undo, adds Apple Silicon macOS Game Mode and wakeup fixes, polishes Desktop overlays & Steam Deck controls, and includes a webOS 4.4 legacy testing build in CI!**

### What's new

- **MediaTek Android TV decoder defaults, direct full-range SDR & unified lowest-latency release method (Android):** MediaTek TV decoders now configure cleanly with Android low-latency mode and real-time priority out of the box, wait past MediaTek's initial pre-VUI output format so full-range SDR streams stay on direct output when supported, and add **MediaTek decoder tuning** (Auto, Boost, Off), a unified **Lowest-latency release method** selector (**Standard**, **Follow PC frame timing**, **Fast V-Sync**, **Immediate**) with inline eligibility notes, and **Retry decoder low-latency keys** under **Settings → Advanced → Compatibility**.
- **256 custom on-screen buttons & safer preset editing (Android, #400, #401, #402):** Touch layouts now unlock up to 256 custom buttons and support direct preset overwrite, 5-version History restore, and Undo right after deleting a preset.
- **Individual Nintendo Joy-Con (L/R) vertical mode (Desktop, [Rubylight#325](https://github.com/RamazanKara/Rubylight/issues/325)):** Single Joy-Cons now stream in upright vertical orientation with unrotated stick, shoulder, SL/SR, and gyro/accelerometer axes paired with dedicated Joy-Con (L) and (R) host profiles.
- **Remembered expanded settings & surfaced overrides (Android & Desktop, #422):** Desktop now remembers expanded "More settings" sections across restarts just like Android, and any customized or per-PC/game/profile overridden setting automatically stays visible even when a "More settings" fold is closed.
- **Host-guided on-screen keyboard panning (Android, [Rubylight#308](https://github.com/RamazanKara/Rubylight/issues/308)):** When streaming from a Rubylight 8.0.1 host, Android automatically pans to the focused text field so auto-focused inputs stay clearly above the keyboard.
- **LG webOS 4.4 legacy playback in CI testing builds (webOS, #394, #426):** Adds automatic fallback to legacy NDL v1 video (H.264 up to 1080p60) and stereo SDL audio with bundled libopus, published for now as an optional glibc 2.24 CI testing artifact (`webos44-release`) rather than a standard release asset. Thanks to **harleybong** (@harleybong, #394). Thanks to **harleybong** (@harleybong, #426).

Thanks to **Karan Misra** (@kidoman, https://github.com/RamazanKara/Rubylight/pull/304).

### Fixes

#### Android & Android TV
- **Calmer Keep Wi-Fi awake packet cadence:** Sends fewer return packets during quiet scenes to avoid recurring Wi-Fi batching behavior.
- **Adaptive audio buffering across short network gaps:** Android audio adapts to repeated short network interruptions without raising starting delay or extending gaps while the reserve refills.
- **Immediate touch delivery beside on-screen controls:** Android requests unbuffered touch dispatch beside on-screen controls and sends pointer moves before collecting timing diagnostics.
- **Cleaner Android TV PCs screen & covers:** Shows the full cover art of running apps, keeps remote button hints clear of the selected PC card, keeps covers visible with large text and update notices, and trims the default TV wallpaper raster size.
- **Clearer decoder, compositor, and color diagnostics:** Stream Doctor and recent stream logs explain exactly why vendor low-latency keys were skipped, report SDR and HDR color-aspect mismatches cleanly while ignoring unspecified values, keep measuring post-lock TV compositor judder after callback recovery, and only announce a full-range Vulkan switch after Vulkan creation succeeds.

#### Desktop & SteamOS
- **True 5.1 and 7.1 surround sound restored on Desktop & SteamOS ([Rubylight#299](https://github.com/RamazanKara/Rubylight/issues/299)):** Releases Nightjar's launcher interface-sound audio device before starting a stream connection (and keeps launcher audio closed while connecting) so SDL3 opens the playback device natively at 6 or 8 channels instead of downmixing 5.1/7.1 streams to stereo at lower volume.
- **Workstation Mode Start and Resume from idle/detached PCs (#428):** **Work → Overview** maps unstarted workstations cleanly to ready-to-start, keeps Start and Resume enabled for controllers across both Rubylight 8.0.1 and 8.0.0, hides unavailable Watch actions while detached, and cleans up stale displays/runtimes on host reset.
- **No more accidental tab switches from trigger mouse clicks (#418):** Analog LT/RT pulls no longer switch launcher tabs or hide the cursor on Steam Deck and Steam Controller mouse-trackpad layouts (tabs switch via LB/RB while LT/RT keeps 10× coarse stepping on sliders and the numeric keypad).
- **No bleed-through gamepad input behind overlays (#429):** When another window or overlay (such as Steam Big Picture / SteamOS overlay) covers Nightjar, launcher menus, Launch Curtain, Control Center, virtual keyboard, Radial Quick Wheel, and held-Guide/chord shortcuts ignore gamepad and Steam Controller HID input and clear held navigation repeats on focus loss.

#### macOS
- **No forced macOS Game Mode throttling in fullscreen (#420):** Opts the macOS app bundle out of automatic Game Mode so entering fullscreen on Apple Silicon no longer throttles background audio or disrupts Bluetooth peripherals.
- **SDL3 event-wakeup race & HDR display state updates (#420):** Applies the SDL3 event-wakeup-race and display-HDR-state patches in the bundled macOS SDL3 build so VideoToolbox frame-ready notifications wake the render loop reliably and macOS display HDR state changes propagate cleanly.

<details>
<summary>Under the hood</summary>

- **MediaTek TV Codec2 (`vendor.mtk-codec2.*`):** Auto skips inapplicable mobile `vendor.mtk.vdec.*` presets, `vdec-lowlatency`, `operating-rate=32767`, and `vendor.START.low-latency.enable` (while preserving detection-only AV1/RFI capability reporting via `vendor.mtk-codec2.low-latency-mode`). Boost try 1 drops `operating-rate=32767` while retaining `KEY_LOW_LATENCY=1` and `KEY_PRIORITY=0`. Background `DecoderBenchmark` shares the configure fallback ladder and keys cache entries by MediaTek mode and `VendorKeyHangs` quarantine.
- **Pre-VUI full-range deferral:** Defers MediaTek full-range SDR Vulkan fallback for 5 decoded frames after the initial `onOutputFormatChanged`, preserving prior mismatch evidence on aspectless confirmation formats and handling transient `CodecException` locally after output buffer release.
- **Lowest-latency release method & Follow PC frame timing:** Unifies `list_low_latency_release_mode` (`standard`, `host_timing`, `fast_vsync`, `immediate`) with inline `SettingRules` eligibility reasons, migrates pre-release `checkbox_immediate_release` / `checkbox_fast_vsync` keys, and routes `host_timing` through `HostFrameClock` / `ScheduledRelease` on fixed-refresh direct Lowest latency output (refreshing across mid-stream Vulkan or upscaler handovers).
- **Desktop launcher audio lifecycle ([Rubylight#299](https://github.com/RamazanKara/Rubylight/issues/299)):** Calls `UiFeedbackPlayer::suspend_for_stream()` inside `App::begin_attempt` before spawning `Connecting::start`, suppresses launcher audio while connecting or launching, and restores feedback cleanly on cancel or failure so SDL3 closes its 2-channel physical device before surround stream initialization.
- **macOS bundle & SDL3:** Declares `public.app-category.utilities`, `LSSupportsGameMode=false`, and `GCSupportsGameMode=false`, and patches SDL3 wakeup and HDR display notifications in `macos-deps.sh`.
- **webOS legacy NDL v1:** Probes `NDL_DirectMediaLoad` explicitly before choosing v2 vs v1, tracks stream ownership tokens in `LegacyNdl`, guards SDL audio FFI teardown, and packages a glibc 2.24 `webos44-release` variant.

</details>
