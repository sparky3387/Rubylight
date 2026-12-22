//! Registry-free mstscax plug-in, scoped to one limited owner process.
//! RDP callbacks never wait for the broker, the network or an authenticator.
use super::*;
use anyhow::Context;
use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{E_FAIL, E_NOINTERFACE, E_POINTER},
        System::{Com::CoCreateGuid, RemoteDesktop::*},
    },
    core::{BOOL, BSTR, GUID, Interface, OutRef, Ref, Result as WinResult, implement, s},
};

static IMAGE: OnceLock<&'static [u8]> = OnceLock::new();
static OWNER: OnceLock<Owner> = OnceLock::new();
pub fn set_companion(image: &'static [u8]) {
    let _ = IMAGE.set(image);
}

pub(in crate::workstation) fn attach(id: &str, host: u32, image_id: u128) -> Result<()> {
    ensure!(!crate::process::is_system() && !crate::process::elevated()?);
    let pipe = WorkstationMedia::client(id, host)?;
    ensure!(
        OWNER
            .set(Owner {
                pipe,
                image_id,
                registered: AtomicBool::new(false),
                state: Mutex::default()
            })
            .is_ok()
    );
    Ok(())
}

const STAGED_PREFIX: &str = "Rubylight-Work-";
const STAGED_SUFFIX: &str = ".dll";

fn is_staged_dll_name(name: &str) -> bool {
    let Some(hex) = name
        .strip_prefix(STAGED_PREFIX)
        .and_then(|rest| rest.strip_suffix(STAGED_SUFFIX))
    else {
        return false;
    };
    hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Best-effort startup sweep deleting orphaned `Rubylight-Work-<32-hex>.dll`
/// files left beside the executable after a crash or forced kill. Sharing
/// violations and permission errors from live helpers are ignored.
pub fn sweep_stale_staged_dlls(dir: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_staged_dll_name(name) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

// mstscax can hold its DLL reference until process exit, beyond STA
// teardown. The supervisor creates and owns this file until the limited
// owner is reaped. Neither a client nor the owner supplies a path.
fn path_for(id: u128) -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let path = exe.with_file_name(format!("{STAGED_PREFIX}{id:032x}{STAGED_SUFFIX}"));
    let name = path.to_str().context("invalid Work path")?;
    ensure!(path.is_absolute() && !name.starts_with(r"\\") && !name.contains([',', ';', '\0']));
    Ok(path)
}
pub(in crate::workstation) struct Staged {
    pub(in crate::workstation) id: u128,
    path: PathBuf,
}
impl Staged {
    pub(in crate::workstation) fn create() -> Result<Self> {
        ensure!(crate::process::is_system());
        let image = *IMAGE.get().context("missing Work companion")?;
        // SAFETY: CoCreateGuid returns a new GUID without any input pointers.
        let id = unsafe { CoCreateGuid()? }.to_u128();
        let path = path_for(id)?;
        if let Some(dir) = path.parent() {
            sweep_stale_staged_dlls(dir);
        }
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .share_mode(0)
            .open(&path)?;
        let staged = Self { id, path };
        let mut file = file;
        file.write_all(image)?;
        Ok(staged)
    }
}
impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
pub(in crate::workstation) struct Companion {
    _dll: libloading::Library,
    _pin: File,
    path: PathBuf,
}
impl Companion {
    pub(in crate::workstation) fn load() -> Result<Self> {
        ensure!(!crate::process::is_system() && !crate::process::elevated()?);
        let path = path_for(OWNER.get().context("missing owner")?.image_id)?;
        let image = *IMAGE.get().context("missing Work companion")?;
        // Reopen with deny-write/delete and compare the precise embedded
        // image before loading. No search of PATH or current directory.
        let mut pin = OpenOptions::new().read(true).share_mode(1).open(&path)?;
        let mut bytes = Vec::new();
        (&mut pin)
            .take(image.len() as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes == image);
        type Factory = unsafe extern "system" fn(*const c_void, *mut u32, *mut *mut c_void) -> i32;
        type Set = unsafe extern "system" fn(Factory) -> bool;
        // SAFETY: the pinned image and ABI are built together in host/build.rs.
        let dll = unsafe {
            let dll: libloading::Library = libloading::os::windows::Library::load_with_flags(
                &path,
                windows::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32.0,
            )?
            .into();
            ensure!(dll.get::<Set>(b"SetWorkstationFactory\0")?(factory));
            dll
        };
        Ok(Self {
            _dll: dll,
            _pin: pin,
            path,
        })
    }
    pub(in crate::workstation) fn path(&self) -> &str {
        self.path.to_str().expect("checked path")
    }
    pub(in crate::workstation) fn stop(&self) {
        if let Some(o) = OWNER.get() {
            o.stop()
        }
    }
    pub(in crate::workstation) fn ready(&self) -> Result<()> {
        let owner = OWNER.get().context("missing owner")?;
        ensure!(
            owner.registered.load(Ordering::Acquire),
            "WebAuthn listener unavailable"
        );
        send(&owner.pipe, &[&[READY]])
    }
    pub(in crate::workstation) fn pump(&self, verify: impl FnOnce() -> Result<()>) -> Result<()> {
        let owner = OWNER.get().context("missing owner")?;
        ensure!(owner.registered.load(Ordering::Acquire));
        let msg = owner.pipe.try_receive()?;
        if let Some(bytes) = &msg {
            ensure!(bytes.len() >= 17);
            if matches!(bytes[0], BIND | COMPLETE) {
                verify()?;
            }
        }
        let mut state = owner.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = &state.pending
            && Instant::now() >= p.until
        {
            let p = state.pending.take().unwrap();
            drop(state);
            p.cancel(owner);
            state = owner.state.lock().unwrap_or_else(|e| e.into_inner());
        }
        let Some(bytes) = msg else { return Ok(()) };
        let nonce = bytes[1..17].try_into()?;
        match bytes[0] {
            BIND if bytes.len() == 17 && state.nonce.is_none() => state.nonce = Some(nonce),
            STOP if bytes.len() == 17 => {
                if state.nonce == Some(nonce) {
                    state.nonce = None;
                    let p = state.pending.take();
                    drop(state);
                    if let Some(p) = p {
                        p.cancel(owner)
                    }
                }
            }
            COMPLETE if bytes.len() >= 37 => {
                if state
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.nonce == nonce && p.ceremony == bytes[17..33])
                {
                    let p = state.pending.take().unwrap();
                    drop(state);
                    if let Err(error) = p.channel.write(&bytes[33..]) {
                        tracing::debug!(
                            error = %format!("{error:#}"),
                            "Work security key DVC channel closed before COMPLETE write"
                        );
                    }
                }
            }
            _ => anyhow::bail!("invalid Work security key message"),
        }
        Ok(())
    }
}
impl Drop for Companion {
    fn drop(&mut self) {
        self.stop()
    }
}

struct Owner {
    image_id: u128,
    pipe: WorkstationMedia,
    registered: AtomicBool,
    state: Mutex<State>,
}
#[derive(Default)]
struct State {
    nonce: Option<Id>,
    pending: Option<Pending>,
}
impl Owner {
    fn stop(&self) {
        self.registered.store(false, Ordering::Release);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.nonce = None;
        let p = state.pending.take();
        drop(state);
        if let Some(p) = p {
            p.cancel(self)
        }
    }
}
struct Channel(IWTSVirtualChannel);
// SAFETY: Microsoft explicitly allows IWTSVirtualChannel methods on any
// thread (tsvirtualchannels.h, IWTSVirtualChannel). No other COM interface
// crosses from the callback into the STA.
unsafe impl Send for Channel {}
impl Channel {
    fn write(&self, data: &[u8]) -> WinResult<()> {
        // SAFETY: the framework copies this bounded buffer before returning.
        unsafe { self.0.Write(data, None) }
    }
}
struct Pending {
    channel: Channel,
    nonce: Id,
    ceremony: Id,
    cancellation: Id,
    until: Instant,
}
impl Pending {
    fn cancel(self, owner: &Owner) {
        let _ = self.channel.write(&CANCELLED.to_le_bytes());
        self.notify(owner);
    }
    fn notify(&self, owner: &Owner) {
        let _ = send(
            &owner.pipe,
            &[&[CANCEL], &self.nonce, &self.ceremony, &self.cancellation],
        );
    }
}

unsafe extern "system" fn factory(
    iid: *const c_void,
    count: *mut u32,
    objects: *mut *mut c_void,
) -> i32 {
    if iid.is_null() || count.is_null() {
        return E_POINTER.0;
    }
    // SAFETY: mstscax supplies the IID, an in/out count and, on its second
    // call, an array sized to that count. Transfer exactly one owned ref.
    unsafe {
        if *iid.cast::<GUID>() != IWTSPlugin::IID || OWNER.get().is_none() {
            return E_NOINTERFACE.0;
        }
        if !objects.is_null() {
            if *count == 0 {
                return E_POINTER.0;
            }
            let plugin: IWTSPlugin = Plugin {
                listener: Mutex::default(),
            }
            .into();
            *objects = plugin.into_raw();
        }
        *count = 1;
    }
    0
}

#[implement(IWTSPlugin)]
struct Plugin {
    listener: Mutex<Option<IWTSListener>>,
}
impl IWTSPlugin_Impl for Plugin_Impl {
    fn Initialize(&self, manager: Ref<IWTSVirtualChannelManager>) -> WinResult<()> {
        let callback: IWTSListenerCallback = Listener.into();
        // SAFETY: static NUL-terminated name and owned COM callback.
        let listener = unsafe {
            manager
                .ok()?
                .CreateListener(s!("WebAuthN_Channel"), 0, &callback)?
        };
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = Some(listener);
        OWNER
            .get()
            .ok_or(E_FAIL)?
            .registered
            .store(true, Ordering::Release);
        Ok(())
    }
    fn Connected(&self) -> WinResult<()> {
        Ok(())
    }
    fn Disconnected(&self, _: u32) -> WinResult<()> {
        OWNER.get().ok_or(E_FAIL)?.stop();
        Ok(())
    }
    fn Terminated(&self) -> WinResult<()> {
        self.Disconnected(0)
    }
}
#[implement(IWTSListenerCallback)]
struct Listener;
impl IWTSListenerCallback_Impl for Listener_Impl {
    fn OnNewChannelConnection(
        &self,
        channel: Ref<IWTSVirtualChannel>,
        _: &BSTR,
        accept: *mut BOOL,
        result: OutRef<IWTSVirtualChannelCallback>,
    ) -> WinResult<()> {
        if accept.is_null() {
            return Err(E_POINTER.into());
        }
        let callback: IWTSVirtualChannelCallback = Callback {
            channel: Mutex::new(Some(Channel(channel.ok()?.clone()))),
        }
        .into();
        result.write(Some(callback))?;
        // SAFETY: the listener's nonnull out pointer lives for this call.
        unsafe { *accept = BOOL(1) };
        Ok(())
    }
}
#[implement(IWTSVirtualChannelCallback)]
struct Callback {
    channel: Mutex<Option<Channel>>,
}
impl IWTSVirtualChannelCallback_Impl for Callback_Impl {
    fn OnDataReceived(&self, n: u32, data: *const u8) -> WinResult<()> {
        let owner = OWNER.get().ok_or(E_FAIL)?;
        let channel = Channel(
            self.channel
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .ok_or(E_FAIL)?
                .0
                .clone(),
        );
        let deny = || channel.write(&CANCELLED.to_le_bytes());
        if data.is_null() || !(1..=65536).contains(&n) || !owner.registered.load(Ordering::Acquire)
        {
            return deny();
        }
        // SAFETY: mstscax supplies n readable bytes for the callback lifetime.
        let data = unsafe { std::slice::from_raw_parts(data, n as usize) };
        match cbor::parse(data) {
            Some(cbor::Rpc::Query(v)) => channel.write(&[&[0u8; 4][..], &v.to_le_bytes()].concat()),
            Some(cbor::Rpc::Cancel(id)) => {
                let mut state = owner.state.lock().unwrap_or_else(|e| e.into_inner());
                let Some(p) = state.pending.take_if(|p| p.cancellation == id) else {
                    drop(state);
                    return deny();
                };
                drop(state);
                let ack = channel.write(&[0; 4]);
                p.cancel(owner);
                ack
            }
            Some(cbor::Rpc::Begin {
                cancellation,
                timeout,
                ctap,
            }) => {
                // SAFETY: random, opaque ceremony unrelated to transactionId.
                let ceremony = unsafe { CoCreateGuid()? }.to_u128().to_le_bytes();
                let mut state = owner.state.lock().unwrap_or_else(|e| e.into_inner());
                let Some(nonce) = state.nonce else {
                    drop(state);
                    return deny();
                };
                if state.pending.is_some()
                    || send(
                        &owner.pipe,
                        &[
                            &[REQUEST],
                            &nonce,
                            &ceremony,
                            &cancellation,
                            &timeout.to_le_bytes(),
                            &ctap,
                        ],
                    )
                    .is_err()
                {
                    drop(state);
                    return deny();
                }
                state.pending = Some(Pending {
                    channel,
                    nonce,
                    ceremony,
                    cancellation,
                    until: Instant::now() + Duration::from_millis(timeout.into()),
                });
                Ok(())
            }
            None => deny(),
        }
    }
    fn OnClose(&self) -> WinResult<()> {
        let owner = OWNER.get().ok_or(E_FAIL)?;
        let channel = self
            .channel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let pending = owner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending
            .take_if(|p| channel.as_ref().is_some_and(|c| c.0 == p.channel.0));
        if let Some(p) = pending {
            p.notify(owner)
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::sweep_stale_staged_dlls;
    use std::fs;

    #[test]
    fn sweep_removes_only_matching_stale_staged_dll_files() {
        let dir = tempfile::tempdir().unwrap();
        let stale_lower = dir
            .path()
            .join("Rubylight-Work-0123456789abcdef0123456789abcdef.dll");
        let stale_upper = dir
            .path()
            .join("Rubylight-Work-FEDCBA9876543210FEDCBA9876543210.dll");
        let wrong_len = dir.path().join("Rubylight-Work-0123.dll");
        let wrong_hex = dir
            .path()
            .join("Rubylight-Work-zzzz456789abcdef0123456789abcdef.dll");
        let wrong_ext = dir
            .path()
            .join("Rubylight-Work-0123456789abcdef0123456789abcdef.txt");
        let unrelated = dir.path().join("Rubylight.dll");
        let matching_dir = dir
            .path()
            .join("Rubylight-Work-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.dll");

        for file in [
            &stale_lower,
            &stale_upper,
            &wrong_len,
            &wrong_hex,
            &wrong_ext,
            &unrelated,
        ] {
            fs::write(file, b"x").unwrap();
        }
        fs::create_dir(&matching_dir).unwrap();

        assert_eq!(sweep_stale_staged_dlls(dir.path()), 2);
        assert!(!stale_lower.exists());
        assert!(!stale_upper.exists());
        assert!(wrong_len.exists());
        assert!(wrong_hex.exists());
        assert!(wrong_ext.exists());
        assert!(unrelated.exists());
        assert!(matching_dir.is_dir());

        // Nonexistent directory is ignored cleanly.
        assert_eq!(sweep_stale_staged_dlls(&dir.path().join("missing")), 0);
    }
}
