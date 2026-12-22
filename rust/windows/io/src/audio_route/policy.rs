//! MMDevice endpoint enumeration and undocumented `IPolicyConfig` COM bindings.
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use windows::{
    Win32::{
        Foundation::PROPERTYKEY,
        Media::Audio::*,
        System::Com::{StructuredStorage::*, *},
    },
    core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCWSTR},
};

pub(super) const ROLES: [ERole; 3] = [eConsole, eMultimedia, eCommunications];
const FRIENDLY: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};
/// PKEY_Device_DeviceDesc: the endpoint's own name, e.g. "Speakers".
const DESCRIPTION: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 2,
};
/// PKEY_DeviceInterface_FriendlyName: the adapter, e.g. "Steam Streaming Speakers".
const ADAPTER: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x026e516e_b814_414b_83cd_856d6fef4822),
    pid: 2,
};
/// PKEY_AudioEndpoint_PhysicalSpeakers: the speaker layout Windows' "Configure speakers"
/// sets. The speaker test and apps that ask Windows for the speaker setup render to it, not
/// to the mix format's channel mask.
const PHYSICAL_SPEAKERS: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e),
    pid: 3,
};
/// PKEY_AudioEndpoint_FullRangeSpeakers: which speakers in the layout are full-range, as
/// Windows' "Configure speakers" writes alongside `PHYSICAL_SPEAKERS`.
const FULL_RANGE_SPEAKERS: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e),
    pid: 6,
};
/// `SPEAKER_LOW_FREQUENCY` (LFE / subwoofer), excluded from `FULL_RANGE_SPEAKERS`.
const SPEAKER_LOW_FREQUENCY: u32 = 0x8;

/// Full-range speaker mask matching `mask`: every speaker except LFE.
pub(super) fn full_range_mask(mask: u32) -> u32 {
    mask & !SPEAKER_LOW_FREQUENCY
}

/// The endpoint's configured speaker layout (`PKEY_AudioEndpoint_PhysicalSpeakers`) and
/// full-range speaker mask (`PKEY_AudioEndpoint_FullRangeSpeakers`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SpeakerLayout {
    #[serde(default)]
    pub(super) physical: Option<u32>,
    #[serde(default)]
    pub(super) full_range: Option<u32>,
}

impl SpeakerLayout {
    /// Whether both `PhysicalSpeakers` and `FullRangeSpeakers` match `mask`.
    pub(super) fn matches(self, mask: u32) -> bool {
        self.physical == Some(mask) && self.full_range == Some(full_range_mask(mask))
    }
}

/// The render or capture endpoint `id`. COM must be initialised on this thread.
fn endpoint(id: &str) -> Result<IMMDevice> {
    let wide = crate::text::to_wide(id);
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    Ok(unsafe { enumerator()?.GetDevice(PCWSTR(wide.as_ptr()))? })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Endpoint {
    pub id: String,
    pub name: String,
    pub description: String,
    pub adapter: String,
    pub default: bool,
    pub virtual_sink: bool,
}

pub(crate) unsafe fn device_id(device: &IMMDevice) -> Result<String> {
    // SAFETY: `device` is a live IMMDevice borrowed for the call.
    let id = unsafe { device.GetId()? };
    // SAFETY: GetId returned a NUL-terminated string that is not freed until below.
    let value = unsafe { id.to_string() };
    // SAFETY: `id` came from CoTaskMemAlloc in GetId and is freed once, after its last use.
    unsafe {
        CoTaskMemFree(Some(id.0.cast()));
    }
    Ok(value?)
}

pub(super) fn enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: CoCreateInstance only reads the static CLSID, and fails cleanly when COM is not
    // initialised.
    Ok(unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? })
}

pub fn endpoints() -> Result<Vec<Endpoint>> {
    endpoints_for(eRender)
}

/// Active endpoints of one direction; `default` is the console default.
pub(super) fn endpoints_for(flow: EDataFlow) -> Result<Vec<Endpoint>> {
    endpoints_for_state(flow, DEVICE_STATE_ACTIVE)
}

/// Playback endpoints currently disabled in Windows Sound settings (`DEVICE_STATE_DISABLED`).
pub(super) fn disabled_endpoints() -> Result<Vec<Endpoint>> {
    endpoints_for_state(eRender, DEVICE_STATE_DISABLED)
}

/// Endpoints of one direction matching `state_mask`; `default` is the console default.
fn endpoints_for_state(flow: EDataFlow, state_mask: DEVICE_STATE) -> Result<Vec<Endpoint>> {
    let _com = crate::os_helpers::ComGuard::new()?;
    let enumerator = enumerator()?;
    // SAFETY: COM is initialised on this thread by `_com`, every interface used is live, and each
    // string from PropVariantToStringAlloc is freed once after it is copied.
    unsafe {
        let default = enumerator
            .GetDefaultAudioEndpoint(flow, eConsole)
            .ok()
            .and_then(|d| device_id(&d).ok());
        let list = enumerator.EnumAudioEndpoints(flow, state_mask)?;
        let mut endpoints = Vec::new();
        for index in 0..list.GetCount()? {
            let device = list.Item(index)?;
            let id = device_id(&device)?;
            let store = device.OpenPropertyStore(STGM_READ).ok();
            let text = |key: &PROPERTYKEY| {
                store.as_ref().and_then(|store| {
                    let mut property = store.GetValue(key).ok()?;
                    let text = PropVariantToStringAlloc(&property).ok().and_then(|text| {
                        let result = text.to_string().ok();
                        CoTaskMemFree(Some(text.0.cast()));
                        result
                    });
                    let _ = PropVariantClear(&mut property);
                    text
                })
            };
            let name = text(&FRIENDLY).unwrap_or_else(|| id.clone());
            let description = text(&DESCRIPTION).unwrap_or_default();
            let adapter = text(&ADAPTER).unwrap_or_default();
            let virtual_sink = [&name, &adapter]
                .iter()
                .any(|n| n.to_ascii_lowercase().contains("steam streaming speakers"));
            endpoints.push(Endpoint {
                default: default.as_ref() == Some(&id),
                id,
                name,
                description,
                adapter,
                virtual_sink,
            });
        }
        Ok(endpoints)
    }
}

// PolicyConfig is the Windows interface used by the retained host. Keep its
// actual COM slot layout, including the unused methods before SetDefault.
#[repr(transparent)]
#[derive(Clone)]
pub(super) struct Policy(IUnknown);
#[repr(C)]
pub(super) struct PolicyVtbl {
    unknown: IUnknown_Vtbl,
    mix: usize,
    device_format:
        unsafe extern "system" fn(*mut c_void, PCWSTR, i32, *mut *mut WAVEFORMATEX) -> HRESULT,
    reset_format: usize,
    set_format: unsafe extern "system" fn(
        *mut c_void,
        PCWSTR,
        *const WAVEFORMATEX,
        *const WAVEFORMATEX,
    ) -> HRESULT,
    unused: [usize; 6],
    pub(super) default: unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT,
    pub(super) visibility: unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> HRESULT,
}
// SAFETY: PolicyVtbl mirrors IPolicyConfig's slot layout (the offset test checks it) and Policy is
// a transparent IUnknown, so the IID names an interface with exactly this vtable.
unsafe impl Interface for Policy {
    type Vtable = PolicyVtbl;
    const IID: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
}
impl Policy {
    pub(super) fn new() -> Result<Self> {
        // SAFETY: CoCreateInstance only reads the static CLSID and returns an owned interface or an
        // error.
        Ok(unsafe {
            CoCreateInstance(
                &GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9),
                None,
                CLSCTX_ALL,
            )?
        })
    }
    pub(super) fn set_default(&self, id: &str, role: ERole) -> Result<()> {
        let id = crate::text::to_wide(id);
        // SAFETY: `self` is a live IPolicyConfig whose slot matches PolicyVtbl, and `id` is
        // NUL-terminated and outlives the call.
        unsafe {
            (self.vtable().default)(self.as_raw(), PCWSTR(id.as_ptr()), role).ok()?;
        }
        Ok(())
    }
    /// Enables (`visible = true`) or disables (`visible = false`) an audio endpoint, matching
    /// Enable / Disable in Windows' Sound Control Panel (`IPolicyConfig::SetEndpointVisibility`).
    pub(super) fn set_visibility(&self, id: &str, visible: bool) -> Result<()> {
        let id = crate::text::to_wide(id);
        // SAFETY: `self` is a live IPolicyConfig whose slot matches PolicyVtbl (verified by the
        // offset test), and `id` is NUL-terminated and outlives the call.
        unsafe {
            (self.vtable().visibility)(self.as_raw(), PCWSTR(id.as_ptr()), i32::from(visible))
                .ok()?;
        }
        Ok(())
    }
    pub(super) fn format(&self, id: &str) -> Result<Vec<u8>> {
        let id = crate::text::to_wide(id);
        let mut format = std::ptr::null_mut();
        // SAFETY: `format` receives a CoTaskMemAlloc'd WAVEFORMATEX that is read only within its
        // header plus cbSize bytes and freed once.
        unsafe {
            (self.vtable().device_format)(self.as_raw(), PCWSTR(id.as_ptr()), 0, &mut format)
                .ok()?;
            if format.is_null() {
                bail!("audio endpoint returned no format");
            }
            let size = size_of::<WAVEFORMATEX>() + usize::from((*format).cbSize);
            let result = if size > 4096 {
                Err(anyhow::anyhow!("invalid audio endpoint format"))
            } else {
                Ok(std::slice::from_raw_parts(format.cast::<u8>(), size).to_vec())
            };
            CoTaskMemFree(Some(format.cast()));
            result
        }
    }
    pub(super) fn set_format(&self, id: &str, bytes: &[u8]) -> Result<()> {
        let storage = validate_format_bytes(bytes)?;
        let id = crate::text::to_wide(id);
        // SAFETY: `storage` is u64-aligned and holds a validated WAVEFORMATEX plus `cbSize`
        // bytes (`<= 4096`), and `id` and `empty` outlive the call, whose slot matches PolicyVtbl.
        unsafe {
            let empty = WAVEFORMATEXTENSIBLE::default();
            (self.vtable().set_format)(
                self.as_raw(),
                PCWSTR(id.as_ptr()),
                storage.as_ptr().cast(),
                (&empty as *const WAVEFORMATEXTENSIBLE).cast(),
            )
            .ok()?;
        }
        Ok(())
    }
    /// Reads the endpoint's configured speaker layout (`PKEY_AudioEndpoint_PhysicalSpeakers`)
    /// and full-range speaker mask (`PKEY_AudioEndpoint_FullRangeSpeakers`), returning `None`
    /// for either key when Windows has none stored (`VT_EMPTY`).
    pub(super) fn speaker_layout(&self, id: &str) -> Result<SpeakerLayout> {
        let device = endpoint(id)?;
        // SAFETY: COM is initialised by the caller, `device` is a live IMMDevice, and each
        // returned `PROPVARIANT` clears itself via `Drop` (`PropVariantClear`).
        let (physical_value, full_range_value) = unsafe {
            let store = device.OpenPropertyStore(STGM_READ)?;
            (
                store.GetValue(&PHYSICAL_SPEAKERS)?,
                store.GetValue(&FULL_RANGE_SPEAKERS)?,
            )
        };
        let physical = propvariant_u32(&physical_value)?;
        let full_range = propvariant_u32(&full_range_value)?;
        Ok(SpeakerLayout {
            physical,
            full_range,
        })
    }
    /// Restores both `PKEY_AudioEndpoint_PhysicalSpeakers` and
    /// `PKEY_AudioEndpoint_FullRangeSpeakers` to their exact prior states: `Some(v)` writes
    /// `VT_UI4(v)`, and `None` writes `VT_EMPTY` to delete the property key.
    pub(super) fn restore_speaker_layout(&self, id: &str, layout: SpeakerLayout) -> Result<()> {
        let physical = speaker_propvariant(layout.physical);
        let full_range = speaker_propvariant(layout.full_range);
        let device = endpoint(id)?;
        // SAFETY: COM is initialised by the caller; VT_UI4 and VT_EMPTY PROPVARIANTs own no
        // heap memory and outlive SetValue, which copies them.
        unsafe {
            let store = device.OpenPropertyStore(STGM_READWRITE)?;
            store.SetValue(&PHYSICAL_SPEAKERS, &physical)?;
            store.SetValue(&FULL_RANGE_SPEAKERS, &full_range)?;
            store.Commit()?;
        }
        Ok(())
    }
    /// Sets the endpoint's speaker layout (`PKEY_AudioEndpoint_PhysicalSpeakers`) and full-range
    /// mask (`PKEY_AudioEndpoint_FullRangeSpeakers`) to match `mask`, as "Configure speakers" does.
    pub(super) fn set_speakers(&self, id: &str, mask: u32) -> Result<()> {
        self.restore_speaker_layout(
            id,
            SpeakerLayout {
                physical: Some(mask),
                full_range: Some(full_range_mask(mask)),
            },
        )
    }
}

/// Builds a `VT_UI4(v)` or `VT_EMPTY` `PROPVARIANT` for audio endpoint speaker keys.
fn speaker_propvariant(value: Option<u32>) -> PROPVARIANT {
    use windows::Win32::System::Variant::{VT_EMPTY, VT_UI4};
    match value {
        Some(v) => PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_UI4,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { ulVal: v },
                }),
            },
        },
        None => PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_EMPTY,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { ulVal: 0 },
                }),
            },
        },
    }
}

/// Extracts an optional `u32` speaker mask from a `PROPVARIANT` without calling
/// `PropVariantToUInt32` (which coerces `VT_EMPTY` to `Ok(0)`, corrupting unset speaker
/// keys into `Some(0)`). Returns `Ok(None)` for `VT_EMPTY`, `Ok(Some(v))` for `VT_UI4(v)`,
/// and an error for any unexpected variant type.
fn propvariant_u32(prop: &PROPVARIANT) -> Result<Option<u32>> {
    use windows::Win32::System::Variant::{VT_EMPTY, VT_UI4};
    // SAFETY: `PROPVARIANT` always carries a valid `vt` discriminant, and `ulVal` is read
    // only after confirming `vt == VT_UI4`.
    unsafe {
        let inner = &*prop.Anonymous.Anonymous;
        match inner.vt {
            VT_EMPTY => Ok(None),
            VT_UI4 => Ok(Some(inner.Anonymous.ulVal)),
            other => bail!("unexpected audio speaker property variant type {}", other.0),
        }
    }
}

/// Validates a persisted `WAVEFORMATEX` blob (`header + cbSize <= bytes.len() <= 4096`,
/// and full `WAVEFORMATEXTENSIBLE` room when `wFormatTag == 65534`) and copies it into
/// natively `u64`-aligned storage for COM `SetDeviceFormat`.
pub(super) fn validate_format_bytes(bytes: &[u8]) -> Result<Vec<u64>> {
    if bytes.len() < size_of::<WAVEFORMATEX>() || bytes.len() > 4096 {
        bail!("invalid saved audio format");
    }
    // SAFETY: `bytes.len() >= size_of::<WAVEFORMATEX>()` was just checked, and the read is unaligned.
    let header = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<WAVEFORMATEX>()) };
    let Some(total) = size_of::<WAVEFORMATEX>().checked_add(usize::from(header.cbSize)) else {
        bail!("invalid saved audio format");
    };
    if total > bytes.len()
        || (header.wFormatTag == 65534 && total < size_of::<WAVEFORMATEXTENSIBLE>())
    {
        bail!("invalid saved audio format");
    }
    // Stored format bytes need native alignment when passed back to COM.
    let mut storage = vec![0u64; total.div_ceil(8)];
    // SAFETY: `storage` is u64-aligned for `total` bytes, and `total <= bytes.len()`.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), storage.as_mut_ptr().cast(), total);
    }
    Ok(storage)
}

/// The default playback endpoints for console, multimedia and
/// communications.
pub(crate) fn defaults() -> Result<[Option<String>; 3]> {
    defaults_for(eRender)
}
pub(super) fn defaults_for(flow: EDataFlow) -> Result<[Option<String>; 3]> {
    let enumerator = enumerator()?;
    // SAFETY: `enumerator` is a live interface and device_id only needs a live IMMDevice.
    Ok(ROLES.map(|role| unsafe {
        enumerator
            .GetDefaultAudioEndpoint(flow, role)
            .ok()
            .and_then(|d| device_id(&d).ok())
    }))
}
/// Playback and recording endpoints, to tell the host's own apart and to name
/// devices in the log. Empty where they cannot be listed: a restore still runs.
pub(super) fn all_endpoints() -> Vec<Endpoint> {
    let render = endpoints_for(eRender).unwrap_or_default();
    all_endpoints_with_render(&render)
}
/// Combines already-enumerated playback endpoints with active recording endpoints,
/// avoiding a redundant `eRender` COM enumeration during audio acquisition.
pub(super) fn all_endpoints_with_render(render: &[Endpoint]) -> Vec<Endpoint> {
    let mut all = render.to_vec();
    all.extend(endpoints_for(eCapture).unwrap_or_default());
    all
}
/// Steam Streaming Speakers and both sides of Steam Streaming Microphone: never
/// a device to restore, for any role or direction.
pub(super) fn host_owned(all: &[Endpoint], id: &str) -> bool {
    all.iter().any(|endpoint| {
        endpoint.id.eq_ignore_ascii_case(id)
            && butterpollo_media_policy::audio_defaults::host_owned(
                &endpoint.name,
                &endpoint.adapter,
            )
    })
}
pub(super) fn device_name(all: &[Endpoint], id: Option<&str>) -> String {
    let Some(id) = id else {
        return "none".into();
    };
    all.iter()
        .find(|endpoint| endpoint.id.eq_ignore_ascii_case(id))
        .map_or_else(|| id.to_string(), |endpoint| endpoint.name.clone())
}
pub(super) fn device_names(all: &[Endpoint], defaults: &[Option<String>; 3]) -> String {
    defaults
        .iter()
        .map(|id| device_name(all, id.as_deref()))
        .collect::<Vec<_>>()
        .join(" | ")
}
/// An endpoint by ID, friendly name, description or adapter name, in that
/// order, as Vibepollo matches audio_sink and virtual_sink.
pub(crate) fn find<'a>(endpoints: &'a [Endpoint], requested: &str) -> Option<&'a Endpoint> {
    let requested = requested.trim();
    let fields: [fn(&Endpoint) -> &str; 4] =
        [|e| &e.id, |e| &e.name, |e| &e.description, |e| &e.adapter];
    fields.iter().find_map(|field| {
        endpoints
            .iter()
            .find(|endpoint| field(endpoint).eq_ignore_ascii_case(requested))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Variant::VT_I4;

    #[test]
    fn propvariant_u32_distinguishes_vt_empty_from_vt_ui4_zero_and_masks() -> Result<()> {
        assert_eq!(propvariant_u32(&speaker_propvariant(None))?, None);
        assert_eq!(propvariant_u32(&PROPVARIANT::default())?, None);
        assert_eq!(propvariant_u32(&speaker_propvariant(Some(0)))?, Some(0));
        assert_eq!(
            propvariant_u32(&speaker_propvariant(Some(0x63f)))?,
            Some(0x63f)
        );
        let unexpected = PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_I4,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { lVal: 3 },
                }),
            },
        };
        assert!(propvariant_u32(&unexpected).is_err());
        Ok(())
    }
}
