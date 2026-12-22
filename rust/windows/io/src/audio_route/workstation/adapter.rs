//! Console-only Plug and Play evidence for virtual speakers grouped with the
//! computer itself. This identifies a candidate for
//! local playback diagnostics. It says nothing about audio leakage or exclusivity.

use super::{DeviceRecord, DirectionSnapshot};
use std::collections::BTreeMap;
use windows::{
    Win32::{
        Devices::{
            DeviceAndDriverInstallation::{
                CM_DEVNODE_STATUS_FLAGS, CM_Get_DevNode_PropertyW, CM_Get_DevNode_Status,
                CM_Get_Parent, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CM_PROB, CR_SUCCESS,
                DN_HAS_PROBLEM, DN_STARTED, GUID_DEVCLASS_MEDIA,
            },
            Properties::{
                DEVPKEY_Device_ClassGuid, DEVPKEY_Device_ContainerId,
                DEVPKEY_Device_DriverProvider, DEVPKEY_Device_HardwareIds,
                DEVPKEY_Device_InstanceId, DEVPKEY_Device_Service, DEVPROP_TYPE_GUID,
                DEVPROP_TYPE_STRING, DEVPROP_TYPE_STRING_LIST, DEVPROPTYPE,
            },
        },
        Foundation::DEVPROPKEY,
    },
    core::{GUID, PCWSTR},
};

const ENDPOINT_CLASS: GUID = GUID::from_u128(0xc166523c_fe0c_4a94_a586_f1a80cfbbf3e);
const SPEAKERS: &str = "SteamStreamingSpeakers";

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Computer {
    container: String,
    devices: BTreeMap<String, Adapter>,
}

#[derive(Clone, PartialEq, Eq)]
struct Adapter {
    instance: String,
    service: String,
    speakers: bool,
}

impl Computer {
    pub(super) fn observe(render: &DirectionSnapshot, capture: &DirectionSnapshot) -> Option<Self> {
        // Ask Configuration Manager for the actual local root instead of
        // treating an arbitrary repeated GUID as the computer container.
        let mut root = 0;
        // SAFETY: null selects the local machine root. The output lives through the call.
        if unsafe { CM_Locate_DevNodeW(&mut root, PCWSTR::null(), CM_LOCATE_DEVNODE_NORMAL) }
            != CR_SUCCESS
        {
            return None;
        }
        let container = guid(root, &DEVPKEY_Device_ContainerId)?;
        if container == GUID::zeroed() {
            return None;
        }
        let id = format!("{container:?}").to_ascii_lowercase();
        let grouped = |e: &&DeviceRecord| {
            e.container_id
                .as_deref()
                .is_some_and(|x| x.eq_ignore_ascii_case(&id))
        };
        if !render
            .endpoints
            .iter()
            .filter(grouped)
            .any(|e| e.virtual_hint)
        {
            return None;
        }
        let mut devices = BTreeMap::new();
        for endpoint in render
            .endpoints
            .iter()
            .chain(&capture.endpoints)
            .filter(grouped)
        {
            let driver = adapter(root, container, &endpoint.endpoint_id)?;
            if devices
                .insert(endpoint.endpoint_id.to_ascii_lowercase(), driver)
                .is_some()
            {
                return None;
            }
        }
        Some(Self {
            container: id,
            devices,
        })
    }

    pub(super) fn is_speaker(&self, id: &str) -> bool {
        self.devices.get(id).is_some_and(|driver| driver.speakers)
    }

    /// The candidate must be alone on its driver even across directions.
    /// No exception for another device sharing a physical container.
    pub(super) fn separate_speakers(&self, container: &str, output: &str, sibling: &str) -> bool {
        let Some(a) = self.devices.get(output) else {
            return false;
        };
        let Some(b) = self.devices.get(&sibling.to_ascii_lowercase()) else {
            return false;
        };
        self.container == container
            && a.speakers
            && !b.speakers
            && !a.instance.eq_ignore_ascii_case(&b.instance)
            && !a.service.eq_ignore_ascii_case(&b.service)
    }
}

fn adapter(root: u32, container: GUID, endpoint: &str) -> Option<Adapter> {
    // Use this mapping only when the present devnode reports the exact
    // instance and the same container as Core Audio. No name-based search.
    let id = format!(r"SWD\MMDEVAPI\{endpoint}");
    let wide: Vec<_> = id.encode_utf16().chain([0]).collect();
    let mut node = 0;
    // SAFETY: wide is NUL-terminated and node is a valid out parameter.
    if unsafe { CM_Locate_DevNodeW(&mut node, PCWSTR(wide.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) }
        != CR_SUCCESS
        || !started(node)
        || guid(node, &DEVPKEY_Device_ClassGuid)? != ENDPOINT_CLASS
        || guid(node, &DEVPKEY_Device_ContainerId)? != container
        || !text(node, &DEVPKEY_Device_InstanceId)?.eq_ignore_ascii_case(&id)
    {
        return None;
    }
    let driver = parent(node)?;
    if !started(driver)
        || guid(driver, &DEVPKEY_Device_ClassGuid)? != GUID_DEVCLASS_MEDIA
        || guid(driver, &DEVPKEY_Device_ContainerId)? != container
    {
        return None;
    }
    let instance = text(driver, &DEVPKEY_Device_InstanceId)?;
    let service = text(driver, &DEVPKEY_Device_Service)?;
    let speakers = service.eq_ignore_ascii_case(SPEAKERS)
        && parent(driver)? == root
        && text(driver, &DEVPKEY_Device_DriverProvider)?.eq_ignore_ascii_case("Valve Corporation")
        && text(driver, &DEVPKEY_Device_HardwareIds)?
            .eq_ignore_ascii_case(r"ROOT\SteamStreamingSpeakers");
    Some(Adapter {
        instance,
        service,
        speakers,
    })
}

fn started(node: u32) -> bool {
    let mut state = CM_DEVNODE_STATUS_FLAGS::default();
    let mut problem = CM_PROB::default();
    // SAFETY: both outputs are live locals. No handles are retained.
    unsafe {
        CM_Get_DevNode_Status(&mut state, &mut problem, node, 0) == CR_SUCCESS
            && state.contains(DN_STARTED)
            && !state.contains(DN_HAS_PROBLEM)
            && problem.0 == 0
    }
}

fn parent(node: u32) -> Option<u32> {
    let mut parent = 0;
    // SAFETY: parent is a writable local for the duration of this call.
    (unsafe { CM_Get_Parent(&mut parent, node, 0) } == CR_SUCCESS).then_some(parent)
}

fn guid(node: u32, key: &DEVPROPKEY) -> Option<GUID> {
    let mut value = GUID::zeroed();
    let mut kind = DEVPROPTYPE::default();
    let mut len = size_of::<GUID>() as u32;
    // SAFETY: the initialized GUID provides exactly len writable bytes.
    let status = unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            key,
            &mut kind,
            Some(std::ptr::addr_of_mut!(value).cast()),
            &mut len,
            0,
        )
    };
    (status == CR_SUCCESS && kind == DEVPROP_TYPE_GUID && len as usize == size_of::<GUID>())
        .then_some(value)
}

fn text(node: u32, key: &DEVPROPKEY) -> Option<String> {
    let mut value = [0u16; 512];
    let mut kind = DEVPROPTYPE::default();
    let mut len = size_of_val(&value) as u32;
    // SAFETY: value provides len bytes. The returned size and type are checked before decoding.
    let status = unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            key,
            &mut kind,
            Some(value.as_mut_ptr().cast()),
            &mut len,
            0,
        )
    };
    if status != CR_SUCCESS || !len.is_multiple_of(2) {
        return None;
    }
    let units = value.get(..len as usize / 2)?;
    // The known driver has exactly one hardware ID. Refuse ambiguous lists.
    let units = if *key == DEVPKEY_Device_HardwareIds && kind == DEVPROP_TYPE_STRING_LIST {
        units.strip_suffix(&[0, 0])?
    } else if *key != DEVPKEY_Device_HardwareIds && kind == DEVPROP_TYPE_STRING {
        units.strip_suffix(&[0])?
    } else {
        return None;
    };
    if units.is_empty() || units.contains(&0) {
        return None;
    }
    let value = String::from_utf16(units).ok()?;
    (value.trim() == value).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::super::{PinCore, PinRefusal, RouteChecks, Snapshot, tests::valid_snapshot};
    use super::*;

    fn computer_group() -> Snapshot {
        let mut s = valid_snapshot();
        let mut devices = BTreeMap::new();
        for (endpoint, speakers) in [
            (&mut s.render.endpoints[1], true),
            (&mut s.capture.endpoints[1], false),
        ] {
            endpoint.container_id = Some("COMPUTER".into());
            let service = if speakers { SPEAKERS } else { "recording" };
            devices.insert(
                endpoint.endpoint_id.to_ascii_lowercase(),
                Adapter {
                    instance: format!("device-{service}"),
                    service: service.into(),
                    speakers,
                },
            );
        }
        s.computer = Some(Computer {
            container: "computer".into(),
            devices,
        });
        s
    }

    #[test]
    fn only_dedicated_speakers_qualify_for_the_computer_playback_check() {
        let original = computer_group();
        let routes = RouteChecks::assess(&original);
        assert!(routes.playback.is_ok());
        assert_eq!(routes.duplex, Err(PinRefusal::SharedContainer));
        for change in 0..7 {
            let mut s = original.clone();
            let id = s.render.endpoints[1].endpoint_id.to_ascii_lowercase();
            let host = s.computer.as_mut().unwrap();
            let other = host.devices.get_mut("capture-virtual").unwrap();
            match change {
                0 => other.instance = format!("device-{SPEAKERS}").to_uppercase(),
                1 => other.service = SPEAKERS.to_ascii_lowercase(),
                2 => other.speakers = true,
                3 => host.devices.get_mut(&id).unwrap().speakers = false,
                4 => {
                    host.devices.remove("capture-virtual");
                }
                5 => host.container = "physical".into(),
                _ => s.computer = None,
            }
            assert_eq!(
                RouteChecks::assess(&s).playback,
                Err(PinRefusal::SharedContainer)
            );
        }
        let mut s = original;
        s.capture.defaults[1] = Some("capture-virtual".into());
        assert_eq!(
            RouteChecks::assess(&s).playback,
            Err(PinRefusal::DefaultContainer)
        );
        s.render.defaults[0] = Some(s.render.endpoints[1].endpoint_id.clone());
        assert_eq!(
            RouteChecks::assess(&s).playback,
            Err(PinRefusal::DefaultOutput)
        );
    }

    #[test]
    fn even_a_distinct_replacement_adapter_permanently_retires_the_pin() {
        let initial = computer_group();
        let mut changed = initial.clone();
        let mut pin = PinCore::playback(initial.clone(), 0).unwrap();
        pin.verify(&initial, 0).unwrap();
        changed
            .computer
            .as_mut()
            .unwrap()
            .devices
            .get_mut("capture-virtual")
            .unwrap()
            .instance = "replaced".into();
        assert!(RouteChecks::assess(&changed).playback.is_ok());
        assert!(pin.verify(&changed, 0).is_err());
        assert!(pin.verify(&initial, 0).is_err());
    }
}

/// Separate opt-in hardware check. No tone, recording, default endpoint
/// lookup or audio-policy change. Never reached by the read-only inventory.
#[test]
#[ignore = "requires an idle interactive console with dedicated nondefault virtual speakers"]
fn silent_buffer_on_pinned_output() -> anyhow::Result<()> {
    use super::PlaybackCandidate;
    use anyhow::ensure;
    let console = crate::process::current_session()?;
    ensure!(console != 0 && console != u32::MAX && crate::process::console_session() == console);
    let pin = PlaybackCandidate::acquire()?;
    let binding = pin.speaker_binding()?;
    let id = binding.checked_id()?;
    super::silence::render(
        id,
        std::time::Duration::ZERO,
        |_| {},
        || {
            ensure!(crate::process::console_session() == console);
            pin.recheck()
        },
    )
}
