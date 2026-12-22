//! Unit test hub and shared fake backends for Windows audio routing.

use super::format::{
    Sample, align_speakers, apply_virtual_format_with_version, channel_mask, describe_format,
    fallback_channels, is_host_owned_virtual_sink_in, is_usable_virtual_format, virtual_format,
    virtual_format_version_matches, virtual_format_version_path, virtual_formats,
};
use super::journal::{
    RestoreBackend, originals, path, restore_with, restore_with_logging_lock, save_with,
};
use super::microphone::{
    check_matched, matching_playback_format, microphone_path, microphone_pending,
    restore_microphone_with, restore_microphone_with_endpoints, restore_saved_defaults, unity_cap,
};
use super::policy::{PolicyVtbl, SpeakerLayout, full_range_mask};
use super::steam_driver::{
    Defaults, STEAM_ENDPOINT_WAIT, SteamInf, SteamInstall, has_disabled_virtual_sink,
    multi_sz_utf16_bytes, needs_steam_speakers_install_with, restore_if_idle,
    restore_install_defaults, restore_when_inactive_with, steam_install_due, steam_speakers_with,
    wants_virtual_speakers,
};
use super::*;
use std::time::Duration;
use windows::{Win32::Media::Audio::*, core::GUID};

mod format_and_microphone;
mod restore;
mod route_lifecycle;
mod selection;
mod steam_driver;

fn device_format(channels: u16, rate: u32, sample: Sample, mask: u32) -> Vec<u8> {
    let mut bytes = virtual_format(usize::from(channels), sample, false);
    let (bits, _) = sample.bits();
    // SAFETY: virtual_format returns a whole WAVEFORMATEXTENSIBLE; the access is unaligned.
    unsafe {
        let format = bytes.as_mut_ptr().cast::<WAVEFORMATEXTENSIBLE>();
        let mut value = std::ptr::read_unaligned(format);
        value.Format.nSamplesPerSec = rate;
        value.Format.nAvgBytesPerSec = rate * u32::from(channels) * u32::from(bits / 8);
        value.dwChannelMask = mask;
        std::ptr::write_unaligned(format, value);
    }
    bytes
}

struct FakeFormatPolicy {
    current: std::cell::RefCell<Vec<u8>>,
    max_channels: usize,
    fail_set_format: std::cell::Cell<bool>,
    fail_restore_speaker_layout: std::cell::Cell<bool>,
    set_calls: std::cell::RefCell<Vec<usize>>,
    speakers: std::cell::RefCell<Option<u32>>,
    full_range_speakers: std::cell::RefCell<Option<u32>>,
    speaker_writes: std::cell::RefCell<Vec<u32>>,
    events: std::cell::RefCell<Vec<String>>,
}

impl FakeFormatPolicy {
    fn new(initial: Vec<u8>, max_channels: usize) -> Self {
        let initial_speakers = channel_mask(&initial);
        Self {
            current: std::cell::RefCell::new(initial),
            max_channels,
            fail_set_format: std::cell::Cell::new(false),
            fail_restore_speaker_layout: std::cell::Cell::new(false),
            set_calls: std::cell::RefCell::new(Vec::new()),
            speakers: std::cell::RefCell::new(initial_speakers),
            full_range_speakers: std::cell::RefCell::new(initial_speakers.map(full_range_mask)),
            speaker_writes: std::cell::RefCell::new(Vec::new()),
            events: std::cell::RefCell::new(Vec::new()),
        }
    }
}

impl FormatPolicy for FakeFormatPolicy {
    fn format(&self, _id: &str) -> Result<Vec<u8>> {
        Ok(self.current.borrow().clone())
    }
    fn set_format(&self, _id: &str, bytes: &[u8]) -> Result<()> {
        let ch = usize::from(sample_layout(bytes).0);
        self.set_calls.borrow_mut().push(ch);
        self.events.borrow_mut().push(format!("set_format:{ch}"));
        if self.fail_set_format.get() || ch > self.max_channels {
            bail!("{ch} channels rejected");
        }
        *self.current.borrow_mut() = bytes.to_vec();
        Ok(())
    }
    fn speaker_layout(&self, _id: &str) -> Result<SpeakerLayout> {
        Ok(SpeakerLayout {
            physical: *self.speakers.borrow(),
            full_range: *self.full_range_speakers.borrow(),
        })
    }
    fn set_speakers(&self, _id: &str, mask: u32) -> Result<()> {
        self.speaker_writes.borrow_mut().push(mask);
        self.events
            .borrow_mut()
            .push(format!("set_speakers:{mask:#x}"));
        *self.speakers.borrow_mut() = Some(mask);
        *self.full_range_speakers.borrow_mut() = Some(full_range_mask(mask));
        Ok(())
    }
    fn restore_speaker_layout(&self, _id: &str, layout: SpeakerLayout) -> Result<()> {
        self.events.borrow_mut().push(format!(
            "restore_speaker_layout:{:?}:{:?}",
            layout.physical.map(|m| format!("{m:#x}")),
            layout.full_range.map(|m| format!("{m:#x}"))
        ));
        if self.fail_restore_speaker_layout.get() {
            bail!("speaker property store write rejected");
        }
        *self.speakers.borrow_mut() = layout.physical;
        *self.full_range_speakers.borrow_mut() = layout.full_range;
        Ok(())
    }
}

fn steam_endpoint(id: &str) -> Endpoint {
    Endpoint {
        id: id.into(),
        name: "Speakers".into(),
        description: "Steam Streaming Speakers".into(),
        adapter: "Steam Streaming Speakers".into(),
        default: true,
        virtual_sink: true,
    }
}

struct FakeRestoreBackend {
    playback: Mutex<[Option<String>; 3]>,
    capture: Mutex<[Option<String>; 3]>,
    /// Endpoints that silently ignore SetDefaultEndpoint (return Ok(()) while
    /// leaving defaults unchanged, as Windows does for unplugged HDMI TVs).
    unplugged: Mutex<Vec<String>>,
}

impl RestoreBackend for FakeRestoreBackend {
    fn defaults_for(&self, flow: EDataFlow) -> Result<[Option<String>; 3]> {
        Ok(if flow == eRender {
            self.playback.lock().unwrap().clone()
        } else {
            self.capture.lock().unwrap().clone()
        })
    }
    fn set_default(&self, id: &str, role: ERole) -> Result<()> {
        if self.unplugged.lock().unwrap().iter().any(|u| u == id) {
            return Ok(());
        }
        let index = ROLES.iter().position(|r| *r == role).unwrap();
        let mut playback = self.playback.lock().unwrap();
        playback[index] = Some(id.to_owned());
        Ok(())
    }
    fn format(&self, _id: &str) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }
    fn set_format(&self, _id: &str, _format: &[u8]) -> Result<()> {
        Ok(())
    }
}

struct FormatTrackingRestoreBackend {
    playback: Mutex<[Option<String>; 3]>,
    capture: Mutex<[Option<String>; 3]>,
    missing: Mutex<Vec<String>>,
    unplugged: Mutex<Vec<String>>,
    current_format: Mutex<Vec<u8>>,
    fail_set_format: Mutex<bool>,
    format_reads: std::sync::atomic::AtomicUsize,
    set_format_calls: Mutex<Vec<(String, Vec<u8>)>>,
}

impl RestoreBackend for FormatTrackingRestoreBackend {
    fn defaults_for(&self, flow: EDataFlow) -> Result<[Option<String>; 3]> {
        Ok(if flow == eRender {
            self.playback.lock().unwrap().clone()
        } else {
            self.capture.lock().unwrap().clone()
        })
    }
    fn set_default(&self, id: &str, role: ERole) -> Result<()> {
        if self.missing.lock().unwrap().iter().any(|m| m == id) {
            bail!("Element not found. (0x80070490)");
        }
        if self.unplugged.lock().unwrap().iter().any(|u| u == id) {
            return Ok(());
        }
        let index = ROLES.iter().position(|r| *r == role).unwrap();
        self.playback.lock().unwrap()[index] = Some(id.to_owned());
        Ok(())
    }
    fn format(&self, _id: &str) -> Result<Vec<u8>> {
        self.format_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(self.current_format.lock().unwrap().clone())
    }
    fn set_format(&self, id: &str, format: &[u8]) -> Result<()> {
        self.set_format_calls
            .lock()
            .unwrap()
            .push((id.to_owned(), format.to_vec()));
        if *self.fail_set_format.lock().unwrap() {
            bail!("format switch rejected");
        }
        *self.current_format.lock().unwrap() = format.to_vec();
        Ok(())
    }
}

fn user_sink_endpoint(id: &str) -> Endpoint {
    Endpoint {
        id: id.into(),
        name: "VB-Audio Virtual Cable".into(),
        description: "CABLE Input".into(),
        adapter: "VB-Audio Virtual Cable".into(),
        default: false,
        virtual_sink: false,
    }
}
