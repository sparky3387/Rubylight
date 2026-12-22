//! Rubylight streams with an AMD GPU and its AMF video encoder, an NVIDIA GPU
//! and its NVENC encoder, or an Intel GPU and its hardware Quick Sync (QSV)
//! encoder. This is the one place that decides whether a machine qualifies and
//! words the refusal; setup and the host both use it. There is no generation
//! floor and no Windows build floor: any AMD GPU with a working AMF encoder, any
//! NVIDIA GPU with a working NVENC encoder and any Intel GPU with a working
//! Quick Sync encoder qualify. Intel's dispatcher can live in the driver store,
//! so Intel has no required System32 DLL and relies on the host's live encode
//! probe instead.
//!
//! `rust/setup/src/main.rs` compiles this file standalone via `#[path]`: keep it `std`-only.

/// The PCI vendor ID of AMD (ATI) display adapters.
pub const AMD_VENDOR: u32 = 0x1002;
/// The PCI vendor ID of NVIDIA display adapters.
pub const NVIDIA_VENDOR: u32 = 0x10de;
/// The PCI vendor ID of Intel display adapters.
pub const INTEL_VENDOR: u32 = 0x8086;
/// What a Moonlight client sees when a launch finds no encoder: the host
/// console has the specific reason.
pub const NO_ENCODER_LAUNCH: &str = "No video encoder is ready. Rubylight streams with an AMD Radeon GPU and its AMF video encoder, an NVIDIA GPU and its NVENC video encoder, or an Intel GPU and its Quick Sync video encoder. Check the host console, update the graphics driver and retry.";

pub fn is_amd(vendor: u32) -> bool {
    vendor == AMD_VENDOR
}
pub fn is_nvidia(vendor: u32) -> bool {
    vendor == NVIDIA_VENDOR
}
pub fn is_intel(vendor: u32) -> bool {
    vendor == INTEL_VENDOR
}

/// Desktop Duplication can encode only on the adapter owning its monitor.
/// Keep the startup probe and live capture on the same GPU for all aliases.
pub fn display_bound(capture: &str) -> bool {
    ["ddx", "dxgi", "dda"]
        .iter()
        .any(|alias| capture.trim().eq_ignore_ascii_case(alias))
}
/// Whether Rubylight has a native encoder for this vendor's GPUs.
pub fn encodes(vendor: u32) -> bool {
    is_amd(vendor) || is_nvidia(vendor) || is_intel(vendor)
}
/// Whether this is an AMD or NVIDIA GPU, which Automatic prefers over Intel
/// whenever one is available (including on a hybrid laptop whose display is
/// wired to the Intel iGPU).
pub fn is_amd_or_nvidia(vendor: u32) -> bool {
    is_amd(vendor) || is_nvidia(vendor)
}

/// A graphics adapter that has a driver, by name and PCI vendor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    pub name: String,
    pub vendor: u32,
}

/// Which vendor encoder runtimes the installed drivers put in System32:
/// AMD's `amfrt64.dll` and NVIDIA's `nvEncodeAPI64.dll`. Intel's Quick Sync
/// dispatcher can live in the driver store, so Intel has no required System32
/// DLL and is left to the live encode probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Runtimes {
    pub amf: bool,
    pub nvenc: bool,
}
impl Runtimes {
    /// Both, for a check that leaves the runtimes to the encoder probe.
    pub const ALL: Self = Self {
        amf: true,
        nvenc: true,
    };
    fn has(self, vendor: u32) -> bool {
        is_intel(vendor) || (is_amd(vendor) && self.amf) || (is_nvidia(vendor) && self.nvenc)
    }
}

/// Why a machine, or the adapter a stream would use, does not qualify.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No graphics adapter with a driver at all.
    NoGpu,
    /// Adapters exist, none of them AMD, NVIDIA or Intel.
    NoEncoderGpu { found: Vec<String> },
    /// An AMD or NVIDIA adapter exists, but no driver has its encoder runtime.
    NoRuntime { gpu: String, vendor: u32 },
    /// The adapter in use is not AMD, NVIDIA or Intel while a supported adapter exists.
    UnsupportedAdapter { adapter: String, supported: String },
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoGpu => write!(
                f,
                "Rubylight needs an AMD Radeon, NVIDIA or Intel graphics card for its video encoder, and Windows lists no graphics card with a working driver on this PC. If this PC has one, install its graphics driver from amd.com/support, nvidia.com/drivers or intel.com/content/www/us/en/download-center/home.html, then try again."
            ),
            Self::NoEncoderGpu { found } => write!(
                f,
                "Rubylight needs an AMD Radeon, NVIDIA or Intel graphics card for its video encoder, and this PC has only {}. Install a supported graphics card and its driver, then try again.",
                found.join(", ")
            ),
            Self::NoRuntime { gpu, vendor } if is_nvidia(*vendor) => write!(
                f,
                "This PC has an NVIDIA graphics card ({gpu}), but its driver has no NVENC video encoder (nvEncodeAPI64.dll is missing from Windows\\System32), and Rubylight cannot stream without it. Install the latest NVIDIA graphics driver from nvidia.com/drivers, restart Windows if the driver asks, then try again."
            ),
            Self::NoRuntime { gpu, vendor } if is_amd(*vendor) => write!(
                f,
                "This PC has an AMD graphics card ({gpu}), but its driver has no AMF video encoder (amfrt64.dll is missing from Windows\\System32), and Rubylight cannot stream without it. Install the latest AMD Radeon graphics driver from amd.com/support, restart Windows if the driver asks, then try again."
            ),
            Self::NoRuntime { gpu, .. } => write!(
                f,
                "This PC has an Intel graphics card ({gpu}), but its driver did not provide a working Quick Sync video encoder, and Rubylight cannot stream without it. Install the latest Intel graphics driver from intel.com/content/www/us/en/download-center/home.html, restart Windows if the driver asks, then try again."
            ),
            Self::UnsupportedAdapter { adapter, supported } => write!(
                f,
                "{adapter} is not an AMD, NVIDIA or Intel graphics card, and Rubylight encodes only on those. This PC also has {supported}: connect the monitor to it, choose it under Graphics card in the console's settings, or use WGC capture, then reconnect."
            ),
        }
    }
}
impl std::error::Error for Refusal {}

/// Whether the machine has an AMD, NVIDIA or Intel adapter whose encoder can
/// run: AMD and NVIDIA need their runtime in System32, while Intel has no
/// required System32 DLL and is validated by the live encode probe. An AMD
/// adapter is reported before an NVIDIA one when neither runtime is there.
pub fn check(adapters: &[Adapter], runtimes: Runtimes) -> Result<(), Refusal> {
    let mut supported: Vec<&Adapter> = adapters.iter().filter(|a| encodes(a.vendor)).collect();
    if supported.is_empty() {
        return Err(if adapters.is_empty() {
            Refusal::NoGpu
        } else {
            Refusal::NoEncoderGpu {
                found: adapters.iter().map(|a| a.name.clone()).collect(),
            }
        });
    }
    if supported.iter().any(|a| runtimes.has(a.vendor)) {
        return Ok(());
    }
    supported.sort_by_key(|a| !is_amd(a.vendor));
    Err(Refusal::NoRuntime {
        gpu: supported[0].name.clone(),
        vendor: supported[0].vendor,
    })
}

/// Whether a stream can encode on `adapter`, given every adapter on the PC.
/// An adapter Rubylight cannot encode on fails with the machine-wide reason
/// when no supported adapter exists, or names the one to use instead.
pub fn check_adapter(adapter: &Adapter, all: &[Adapter]) -> Result<(), Refusal> {
    if encodes(adapter.vendor) {
        return Ok(());
    }
    match all.iter().find(|a| encodes(a.vendor)) {
        Some(supported) => Err(Refusal::UnsupportedAdapter {
            adapter: adapter.name.clone(),
            supported: supported.name.clone(),
        }),
        None => {
            // The adapter in use counts even when the list missed it.
            let mut found: Vec<String> = all.iter().map(|a| a.name.clone()).collect();
            if !found.contains(&adapter.name) {
                found.push(adapter.name.clone());
            }
            Err(Refusal::NoEncoderGpu { found })
        }
    }
}

/// The index of the adapter that encodes among `vendors`: AMD first, then
/// NVIDIA, then Intel, else the first adapter.
pub fn preferred(vendors: &[u32]) -> usize {
    vendors
        .iter()
        .position(|v| is_amd(*v))
        .or_else(|| vendors.iter().position(|v| is_nvidia(*v)))
        .or_else(|| vendors.iter().position(|v| is_intel(*v)))
        .unwrap_or(0)
}

/// A hardware adapter as the automatic GPU choice ranks it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ranked {
    /// The PCI vendor ID.
    pub vendor: u32,
    /// Dedicated video memory in bytes (an iGPU's BIOS carve-out, a card's VRAM).
    pub dedicated_memory: u64,
    /// Where Windows lists the adapter when asked for the highest-performance
    /// GPU and when asked for the lowest-power one
    /// (`IDXGIFactory6::EnumAdapterByGpuPreference`). Microsoft documents the
    /// first order as external GPUs, then discrete, then integrated, and the
    /// second as its reverse. None where Windows gives no such order.
    pub preference: Option<(u32, u32)>,
}
impl Ranked {
    /// An adapter without a Windows preference order, ranked by memory alone.
    pub fn new(vendor: u32, dedicated_memory: u64) -> Self {
        Self {
            vendor,
            dedicated_memory,
            preference: None,
        }
    }
}

/// Whether Windows puts `a` in a lower power class than `b`: after it when
/// asked for performance and before it when asked to save power, as an
/// integrated GPU against a discrete one or a discrete one against an
/// external one. Adapters Windows does not classify keep one order in both
/// lists and are never ranked against each other this way.
fn lower_class(a: &Ranked, b: &Ranked) -> bool {
    match (a.preference, b.preference) {
        (Some((a_fast, a_frugal)), Some((b_fast, b_frugal))) => {
            a_fast > b_fast && a_frugal < b_frugal
        }
        _ => false,
    }
}

/// The adapter a stream pins to when no GPU is chosen, by index among the
/// PC's hardware `adapters`. Not when the display's own GPU (`display_vendor`)
/// is already AMD or NVIDIA, which capture then uses as it is with that
/// vendor's encoder, and not on a PC with a single adapter, which Windows
/// picks anyway. Otherwise it is the AMD or NVIDIA adapter that is discrete
/// rather than integrated (or external rather than discrete) as Windows ranks
/// them, and among those the one with the most video memory, the first on a
/// tie: on a PC that mixes vendors, where Windows would otherwise render and
/// capture on the wrong one, and on one with an iGPU beside a card of the same
/// vendor, where it would render a virtual display and probe on the iGPU.
/// Intel adapters are chosen automatically only when there is no AMD or NVIDIA
/// adapter at all (Intel-only PCs); an Intel display on a hybrid PC still pins
/// the AMD or NVIDIA GPU, and an explicit adapter choice stays untouched.
/// None leaves the choice alone.
pub fn pinned(adapters: &[Ranked], display_vendor: Option<u32>) -> Option<usize> {
    if display_vendor.is_some_and(is_amd_or_nvidia) || adapters.len() < 2 {
        return None;
    }
    let preferred_encoding: Vec<usize> = (0..adapters.len())
        .filter(|&index| is_amd_or_nvidia(adapters[index].vendor))
        .collect();
    let encoding: Vec<usize> = if preferred_encoding.is_empty() {
        (0..adapters.len())
            .filter(|&index| encodes(adapters[index].vendor))
            .collect()
    } else {
        preferred_encoding
    };
    let mut best: Option<usize> = None;
    for &index in &encoding {
        let candidate = &adapters[index];
        let outranked = encoding
            .iter()
            .any(|&other| lower_class(candidate, &adapters[other]));
        if !outranked
            && best.is_none_or(|b| candidate.dedicated_memory > adapters[b].dedicated_memory)
        {
            best = Some(index);
        }
    }
    best
}

/// The adapter that probes the encoders when no display gives one, by index
/// among `adapters`: the one a stream with no GPU chosen pins to ([`pinned`]
/// with no display), so the codecs the host reports in `/serverinfo` are those
/// of the GPU that encodes. Otherwise, as on a PC with a single adapter, AMD
/// first, then NVIDIA, then Intel ([`preferred`]).
pub fn headless(adapters: &[Ranked]) -> usize {
    pinned(adapters, None).unwrap_or_else(|| {
        let vendors: Vec<u32> = adapters.iter().map(|adapter| adapter.vendor).collect();
        preferred(&vendors)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;
    const INTEL: u32 = 0x8086;

    /// Adapters ranked by memory alone, as `(vendor, dedicated memory)`.
    fn plain(adapters: &[(u32, u64)]) -> Vec<Ranked> {
        adapters
            .iter()
            .map(|&(vendor, memory)| Ranked::new(vendor, memory))
            .collect()
    }
    /// Adapters with Windows' preference orders, as `(vendor, dedicated
    /// memory, high-performance position, minimum-power position)`.
    fn ordered(adapters: &[(u32, u64, u32, u32)]) -> Vec<Ranked> {
        adapters
            .iter()
            .map(|&(vendor, dedicated_memory, fast, frugal)| Ranked {
                vendor,
                dedicated_memory,
                preference: Some((fast, frugal)),
            })
            .collect()
    }
    fn pin(adapters: &[(u32, u64)], display: Option<u32>) -> Option<usize> {
        pinned(&plain(adapters), display)
    }

    #[test]
    fn hybrid_and_dual_intel_probes_follow_capture_and_windows_ranking() {
        for alias in ["ddx", " dxgi ", "DDA"] {
            assert!(display_bound(alias));
        }
        for mode in ["auto", "wgc", ""] {
            assert!(!display_bound(mode));
        }
        let dual = ordered(&[(INTEL, GB, 1, 0), (INTEL, 8 * GB, 0, 1)]);
        assert_eq!(pinned(&dual, Some(INTEL)), Some(1));
        assert_eq!(pin(&[(INTEL, GB)], Some(INTEL)), None);
        for vendor in [AMD_VENDOR, NVIDIA_VENDOR] {
            assert_eq!(pin(&[(INTEL, GB), (vendor, GB)], Some(INTEL)), Some(1));
            assert_eq!(pin(&[(INTEL, GB), (vendor, GB)], Some(vendor)), None);
        }
    }

    #[test]
    fn a_mixed_pc_pins_the_stream_to_an_encoding_adapter() {
        let (nvidia, amd) = (NVIDIA_VENDOR, AMD_VENDOR);
        assert_eq!(pin(&[(INTEL, 0), (amd, GB)], None), Some(1));
        assert_eq!(pin(&[(amd, GB), (INTEL, 0)], None), Some(0));
        assert_eq!(pin(&[(INTEL, 0), (nvidia, 8 * GB)], None), Some(1));
        // Several Radeons: the one with the most video memory, not the first.
        assert_eq!(
            pin(
                &[(INTEL, 0), (amd, GB), (amd, 12 * GB), (amd, 12 * GB)],
                None
            ),
            Some(2)
        );
        // An AMD iGPU beside an NVIDIA card: the one with the most memory.
        assert_eq!(pin(&[(nvidia, 8 * GB), (amd, GB)], None), Some(0));
        assert_eq!(pin(&[(amd, 16 * GB), (nvidia, 8 * GB)], None), Some(0));
        // A display already on an AMD or NVIDIA GPU is left where it is.
        assert_eq!(
            pin(&[(nvidia, 8 * GB), (amd, GB), (amd, 12 * GB)], Some(amd)),
            None
        );
        assert_eq!(pin(&[(nvidia, 8 * GB), (amd, GB)], Some(nvidia)), None);
        // A display on an Intel GPU moves to the encoding one.
        assert_eq!(pin(&[(INTEL, 0), (amd, GB)], Some(INTEL)), Some(1));
        assert_eq!(pin(&[(INTEL, 0), (nvidia, GB)], Some(INTEL)), Some(1));
        // An Intel-only PC pins its best Intel adapter when several exist,
        // and leaves a single adapter or an empty list alone.
        assert_eq!(pin(&[(INTEL, GB)], None), None);
        assert_eq!(pin(&[(INTEL, GB), (INTEL, 0)], None), Some(0));
        assert_eq!(pin(&[(INTEL, 0), (INTEL, GB)], None), Some(1));
        assert_eq!(pin(&[], None), None);
    }

    #[test]
    fn a_lone_gpu_is_left_to_windows() {
        // The default single-GPU path: nothing pinned, whatever its memory.
        for vendor in [AMD_VENDOR, NVIDIA_VENDOR, INTEL] {
            assert_eq!(pin(&[(vendor, 16 * GB)], None), None);
            assert_eq!(pinned(&ordered(&[(vendor, GB, 0, 0)]), None), None);
            assert_eq!(headless(&plain(&[(vendor, GB)])), 0);
        }
    }

    #[test]
    fn an_igpu_beside_a_card_of_the_same_vendor_pins_the_card() {
        let (nvidia, amd) = (NVIDIA_VENDOR, AMD_VENDOR);
        // A Ryzen desktop's 512 MB iGPU listed before an RX 7900 XT: before,
        // one vendor pinned nothing and the iGPU rendered and probed.
        let desktop = [(amd, 512 << 20), (amd, 20 * GB)];
        assert_eq!(pin(&desktop, None), Some(1));
        assert_eq!(pin(&[(amd, 20 * GB), (amd, 512 << 20)], None), Some(0));
        // A Radeon 780M laptop with an RX 7700S, whose firmware gives the
        // iGPU as much memory as the card: Windows' order decides.
        let laptop = ordered(&[(amd, 8 * GB, 1, 0), (amd, 8 * GB, 0, 1)]);
        assert_eq!(pinned(&laptop, None), Some(1));
        // Even when the iGPU has more memory than the card.
        let laptop = ordered(&[(amd, 16 * GB, 1, 0), (amd, 8 * GB, 0, 1)]);
        assert_eq!(pinned(&laptop, None), Some(1));
        // The NVIDIA shapes: two NVIDIA adapters Windows ranks, and an AMD
        // iGPU beside an NVIDIA card (MUXless).
        let nvidia_pair = ordered(&[(nvidia, GB, 1, 0), (nvidia, 8 * GB, 0, 1)]);
        assert_eq!(pinned(&nvidia_pair, None), Some(1));
        let muxless = ordered(&[(amd, 16 * GB, 1, 0), (nvidia, 8 * GB, 0, 1)]);
        assert_eq!(pinned(&muxless, None), Some(1));
        assert_eq!(pin(&[(nvidia, GB), (nvidia, 8 * GB)], None), Some(1));
        // A display already on either GPU stays there.
        assert_eq!(pin(&desktop, Some(amd)), None);
        assert_eq!(pinned(&muxless, Some(amd)), None);
    }

    #[test]
    fn two_cards_pin_the_one_with_more_memory_unless_windows_ranks_them() {
        let (nvidia, amd) = (NVIDIA_VENDOR, AMD_VENDOR);
        // Two discrete cards Windows lists in one order for both requests.
        let pair = ordered(&[(amd, 4 * GB, 0, 0), (amd, 20 * GB, 1, 1)]);
        assert_eq!(pinned(&pair, None), Some(1));
        assert_eq!(pin(&[(nvidia, 12 * GB), (nvidia, 24 * GB)], None), Some(1));
        // Two identical cards: the first.
        assert_eq!(pin(&[(amd, 20 * GB), (amd, 20 * GB)], None), Some(0));
        // An external GPU outranks the internal card it was plugged in for.
        let egpu = ordered(&[
            (amd, 512 << 20, 2, 0),
            (amd, 8 * GB, 1, 1),
            (nvidia, 8 * GB, 0, 2),
        ]);
        assert_eq!(pinned(&egpu, None), Some(2));
        // An Intel adapter's Windows rank never outranks an AMD or NVIDIA one
        // when both can encode.
        let intel_first = ordered(&[(INTEL, 0, 0, 1), (amd, 512 << 20, 1, 0)]);
        assert_eq!(pinned(&intel_first, None), Some(1));
        // Part of the list without an order: memory alone among those.
        let mut mixed = ordered(&[(amd, 512 << 20, 1, 0), (amd, 8 * GB, 0, 1)]);
        mixed[1].preference = None;
        assert_eq!(pinned(&mixed, None), Some(1));
    }

    fn adapter(name: &str, vendor: u32) -> Adapter {
        Adapter {
            name: name.into(),
            vendor,
        }
    }
    fn nvidia() -> Adapter {
        adapter("NVIDIA GeForce RTX 4070", NVIDIA_VENDOR)
    }
    fn intel() -> Adapter {
        adapter("Intel(R) UHD Graphics 770", INTEL)
    }
    fn radeon() -> Adapter {
        adapter("AMD Radeon RX 7900 XT", AMD_VENDOR)
    }
    const NONE: Runtimes = Runtimes {
        amf: false,
        nvenc: false,
    };

    #[test]
    fn a_pc_without_a_graphics_adapter_is_refused_with_the_driver_hint() {
        let refusal = check(&[], Runtimes::ALL).unwrap_err();
        assert_eq!(refusal, Refusal::NoGpu);
        let text = refusal.to_string();
        assert!(
            text.contains("no graphics card with a working driver"),
            "{text}"
        );
        assert!(
            text.contains("amd.com/support, nvidia.com/drivers or intel.com/content/www/us/en/download-center/home.html"),
            "{text}"
        );
        assert!(!text.contains("2.6"), "{text}");
    }

    #[test]
    fn intel_alone_qualifies_without_a_system32_runtime() {
        for adapters in [
            vec![intel()],
            vec![intel(), adapter("Intel(R) Arc(TM) A770", INTEL)],
        ] {
            assert_eq!(check(&adapters, Runtimes::ALL), Ok(()));
            // Intel's dispatcher can live in the driver store: the live encode
            // probe validates Quick Sync, so no System32 DLL is required.
            assert_eq!(check(&adapters, NONE), Ok(()));
        }
    }

    #[test]
    fn an_unsupported_adapter_is_refused_with_the_found_list() {
        let other = || adapter("VMware SVGA 3D", 0x15ad);
        for (others, named) in [
            (vec![other()], "only VMware SVGA 3D."),
            (
                vec![other(), adapter("Virtual Display", 0x1234)],
                "only VMware SVGA 3D, Virtual Display.",
            ),
        ] {
            let refusal = check(&others, Runtimes::ALL).unwrap_err();
            assert_eq!(
                refusal,
                Refusal::NoEncoderGpu {
                    found: others.iter().map(|a| a.name.clone()).collect()
                }
            );
            let text = refusal.to_string();
            assert!(text.contains(named), "{text}");
            assert!(!text.contains("2.6"), "{text}");
        }
    }

    #[test]
    fn amd_nvidia_and_intel_adapters_qualify_alone_or_beside_another_one() {
        for adapters in [
            vec![radeon()],
            vec![nvidia()],
            vec![intel()],
            vec![nvidia(), radeon()],
            vec![radeon(), intel()],
            vec![intel(), nvidia()],
        ] {
            assert_eq!(check(&adapters, Runtimes::ALL), Ok(()));
        }
    }

    #[test]
    fn every_amd_nvidia_and_intel_generation_qualifies() {
        // There is no generation floor: the check reads only the vendor.
        for name in [
            "AMD Radeon HD 7970",
            "AMD Radeon RX 580 Series",
            "AMD Radeon RX 6600",
            "AMD Radeon(TM) Graphics",
            "AMD Radeon RX 9070 XT",
        ] {
            assert_eq!(
                check(&[adapter(name, AMD_VENDOR)], Runtimes::ALL),
                Ok(()),
                "{name}"
            );
        }
        for name in [
            "NVIDIA GeForce GTX 1050",
            "NVIDIA GeForce RTX 2060",
            "NVIDIA RTX A4000",
            "NVIDIA GeForce RTX 5090",
        ] {
            assert_eq!(
                check(&[adapter(name, NVIDIA_VENDOR)], Runtimes::ALL),
                Ok(()),
                "{name}"
            );
        }
        for name in [
            "Intel(R) UHD Graphics 630",
            "Intel(R) Iris(R) Xe Graphics",
            "Intel(R) Arc(TM) A770 Graphics",
            "Intel(R) Arc(TM) B580 Graphics",
        ] {
            assert_eq!(
                check(&[adapter(name, INTEL_VENDOR)], NONE),
                Ok(()),
                "{name}"
            );
        }
    }

    #[test]
    fn a_missing_runtime_is_told_to_update_that_vendors_driver() {
        let refusal = check(&[nvidia(), radeon()], NONE).unwrap_err();
        assert_eq!(
            refusal,
            Refusal::NoRuntime {
                gpu: "AMD Radeon RX 7900 XT".into(),
                vendor: AMD_VENDOR,
            }
        );
        let text = refusal.to_string();
        assert!(text.contains("AMD Radeon RX 7900 XT"), "{text}");
        assert!(text.contains("amfrt64.dll is missing"), "{text}");
        assert!(
            text.contains("Install the latest AMD Radeon graphics driver"),
            "{text}"
        );
        assert!(!text.contains("2.6"), "{text}");
        let text = check(&[nvidia()], NONE).unwrap_err().to_string();
        assert!(text.contains("NVIDIA GeForce RTX 4070"), "{text}");
        assert!(text.contains("nvEncodeAPI64.dll is missing"), "{text}");
        assert!(text.contains("latest NVIDIA graphics driver"), "{text}");
        assert!(!text.contains("2.6"), "{text}");
        // An Intel adapter has no required System32 runtime, so the NVIDIA
        // adapter's missing DLL does not refuse a PC where Intel can encode.
        assert_eq!(check(&[intel(), nvidia()], NONE), Ok(()));
    }

    #[test]
    fn one_vendors_runtime_is_enough() {
        let only_nvenc = Runtimes {
            amf: false,
            nvenc: true,
        };
        let only_amf = Runtimes {
            amf: true,
            nvenc: false,
        };
        assert_eq!(check(&[radeon(), nvidia()], only_nvenc), Ok(()));
        assert_eq!(check(&[radeon(), nvidia()], only_amf), Ok(()));
        assert!(check(&[radeon()], only_nvenc).is_err());
        assert!(check(&[nvidia()], only_amf).is_err());
        // Intel never needs the System32 runtime, and one encoder is enough.
        assert_eq!(check(&[intel()], only_nvenc), Ok(()));
        assert_eq!(check(&[radeon(), intel()], NONE), Ok(()));
    }

    #[test]
    fn a_mismatched_unsupported_adapter_in_use_names_the_supported_one() {
        let other = adapter("VMware SVGA 3D", 0x15ad);
        for supported in [radeon(), nvidia(), intel()] {
            let all = [other.clone(), supported.clone()];
            assert_eq!(check_adapter(&all[1], &all), Ok(()));
            let text = check_adapter(&all[0], &all).unwrap_err().to_string();
            assert!(
                text.starts_with("VMware SVGA 3D is not an AMD, NVIDIA or Intel graphics card"),
                "{text}"
            );
            assert!(
                text.contains(&format!("also has {}", supported.name)),
                "{text}"
            );
            assert!(text.contains("Graphics card"), "{text}");
        }
        // NVIDIA beside AMD, and an explicit Intel adapter beside either, are
        // no refusal: the user may choose Intel on a hybrid PC.
        assert_eq!(check_adapter(&nvidia(), &[nvidia(), radeon()]), Ok(()));
        assert_eq!(check_adapter(&intel(), &[intel(), radeon()]), Ok(()));
        assert_eq!(check_adapter(&intel(), &[intel(), nvidia()]), Ok(()));
    }

    #[test]
    fn an_unsupported_adapter_alone_is_the_machine_wide_refusal() {
        let other = adapter("VMware SVGA 3D", 0x15ad);
        let refusal = check_adapter(&other, std::slice::from_ref(&other)).unwrap_err();
        assert_eq!(
            refusal,
            check(std::slice::from_ref(&other), Runtimes::ALL).unwrap_err()
        );
        // A list that missed the adapter in use still names it.
        let text = check_adapter(&other, &[]).unwrap_err().to_string();
        assert!(text.contains("only VMware SVGA 3D."), "{text}");
        assert!(!text.contains("2.6"), "{text}");
    }

    #[test]
    fn the_probe_without_a_display_takes_the_gpu_a_stream_pins() {
        let (nvidia, amd) = (NVIDIA_VENDOR, AMD_VENDOR);
        // Issue 134: an AMD iGPU listed before an RTX 5090. The stream encodes
        // on the NVIDIA card, so the probe must not take the first AMD one.
        let hybrid = plain(&[(amd, 512 << 20), (nvidia, 32 * GB)]);
        assert_eq!(headless(&hybrid), 1);
        assert_eq!(Some(headless(&hybrid)), pinned(&hybrid, None));
        // A bigger Radeon beside a small NVIDIA card stays the Radeon.
        assert_eq!(headless(&plain(&[(nvidia, 4 * GB), (amd, 16 * GB)])), 1);
        // An Intel GPU first: the encoding AMD or NVIDIA one.
        assert_eq!(headless(&plain(&[(INTEL, 0), (nvidia, 8 * GB)])), 1);
        // An Intel-only PC probes its only Intel GPU, or the one Automatic pins.
        assert_eq!(headless(&plain(&[(INTEL, 0)])), 0);
        assert_eq!(headless(&plain(&[(INTEL, GB), (INTEL, 8 * GB)])), 1);
        // One vendor's iGPU before its card: the card, whose codecs
        // `/serverinfo` then reports (AV1 on an RX 7900 XT, which a Ryzen
        // desktop's iGPU lacks).
        assert_eq!(headless(&plain(&[(amd, 512 << 20), (amd, 20 * GB)])), 1);
        assert_eq!(headless(&plain(&[(nvidia, GB), (nvidia, 12 * GB)])), 1);
        let laptop = ordered(&[(amd, 16 * GB, 1, 0), (amd, 8 * GB, 0, 1)]);
        assert_eq!(headless(&laptop), 1);
        // Nothing pinned: the only encoding adapter, else the first.
        assert_eq!(headless(&plain(&[(INTEL, GB)])), 0);
        assert_eq!(headless(&[]), 0);
    }

    #[test]
    fn amd_then_nvidia_then_intel_is_preferred_among_candidates() {
        assert_eq!(preferred(&[NVIDIA_VENDOR, AMD_VENDOR]), 1);
        assert_eq!(preferred(&[AMD_VENDOR, NVIDIA_VENDOR]), 0);
        assert_eq!(preferred(&[INTEL, NVIDIA_VENDOR]), 1);
        assert_eq!(preferred(&[INTEL, AMD_VENDOR]), 1);
        assert_eq!(preferred(&[INTEL, INTEL]), 0);
        assert_eq!(preferred(&[0x15ad, INTEL]), 1);
        // Nothing that encodes: the first adapter, which the encoder then refuses.
        assert_eq!(preferred(&[0x15ad, 0x1234]), 0);
        assert_eq!(preferred(&[]), 0);
    }

    #[test]
    fn no_text_states_a_generation_floor_or_legacy_release() {
        let texts = [
            Refusal::NoGpu.to_string(),
            check(&[adapter("VMware SVGA 3D", 0x15ad)], Runtimes::ALL)
                .unwrap_err()
                .to_string(),
            check(&[radeon()], NONE).unwrap_err().to_string(),
            check(&[nvidia()], NONE).unwrap_err().to_string(),
            check_adapter(&adapter("VMware SVGA 3D", 0x15ad), &[radeon()])
                .unwrap_err()
                .to_string(),
            NO_ENCODER_LAUNCH.to_string(),
        ];
        for text in texts {
            assert!(!text.contains("RX 7000"), "{text}");
            assert!(!text.contains("or newer"), "{text}");
            assert!(!text.contains("2.6"), "{text}");
        }
        assert!(NO_ENCODER_LAUNCH.starts_with("No video encoder is ready."));
        assert!(NO_ENCODER_LAUNCH.contains("AMF"));
        assert!(NO_ENCODER_LAUNCH.contains("NVENC"));
        assert!(NO_ENCODER_LAUNCH.contains("Quick Sync"));
        assert!(!NO_ENCODER_LAUNCH.contains("releases/tag"));
    }
}
