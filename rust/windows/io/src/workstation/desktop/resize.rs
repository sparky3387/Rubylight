//! A size request goes to the originating RDP ActiveX control on its own
//! STA. It can change only that connection, never a Windows console display.
use super::*;
use crate::{
    ipc::WorkstationMedia,
    workstation::supervisor::service::{self, Envelope},
};
use std::sync::Mutex;

pub(in crate::workstation) type DisplayPipe = Arc<Mutex<DisplayServer>>;
pub(in crate::workstation) struct DisplayServer {
    pipe: WorkstationMedia,
    last: Option<(u64, u64)>,
}
impl DisplayServer {
    pub(in crate::workstation) fn attach(id: &str, pid: u32) -> Result<DisplayPipe> {
        Ok(Arc::new(Mutex::new(Self {
            pipe: WorkstationMedia::client(id, pid)?,
            last: None,
        })))
    }
}
impl Owner {
    pub(super) fn service_display(&mut self) -> Result<()> {
        let Some(pipe) = self.display.clone() else {
            return Ok(());
        };
        let mut server = pipe
            .lock()
            .map_err(|_| anyhow::anyhow!("display control unavailable"))?;
        let Some(bytes) = server.pipe.try_receive()? else {
            return Ok(());
        };
        let Envelope {
            generation,
            sequence,
            body: (session, width, height, scale, rotation),
        }: Envelope<(u32, u32, u32, u16, u32)> = serde_json::from_slice(&bytes)?;
        ensure!(
            generation != 0
                && sequence != 0
                && server
                    .last
                    .is_none_or(|(g, n)| g == generation && n < sequence)
        );
        server.last = Some((generation, sequence));
        let pair = self.check()?;
        ensure!(pair.child == session && session > 1 && session != pair.parent);
        let control = &self
            .connection
            .as_ref()
            .context("missing control")?
            .rdp
            .control;
        let applied = match resize(control, width, height, scale, rotation) {
            Ok(()) => true,
            Err(error) => {
                let hr = error
                    .chain()
                    .find_map(|c| c.downcast_ref::<windows::core::Error>())
                    .map(|e| e.code().0);
                tracing::warn!(
                    width,
                    height,
                    scale,
                    rotation,
                    hresult = ?hr,
                    "UpdateSessionDisplaySettings refused child resize"
                );
                false
            }
        };
        ensure!(self.check()? == pair);
        service::write(
            &server.pipe,
            &Envelope {
                generation,
                sequence,
                body: applied,
            },
        )
    }
}

/// Validate and pack `IMsRdpClient9::UpdateSessionDisplaySettings` arguments
/// in reverse order for `IDispatch::Invoke`:
/// `[deviceScaleFactor, desktopScaleFactor, orientation, physicalHeight,
///   physicalWidth, desktopHeight, desktopWidth]`.
fn display_settings_args(width: u32, height: u32, scale: u16, rotation: u32) -> Result<[u32; 7]> {
    ensure!(
        (200..=8192).contains(&width)
            && (200..=8192).contains(&height)
            && width.is_multiple_of(2)
            && match rotation {
                0 | 180 => width >= height,
                90 | 270 => height >= width,
                _ => false,
            }
            && (100..=500).contains(&scale)
    );
    // Give the virtual panel a nominal 96 dpi physical size within [10, 10000] mm.
    let mm = |pixels: u32| ((pixels * 254 + 480) / 960).clamp(10, 10_000);
    Ok([
        100,
        u32::from(scale),
        rotation,
        mm(height),
        mm(width),
        height,
        width,
    ])
}

fn resize(control: &IDispatch, width: u32, height: u32, scale: u16, rotation: u32) -> Result<()> {
    let raw = display_settings_args(width, height, scale, rotation)?;
    let name = wide("UpdateSessionDisplaySettings");
    let mut id = 0;
    // SAFETY: one live NUL-terminated name and one output DISPID.
    unsafe {
        control.GetIDsOfNames(&GUID::zeroed(), &PCWSTR(name.as_ptr()), 1, 0x0400, &mut id)?;
    }
    let mut values = raw.map(|n| {
        let mut v = VARIANT::default();
        // SAFETY: only the VT_UI4 member is initialized or read.
        unsafe {
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = VT_UI4;
            inner.Anonymous.ulVal = n;
        }
        v
    });
    let args = DISPPARAMS {
        rgvarg: values.as_mut_ptr(),
        cArgs: 7,
        ..Default::default()
    };
    // SAFETY: the variants contain only values and stay live for Invoke.
    unsafe {
        control.Invoke(
            id,
            &GUID::zeroed(),
            0x0400,
            DISPATCH_METHOD,
            &args,
            None,
            None,
            None,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_settings_args_match_ms_rdpedisp_for_landscape_and_portrait() {
        let landscape = display_settings_args(1600, 900, 125, 0).unwrap();
        assert_eq!(landscape, [100, 125, 0, 238, 423, 900, 1600]);

        let portrait = display_settings_args(900, 1600, 150, 90).unwrap();
        assert_eq!(portrait, [100, 150, 90, 423, 238, 1600, 900]);

        let portrait_flipped = display_settings_args(900, 1600, 150, 270).unwrap();
        assert_eq!(portrait_flipped, [100, 150, 270, 423, 238, 1600, 900]);

        // Mismatched orientation/dimensions, odd width, or invalid scale are refused.
        assert!(display_settings_args(900, 1600, 150, 0).is_err());
        assert!(display_settings_args(1600, 900, 150, 90).is_err());
        assert!(display_settings_args(901, 1600, 150, 90).is_err());
        assert!(display_settings_args(900, 1600, 501, 90).is_err());
        assert!(display_settings_args(900, 1600, 150, 45).is_err());
    }
}
