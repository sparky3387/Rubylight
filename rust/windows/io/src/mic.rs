//! Playback into Steam Streaming Microphone, the host end of a client's
//! microphone. What plays on its "Speakers (Steam Streaming Microphone)"
//! endpoint is recorded from "Microphone (Steam Streaming Microphone)" by
//! games and chat apps.
//!
//! The stream is shared-mode, event-driven, stereo 32-bit float at 48 kHz
//! with the mono microphone in both channels. Windows converts to whatever
//! format the endpoint is set to (`AUTOCONVERTPCM`); the driver passes that on
//! to the recording side unconverted, so the host first gives the endpoint the
//! recording side's format (`audio_route::match_steam_microphone_format`).
use anyhow::{Result, bail};
use butterpollo_session::mic::{Conceal, Playout, RATE};
use std::{sync::Mutex, time::Duration};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Media::Audio::*,
        System::{Com::*, Threading::*},
    },
    core::{GUID, PCWSTR},
};

struct OwnedEvent(HANDLE);

impl OwnedEvent {
    fn new() -> Result<Self> {
        // SAFETY: Null attributes and name create an unnamed auto-reset event owned by this guard
        // and closed exactly once in Drop.
        let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null())? };
        Ok(Self(handle))
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedEvent {
    fn drop(&mut self) {
        // SAFETY: `self.0` is owned by this guard and closed exactly once, here.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub struct Render {
    render: IAudioRenderClient,
    client: IAudioClient,
    /// Declared after `render` and `client` so COM releases `IAudioClient` (which retains the
    /// handle registered via `SetEventHandle`) before `OwnedEvent::drop` calls `CloseHandle`.
    event: OwnedEvent,
    /// Frames the device buffer holds, and plays per wake-up.
    buffer: usize,
    period: usize,
    scratch: Vec<f32>,
}
// SAFETY: the COM interfaces are free-threaded WASAPI objects and are used
// only through `&mut self` on the thread that owns the render.
unsafe impl Send for Render {}
impl Render {
    /// Opens the endpoint `id` and starts it playing silence.
    pub fn open(id: &str) -> Result<Self> {
        // Construct the event before `client` so any early error drops `client` (releasing
        // `IAudioClient`) before `OwnedEvent::drop` closes the Win32 handle.
        let event = OwnedEvent::new()?;
        // SAFETY: COM is initialised by the caller, `id` and `format` outlive the calls that read
        // them, and `event` outlives `client` on both normal drop and error unwind paths.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
            let device = enumerator.GetDevice(PCWSTR(wide.as_ptr()))?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mut default_period = 0;
            client.GetDevicePeriod(Some(&mut default_period), None)?;
            let format = WAVEFORMATEXTENSIBLE {
                Format: WAVEFORMATEX {
                    wFormatTag: 65534,
                    nChannels: 2,
                    nSamplesPerSec: RATE as u32,
                    nAvgBytesPerSec: RATE as u32 * 8,
                    nBlockAlign: 8,
                    wBitsPerSample: 32,
                    cbSize: 22,
                },
                Samples: WAVEFORMATEXTENSIBLE_0 {
                    wValidBitsPerSample: 32,
                },
                dwChannelMask: 3,
                SubFormat: GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71),
            };
            // Two device periods: the event fires each period, and
            // Playout::pull keeps at most two queued.
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                2 * default_period,
                0,
                (&raw const format).cast::<WAVEFORMATEX>(),
                None,
            )?;
            client.SetEventHandle(event.raw())?;
            let buffer = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            let period = (default_period.max(10_000) as usize * RATE / 10_000_000).max(1);
            let mut render = Self {
                render,
                client,
                event,
                buffer: buffer as usize,
                period,
                scratch: Vec::new(),
            };
            if render.buffer == 0 {
                bail!("Steam Streaming Microphone reported an empty buffer");
            }
            // Start with a period of silence so the first wake-up has time.
            render.fill(&mut Playout::default())?;
            render.client.Start()?;
            Ok(render)
        }
    }
    /// Frames played per wake-up.
    pub fn period(&self) -> usize {
        self.period
    }
    /// Waits for the device to want more, up to `timeout`.
    pub fn wait(&self, timeout: Duration) {
        // SAFETY: `self.event` is owned by this struct and remains valid until Drop.
        unsafe {
            let _ =
                WaitForSingleObject(self.event.raw(), timeout.as_millis().clamp(1, 1000) as u32);
        }
    }
    /// Moves what the device has room for from `playout`, adding silence
    /// only when it would otherwise run dry (which `playout` counts as an
    /// underrun). Returns the samples written.
    pub fn fill(&mut self, playout: &mut Playout) -> Result<usize> {
        self.write(|buffer, padding, period, out| playout.pull(buffer, padding, period, out))
    }
    /// [`Self::fill`] from a playout shared with the thread that feeds it,
    /// with `conceal` filling a dry spell instead of silence
    /// ([`Playout::pull_concealing`]). The playout is locked for the pull
    /// only, not across the device calls.
    pub fn fill_concealing(
        &mut self,
        playout: &Mutex<Playout>,
        conceal: &mut Conceal,
    ) -> Result<usize> {
        self.write(|buffer, padding, period, out| {
            let mut playout = playout.lock().unwrap();
            playout.pull_concealing(buffer, padding, period, out, conceal)
        })
    }
    /// One wake-up: `pull` gets the buffer size, the device's padding and
    /// period, and the scratch to fill, and returns the silence after it.
    fn write(
        &mut self,
        pull: impl FnOnce(usize, usize, usize, &mut Vec<f32>) -> usize,
    ) -> Result<usize> {
        // SAFETY: `self.client` and `self.render` are live and initialised, GetBuffer returns
        // room for `total` stereo float frames, and the buffer is released before returning.
        unsafe {
            let padding = self.client.GetCurrentPadding()? as usize;
            let silence = pull(self.buffer, padding, self.period, &mut self.scratch);
            let samples = self.scratch.len();
            let total = samples + silence;
            if total == 0 {
                return Ok(0);
            }
            let data = self.render.GetBuffer(total as u32)?.cast::<[f32; 2]>();
            if data.is_null() {
                bail!("WASAPI GetBuffer returned null pointer");
            }
            let frames = std::slice::from_raw_parts_mut(data, total);
            for (frame, &sample) in frames.iter_mut().zip(&self.scratch[..samples]) {
                *frame = [sample; 2];
            }
            frames[samples..].fill([0.; 2]);
            let flags = if samples == 0 {
                AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
            } else {
                0
            };
            self.render.ReleaseBuffer(total as u32, flags)?;
            Ok(samples)
        }
    }
}
impl Drop for Render {
    fn drop(&mut self) {
        // SAFETY: `self.client` stays alive until its field drops after this method; `self.event`
        // is declared after `render` and `client` so `IAudioClient` releases before `CloseHandle`.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};

    #[test]
    fn owned_event_signals_auto_resets_and_closes_cleanly() -> Result<()> {
        let event = OwnedEvent::new()?;
        // SAFETY: `event` owns the handle for the duration of these queries.
        unsafe {
            assert_eq!(WaitForSingleObject(event.raw(), 0), WAIT_TIMEOUT);
            SetEvent(event.raw())?;
            assert_eq!(WaitForSingleObject(event.raw(), 0), WAIT_OBJECT_0);
            // Auto-reset event returns to unsignaled after WaitForSingleObject consumes it.
            assert_eq!(WaitForSingleObject(event.raw(), 0), WAIT_TIMEOUT);
        }
        drop(event);
        Ok(())
    }

    #[test]
    fn render_declares_event_after_wasapi_clients() {
        // `Render`'s field order guarantees `render` and `client` drop before `OwnedEvent` closes
        // the handle registered via `IAudioClient::SetEventHandle`.
        let src = include_str!("mic.rs");
        let struct_body = src
            .split("pub struct Render {")
            .nth(1)
            .and_then(|s| s.split('}').next())
            .expect("Render struct definition");
        let render_pos = struct_body.find("render: IAudioRenderClient").unwrap();
        let client_pos = struct_body.find("client: IAudioClient").unwrap();
        let event_pos = struct_body.find("event: OwnedEvent").unwrap();
        assert!(render_pos < event_pos && client_pos < event_pos);
        let drop_body = src
            .split("impl Drop for Render {")
            .nth(1)
            .and_then(|s| s.split("\n}").next())
            .expect("Render Drop impl");
        let drop_code: String = drop_body
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !drop_code.contains("CloseHandle"),
            "Render::drop must not close the event before IAudioClient drops"
        );
    }
}
