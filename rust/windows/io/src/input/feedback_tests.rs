use super::super::native_touch_tests::{hid_paths, new_hid, wait_removed};
use super::*;
use anyhow::{Context, ensure};
use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::Win32::Storage::FileSystem::WriteFile;

/// #74: without ViGEmBus the chosen pad fails and says what to do; no VHF pad
/// stands in, which the tool it was chosen for wouldn't see either.
#[test]
fn a_chosen_vigem_pad_without_its_driver_says_what_to_install() {
    let Err(error) = Backend::vigem(
        Err(anyhow::anyhow!("ViGEmBus is not installed")),
        VIGEM_X360,
    ) else {
        panic!("a backend without its driver");
    };
    let message = unavailable(&error);
    assert!(message.starts_with("Xbox 360 (ViGEmBus)"), "{message}");
    assert!(message.contains("ViGEmBus is not installed"), "{message}");
    assert!(message.contains("nefarius/ViGEmBus/releases"), "{message}");
    assert!(
        message.contains("choose another controller type"),
        "{message}"
    );
    assert!(!message.contains("Rubylight setup"), "{message}");
    // #108: the DualShock 4 names itself.
    let Err(error) = Backend::vigem(Err(anyhow::anyhow!("no bus")), VIGEM_DS4) else {
        panic!("a backend without its driver");
    };
    let message = unavailable(&error);
    assert!(message.starts_with("DualShock 4 (ViGEmBus)"), "{message}");
    assert!(message.contains("nefarius/ViGEmBus/releases"), "{message}");
    // Setup does bring the other driver.
    let message = unavailable(&anyhow::anyhow!("no interface"));
    assert!(message.contains("no interface"), "{message}");
    assert!(message.contains("Rubylight setup"), "{message}");
    // A recorded installation problem takes precedence for VHF, while ViGEmBus keeps its own text.
    assert_eq!(
        unavailable_text(
            &anyhow::anyhow!("no interface"),
            Some("Smart App Control is on".into())
        ),
        "Smart App Control is on"
    );
    assert!(
        unavailable_text(&error, Some("Smart App Control is on".into()))
            .starts_with("DualShock 4 (ViGEmBus)")
    );
}

#[test]
fn only_an_empty_feedback_queue_is_not_a_poll_failure() {
    assert!(
        decode_feedback(Err(ERROR_NO_MORE_ITEMS.into()))
            .unwrap()
            .is_none()
    );
    for code in [
        ERROR_ACCESS_DENIED,
        ERROR_NOT_READY,
        ERROR_DEVICE_NOT_CONNECTED,
        ERROR_INVALID_PARAMETER,
        ERROR_INSUFFICIENT_BUFFER,
        ERROR_NOT_SUPPORTED,
    ] {
        let error = decode_feedback(Err(code.into())).unwrap_err();
        assert_eq!(
            error.downcast_ref::<windows::core::Error>().unwrap().code(),
            code.to_hresult()
        );
    }
}

/// #138: ERROR_INVALID_HANDLE from the VHF driver means it refused the host's
/// handle, so the USB/IP profiles' placeholder, which has none, answers with
/// another error and never makes the gamepad thread reopen the driver.
#[test]
fn only_the_driver_refusing_its_handle_is_a_lost_driver() {
    let mut placeholder = Backend::Vhf(None);
    let error = placeholder.ioctl(0x803, &[], 0).unwrap_err();
    assert_ne!(error.code(), E_HANDLE);
    assert_eq!(error.code(), ERROR_NOT_SUPPORTED.to_hresult());
    let error = placeholder.submit(0, 0, 0, 0, &[0; 4]).unwrap_err();
    assert!(!driver_lost(&error), "{error:#}");
    let error = placeholder.plug(0, 4).unwrap_err();
    assert!(!driver_lost(&error), "{error:#}");
    // The driver's own answer to a poll on a handle it no longer knows.
    let error = decode_feedback(Err(E_HANDLE.into())).unwrap_err();
    assert!(driver_lost(&error), "{error:#}");
    assert_eq!(
        error.downcast_ref::<windows::core::Error>().unwrap().code(),
        E_HANDLE
    );
    // #138: create_controller (0x801) returning ERROR_NO_MORE_ITEMS (0x80070103) also marks
    // the handle lost so the thread closes it and reopens cleanly without hammering all slots.
    let no_more_plug = plug_error(ERROR_NO_MORE_ITEMS.into());
    assert!(driver_lost(&no_more_plug), "{no_more_plug:#}");
    assert_eq!(
        no_more_plug
            .downcast_ref::<windows::core::Error>()
            .unwrap()
            .code(),
        ERROR_NO_MORE_ITEMS.to_hresult()
    );
    assert!(driver_lost(&plug_error(E_HANDLE.into())));
    // #310: ERROR_DRIVER_PROCESS_TERMINATED (0x8007050B) means WUDFHost.exe crashed;
    // both regular IOCTLs and create_controller must treat it as a lost driver handle.
    let crashed = driver_error(ERROR_DRIVER_PROCESS_TERMINATED.into());
    assert!(driver_lost(&crashed), "{crashed:#}");
    assert_eq!(
        crashed
            .downcast_ref::<windows::core::Error>()
            .unwrap()
            .code(),
        ERROR_DRIVER_PROCESS_TERMINATED.to_hresult()
    );
    let crashed_feedback =
        decode_feedback(Err(ERROR_DRIVER_PROCESS_TERMINATED.into())).unwrap_err();
    assert!(driver_lost(&crashed_feedback), "{crashed_feedback:#}");
    let crashed_plug = plug_error(ERROR_DRIVER_PROCESS_TERMINATED.into());
    assert!(driver_lost(&crashed_plug), "{crashed_plug:#}");
    assert_eq!(
        crashed_plug
            .downcast_ref::<windows::core::Error>()
            .unwrap()
            .code(),
        ERROR_DRIVER_PROCESS_TERMINATED.to_hresult()
    );
    assert!(!driver_lost(&plug_error(ERROR_DEVICE_REMOVED.into())));
}

#[test]
fn vhf_battery_state_translates_moonlight_not_charging_and_full_codes() {
    use rubylight_vgamepad_proto::protocol::BatteryState;
    for (moonlight, expected) in [
        (0u8, BatteryState::Unknown),
        (1, BatteryState::NotPresent),
        (2, BatteryState::Discharging),
        (3, BatteryState::Charging),
        (4, BatteryState::NotCharging),
        (5, BatteryState::Full),
        (6, BatteryState::Unknown),
    ] {
        let translated = vhf_battery_state(moonlight);
        assert_eq!(
            BatteryState::from_raw(translated),
            expected,
            "moonlight state {moonlight} -> {translated}"
        );
    }
    assert_eq!(vhf_battery_state(4), 5);
    assert_eq!(vhf_battery_state(5), 4);
}

#[test]
fn pending_feedback_preserves_the_driver_kind_and_strengths() {
    for (kind, size) in [(4u16, 8u16), (5, 32)] {
        let mut packet = request(48, Some(15));
        packet.extend_from_slice(&kind.to_le_bytes());
        packet.extend_from_slice(&size.to_le_bytes());
        packet.extend_from_slice(&[0x00, 0x80, 0x00, 0x40]);
        packet.resize(48, 0);
        let expected = packet[16..16 + usize::from(size)].to_vec();
        assert_eq!(decode_feedback(Ok(packet)).unwrap(), Some((kind, expected)));
    }
    assert_eq!(decode_feedback(Ok(vec![0; 48])).unwrap(), None);
}

#[test]
fn stack_built_vhf_packets_match_wire_layout() {
    assert_eq!(header_with_slot(12, 7).as_slice(), request(12, Some(7)));

    let mut expected_plug = request(16, Some(3));
    expected_plug.extend_from_slice(&6u16.to_le_bytes());
    expected_plug.extend_from_slice(&0u16.to_le_bytes());
    assert_eq!(plug_packet(3, 6).as_slice(), expected_plug);

    let sticks = [i16::MIN, i16::MAX, -1234, 5678];
    let mut expected_submit = request(28, Some(2));
    expected_submit.extend_from_slice(&0x1234_5678u32.to_le_bytes());
    for stick in &sticks {
        expected_submit.extend_from_slice(&stick.to_le_bytes());
    }
    expected_submit.extend_from_slice(&[0xaa, 0x55, 0, 0]);
    assert_eq!(
        submit_packet(2, 0x1234_5678, 0xaa, 0x55, &sticks).as_slice(),
        expected_submit
    );

    let xyz = [1.5f32, -9.80665, 1e12];
    let mut expected_motion = request(28, Some(4));
    expected_motion.extend_from_slice(&[2, 0, 0, 0]);
    for f in &xyz {
        expected_motion.extend_from_slice(
            &((*f as f64 * 1000.).clamp(i32::MIN as f64, i32::MAX as f64) as i32).to_le_bytes(),
        );
    }
    assert_eq!(motion_packet(4, 2, &xyz).as_slice(), expected_motion);

    let mut expected_battery = request(16, Some(5));
    expected_battery.extend_from_slice(&[85, vhf_battery_state(4), 0, 0]);
    assert_eq!(battery_packet(5, 4, 85).as_slice(), expected_battery);
}

static HARDWARE: Mutex<()> = Mutex::new(());
const SLOT: u32 = 15;

fn idle_host() -> Result<()> {
    let timeout = Duration::from_secs(2);
    let mut stream = TcpStream::connect_timeout(&"127.0.0.1:47989".parse()?, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(
        b"GET /serverinfo HTTP/1.1\r\nHost: 127.0.0.1:47989\r\nConnection: close\r\n\r\n",
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    ensure!(response.starts_with("HTTP/1.1 200 "), "serverinfo failed");
    for name in ["RustHostSessionCount", "RustHostPendingSessionCount"] {
        let value = response
            .split_once(&format!("<{name}>"))
            .and_then(|(_, tail)| tail.split_once(&format!("</{name}>")))
            .map(|(value, _)| value);
        ensure!(
            value == Some("0"),
            "host is busy or {name} is missing: {value:?}"
        );
    }
    println!("serverinfo: sessions=0 pending=0");
    Ok(())
}

fn system_library(name: &str) -> Result<libloading::Library> {
    let system = std::env::var("SystemRoot").context("SystemRoot is missing")?;
    // SAFETY: Callers select Windows HID or XInput DLLs from System32; their loader
    // initialization/cleanup has no additional caller requirements, and Library owns the module.
    Ok(unsafe { libloading::Library::new(format!("{system}\\System32\\{name}"))? })
}

struct TestPad(Backend);
impl TestPad {
    fn plug(profile: u16) -> Result<Self> {
        idle_host()?;
        let (mut backend, _) = Backend::open(profile)?;
        // The driver refuses an occupied slot and ties ownership to this
        // handle. Never unplug or poll a slot unless our create succeeded.
        backend.plug(SLOT, profile)?;
        println!("created owned VHF profile={profile} slot={SLOT}");
        Ok(Self(backend))
    }
}
impl Drop for TestPad {
    fn drop(&mut self) {
        if let Err(error) = self.0.unplug(SLOT) {
            eprintln!("owned controller cleanup failed: {error:#}");
        }
    }
}

fn empty_queue(backend: &mut Backend) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    while backend.feedback(SLOT)?.is_some() {
        ensure!(Instant::now() < deadline, "feedback queue did not drain");
    }
    let raw = backend.ioctl(0x804, &request(12, Some(SLOT)), 48);
    println!("0x804 empty: {raw:?}");
    assert_eq!(raw.unwrap_err().code(), ERROR_NO_MORE_ITEMS.to_hresult());
    assert_eq!(backend.feedback(SLOT)?, None);
    Ok(())
}

fn rumble(backend: &mut Backend, kind: u16, low: u16, high: u16) -> Result<()> {
    let expected = [low.to_le_bytes(), high.to_le_bytes()].concat();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut last = None;
    loop {
        if let Some((received_kind, data)) = backend.feedback(SLOT)? {
            println!("0x804 pending: kind={received_kind} payload={data:02x?}");
            if received_kind == kind && data.starts_with(&expected) {
                assert_eq!(data.len(), if kind == 4 { 8 } else { 32 });
                return Ok(());
            }
            last = Some((received_kind, data));
        }
        ensure!(
            Instant::now() < deadline,
            "no rumble kind={kind} low={low:#06x} high={high:#06x}; last={last:?}"
        );
        std::thread::sleep(Duration::from_millis(8));
    }
}

#[test]
#[ignore = "creates VHF Xbox controllers and writes XInput vibration; requires an idle installed host and no existing XInput pads"]
fn xbox_rumble_reaches_feedback_from_xinput() -> Result<()> {
    let _serial = HARDWARE.lock().unwrap();
    let library = system_library("xinput1_4.dll")?;
    type GetState = unsafe extern "system" fn(u32, *mut [u32; 4]) -> u32;
    type SetState = unsafe extern "system" fn(u32, *const [u16; 2]) -> u32;
    // SAFETY: The signature matches XInputGetState: [u32; 4] has XINPUT_STATE's
    // 16-byte size and 4-byte alignment, and library outlives the symbol.
    let get: libloading::Symbol<GetState> = unsafe { library.get(b"XInputGetState\0")? };
    // SAFETY: The signature matches XInputSetState and its two-u16 XINPUT_VIBRATION
    // input; library remains loaded for every use of the symbol.
    let set: libloading::Symbol<SetState> = unsafe { library.get(b"XInputSetState\0")? };
    let connected = || {
        (0..4)
            // SAFETY: The index is in XInput's 0..4 range and the aligned, initialized
            // output has room for the entire XINPUT_STATE for this synchronous call.
            .filter(|&id| unsafe { get(id, &mut [0; 4]) } == ERROR_SUCCESS.0)
            .collect::<Vec<_>>()
    };
    for profile in [4, 3] {
        idle_host()?;
        ensure!(
            connected().is_empty(),
            "existing XInput pads; refusing to write vibration"
        );
        let mut pad = TestPad::plug(profile)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let index = loop {
            let indices = connected();
            ensure!(indices.len() <= 1, "ambiguous new XInput controllers");
            if let Some(index) = indices.first() {
                break *index;
            }
            ensure!(
                Instant::now() < deadline,
                "owned Xbox pad did not reach XInput"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        println!("profile={profile} XInput index={index}");
        empty_queue(&mut pad.0)?;
        // Full and zero strengths survive the HID percentage quantization.
        for strengths in [[u16::MAX, 0], [0, u16::MAX], [0, 0]] {
            idle_host()?;
            // SAFETY: index came from the 0..4 enumeration, and strengths has the
            // initialized XINPUT_VIBRATION layout and lives through the call.
            assert_eq!(unsafe { set(index, &strengths) }, ERROR_SUCCESS.0);
            println!("XInputSetState: {strengths:?}");
            rumble(&mut pad.0, 4, strengths[0], strengths[1])?;
        }
        empty_queue(&mut pad.0)?;
        drop(pad);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !connected().is_empty() {
            ensure!(
                Instant::now() < deadline,
                "owned XInput controller remained after drop"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        println!("profile={profile}: XInput rumble, stop and removal verified");
    }
    Ok(())
}

#[test]
#[ignore = "creates VHF DS4, DualSense and Switch Pro controllers and writes HID output; requires an idle installed host"]
fn hid_rumble_reaches_feedback_for_each_profile() -> Result<()> {
    let _serial = HARDWARE.lock().unwrap();
    let library = system_library("hid.dll")?;
    for (profile, vendor, product, size) in [
        (5, 0x054c, 0x09cc, 32),
        (6, 0x054c, 0x0ce6, 48),
        (7, 0x057e, 0x2009, 64),
    ] {
        idle_host()?;
        let before = hid_paths()?;
        let mut pad = TestPad::plug(profile)?;
        let (path, hid) = new_hid(
            &before,
            vendor,
            product,
            GENERIC_READ.0 | GENERIC_WRITE.0,
            &library,
        )?;
        empty_queue(&mut pad.0)?;
        for running in [true, false] {
            let mut output = vec![0; size];
            let (low, high) = match profile {
                5 => {
                    output[0] = 0x05;
                    output[1] = 0x01;
                    output[4] = if running { 0x40 } else { 0 };
                    output[5] = if running { 0x80 } else { 0 };
                    (0x8000, 0x4000)
                }
                6 => {
                    output[0] = 0x02;
                    output[1] = 0x03;
                    output[3] = if running { 0x40 } else { 0 };
                    output[4] = if running { 0x80 } else { 0 };
                    (0x8000, 0x4000)
                }
                7 => {
                    // Per-band HD rumble (SDL amplitude table, max across sides):
                    // left low-band index 100 (0x40 + 50 -> 65535), right high-band index 68 (68 << 1 -> 32861).
                    output[0] = 0x10;
                    output[5] = if running { 0x40 + 50 } else { 0x40 };
                    output[7] = if running { 68 << 1 } else { 0 };
                    output[9] = 0x40;
                    (65535, 32861)
                }
                _ => unreachable!(),
            };
            idle_host()?;
            let mut written = 0;
            // SAFETY: hid owns a synchronous write handle, and output and written
            // remain valid until WriteFile returns; the slice supplies its exact length.
            unsafe { WriteFile(hid.0, Some(&output), Some(&mut written), None)? };
            assert_eq!(written as usize, output.len());
            println!("profile={profile} HID WriteFile: {output:02x?}");
            rumble(
                &mut pad.0,
                5,
                if running { low } else { 0 },
                if running { high } else { 0 },
            )?;
        }
        empty_queue(&mut pad.0)?;
        drop(hid);
        drop(pad);
        wait_removed(&path)?;
        println!("profile={profile}: HID rumble, stop and removal verified");
    }
    Ok(())
}
