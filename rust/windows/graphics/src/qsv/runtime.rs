//! Intel oneVPL runtime discovery and dynamic loading.
//!
//! Use the installed package for the selected D3D11 device, followed by
//! System32 for drivers installed before DCH. Never guess which of several
//! driver-store packages is active by sorting their dates or filenames.

use super::adapter::Adapter;
use super::config::{WRN_PARTIAL_ACCELERATION, ensure_hardware, mfx_error, status_name};
use anyhow::{Context, Result, bail};
use butterpollo_win_abi::qsv::*;
use std::{
    ffi::c_void,
    mem::zeroed,
    path::{Path, PathBuf},
    ptr,
};
use windows::Win32::System::{
    LibraryLoader::{LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32},
    SystemInformation::GetSystemDirectoryW,
};

type InitFn = unsafe extern "C" fn(mfxInitializationParam, *mut mfxSession) -> mfxStatus;
type InitLegacyFn = unsafe extern "C" fn(mfxIMPL, *mut mfxVersion, *mut mfxSession) -> mfxStatus;
type CloseFn = unsafe extern "C" fn(mfxSession) -> mfxStatus;
type QueryImplFn = unsafe extern "C" fn(mfxSession, *mut mfxIMPL) -> mfxStatus;
type QueryVersionFn = unsafe extern "C" fn(mfxSession, *mut mfxVersion) -> mfxStatus;
type SetHandleFn = unsafe extern "C" fn(mfxSession, mfxHandleType, mfxHDL) -> mfxStatus;
type SyncFn = unsafe extern "C" fn(mfxSession, mfxSyncPoint, mfxU32) -> mfxStatus;
type QueryFn =
    unsafe extern "C" fn(mfxSession, *mut mfxVideoParam, *mut mfxVideoParam) -> mfxStatus;
type QueryIoFn =
    unsafe extern "C" fn(mfxSession, *mut mfxVideoParam, *mut mfxFrameAllocRequest) -> mfxStatus;
type InitVideoFn = unsafe extern "C" fn(mfxSession, *mut mfxVideoParam) -> mfxStatus;
type ResetFn = unsafe extern "C" fn(mfxSession, *mut mfxVideoParam) -> mfxStatus;
type CloseVideoFn = unsafe extern "C" fn(mfxSession) -> mfxStatus;
type EncodeFn = unsafe extern "C" fn(
    mfxSession,
    *mut mfxEncodeCtrl,
    *mut mfxFrameSurface1,
    *mut mfxBitstream,
    *mut mfxSyncPoint,
) -> mfxStatus;
type GetVideoParamFn = unsafe extern "C" fn(mfxSession, *mut mfxVideoParam) -> mfxStatus;

pub(super) struct Runtime {
    pub(super) _library: libloading::Library,
    pub(super) initialize: Option<InitFn>,
    pub(super) init_legacy: Option<InitLegacyFn>,
    pub(super) close: CloseFn,
    pub(super) query_impl: QueryImplFn,
    pub(super) query_version: QueryVersionFn,
    pub(super) set_handle: SetHandleFn,
    pub(super) sync: SyncFn,
    pub(super) encode_query: QueryFn,
    pub(super) query_io: QueryIoFn,
    pub(super) encode_init: InitVideoFn,
    pub(super) encode_reset: ResetFn,
    pub(super) encode_close: CloseVideoFn,
    pub(super) encode_frame: EncodeFn,
    pub(super) get_video_param: GetVideoParamFn,
}

fn system32_directory() -> Result<PathBuf> {
    let mut directory = [0u16; 32768];
    // SAFETY: `directory` is a live writable UTF-16 buffer and the call writes at most its
    // length.
    let length = unsafe { GetSystemDirectoryW(Some(&mut directory)) } as usize;
    if length == 0 || length >= directory.len() {
        bail!("cannot locate the Windows system directory");
    }
    Ok(PathBuf::from(String::from_utf16(&directory[..length])?))
}

fn canonical_trusted(path: &Path, root: &Path) -> Option<PathBuf> {
    let path = std::fs::canonicalize(path).ok()?;
    let root = std::fs::canonicalize(root).ok()?;
    let path_text = path.to_string_lossy().to_ascii_lowercase();
    let mut root_text = root.to_string_lossy().to_ascii_lowercase();
    if !root_text.ends_with('\\') {
        root_text.push('\\');
    }
    path_text.starts_with(&root_text).then_some(path)
}

pub(super) fn candidate_paths(adapter: &Adapter) -> Result<Vec<PathBuf>> {
    let system = system32_directory()?;
    let store = system.join("DriverStore").join("FileRepository");
    let mut paths = Vec::new();
    let mut search = |dir: &Path, root: &Path, name: &str| {
        // Do not touch network shares or relative paths from driver metadata.
        if dir.is_absolute()
            && matches!(dir.components().next(), Some(std::path::Component::Prefix(p))
                if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
            && let Some(path) = canonical_trusted(&dir.join(name), root)
            && path.is_file()
            && !paths.contains(&path)
        {
            paths.push(path);
        }
    };
    const VPL: &str = "libmfx64-gen.dll";
    const SDK: &str = "libmfxhw64.dll";
    if let Some(dir) = &adapter.vpl {
        search(dir, &store, VPL);
    }
    if let Some(dir) = &adapter.media_sdk {
        search(dir, &store, SDK);
    }
    if let Some(dir) = &adapter.package {
        search(dir, &store, VPL);
        search(dir, &store, SDK);
    }
    search(&system, &system, VPL);
    search(&system, &system, SDK);
    Ok(paths)
}

fn legacy_impl(index: u32) -> Result<mfxIMPL> {
    let hardware = match index {
        0 => MFX_IMPL_HARDWARE,
        1 => MFX_IMPL_HARDWARE2,
        2 => MFX_IMPL_HARDWARE3,
        3 => MFX_IMPL_HARDWARE4,
        _ => bail!("Media SDK cannot address DXGI adapter {index}"),
    };
    Ok((hardware | MFX_IMPL_VIA_D3D11) as mfxIMPL)
}

/// Oldest Intel Media SDK 1.x API whose x64 encoding and extension layouts match
/// the oneVPL headers compiled into `butterpollo_win_abi::qsv`
/// (`mfxExtCodingOption2` reached its final 68-byte layout in API 1.13).
pub(super) const LEGACY_MIN_API_MINOR: u16 = 13;
/// Intel Media SDK 1.19 introduced `mfxFrameData::MemType` (reserved and zero-initialized in
/// 1.13–1.18) and serves as the conservative minimum for 10-bit P010 encoding (`MFX_FOURCC_P010`
/// and `mfxFrameInfo::Shift` were defined earlier in API 1.9).
pub(super) const LEGACY_MEMTYPE_API_MINOR: u16 = 19;

fn supported_api(major: u16, minor: u16) -> bool {
    major == 2 || (major == 1 && minor >= LEGACY_MIN_API_MINOR)
}

fn symbol<T: Copy + 'static>(library: &libloading::Library, name: &[u8]) -> Option<T> {
    // SAFETY: `name` is NUL-terminated and the selected type matches the documented oneVPL C
    // calling convention. `Runtime` keeps the library loaded for every copied function pointer.
    unsafe { library.get::<T>(name).ok().map(|symbol| *symbol) }
}

impl Runtime {
    pub(super) fn load(path: &Path) -> Result<Self> {
        // Loading is only ever attempted for paths already checked to be under System32 or the
        // driver store. DLL_LOAD_DIR lets an Intel driver package resolve its sibling modules
        // while SYSTEM32 covers Windows dependencies.
        let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR.0 | LOAD_LIBRARY_SEARCH_SYSTEM32.0;
        // SAFETY: `path` is an absolute trusted path. Loading an installed driver runtime runs
        // its DllMain once; the returned Library is retained by Runtime.
        let library: libloading::Library = unsafe {
            libloading::os::windows::Library::load_with_flags(path, flags)
                .with_context(|| format!("loading {}", path.display()))?
                .into()
        };
        let initialize = symbol::<InitFn>(&library, b"MFXInitialize\0");
        let init_legacy = symbol::<InitLegacyFn>(&library, b"MFXInit\0");
        if initialize.is_none() && init_legacy.is_none() {
            bail!(
                "{} exports neither MFXInitialize nor MFXInit",
                path.display()
            );
        }
        let missing = |name: &str| anyhow::anyhow!("{} lacks {name}", path.display());
        let close =
            symbol::<CloseFn>(&library, b"MFXClose\0").ok_or_else(|| missing("MFXClose"))?;
        let query_impl = symbol::<QueryImplFn>(&library, b"MFXQueryIMPL\0")
            .ok_or_else(|| missing("MFXQueryIMPL"))?;
        let query_version = symbol::<QueryVersionFn>(&library, b"MFXQueryVersion\0")
            .ok_or_else(|| missing("MFXQueryVersion"))?;
        let set_handle = symbol::<SetHandleFn>(&library, b"MFXVideoCORE_SetHandle\0")
            .ok_or_else(|| missing("MFXVideoCORE_SetHandle"))?;
        let sync = symbol::<SyncFn>(&library, b"MFXVideoCORE_SyncOperation\0")
            .ok_or_else(|| missing("MFXVideoCORE_SyncOperation"))?;
        let encode_query = symbol::<QueryFn>(&library, b"MFXVideoENCODE_Query\0")
            .ok_or_else(|| missing("MFXVideoENCODE_Query"))?;
        let query_io = symbol::<QueryIoFn>(&library, b"MFXVideoENCODE_QueryIOSurf\0")
            .ok_or_else(|| missing("MFXVideoENCODE_QueryIOSurf"))?;
        let encode_init = symbol::<InitVideoFn>(&library, b"MFXVideoENCODE_Init\0")
            .ok_or_else(|| missing("MFXVideoENCODE_Init"))?;
        let encode_reset = symbol::<ResetFn>(&library, b"MFXVideoENCODE_Reset\0")
            .ok_or_else(|| missing("MFXVideoENCODE_Reset"))?;
        let encode_close = symbol::<CloseVideoFn>(&library, b"MFXVideoENCODE_Close\0")
            .ok_or_else(|| missing("MFXVideoENCODE_Close"))?;
        let encode_frame = symbol::<EncodeFn>(&library, b"MFXVideoENCODE_EncodeFrameAsync\0")
            .ok_or_else(|| missing("MFXVideoENCODE_EncodeFrameAsync"))?;
        let get_video_param =
            symbol::<GetVideoParamFn>(&library, b"MFXVideoENCODE_GetVideoParam\0")
                .ok_or_else(|| missing("MFXVideoENCODE_GetVideoParam"))?;
        Ok(Self {
            _library: library,
            initialize,
            init_legacy,
            close,
            query_impl,
            query_version,
            set_handle,
            sync,
            encode_query,
            query_io,
            encode_init,
            encode_reset,
            encode_close,
            encode_frame,
            get_video_param,
        })
    }

    /// The common encode structures have the same x64 layout in Media SDK
    /// 1.13–1.35 and VPL 2.x. Only VPL receives the new initialization structure.
    pub(super) fn create_session(&self, index: u32) -> Result<(mfxSession, (u16, u16))> {
        let mut session: mfxSession = ptr::null_mut();
        let from_modern;
        if let Some(initialize) = self.initialize {
            let mut param: mfxInitializationParam = unsafe {
                // SAFETY: plain C struct; zeroing leaves reserved fields zero before
                // AccelerationMode is set.
                zeroed()
            };
            // Intel's low-latency Windows dispatcher uses the DXGI ordinal
            // for VendorImplID. SetHandle also binds the exact D3D11 device.
            param.VendorImplID = index;
            param.AccelerationMode = mfxAccelerationMode_MFX_ACCEL_MODE_VIA_D3D11;
            // SAFETY: `param` is a live initialized initialization parameter and `session` is a
            // live out-pointer.
            let status = unsafe { initialize(param, &mut session) };
            from_modern = true;
            if status == WRN_PARTIAL_ACCELERATION || status < 0 {
                self.close_failed_session(session);
                ensure_hardware(status, "MFXInitialize")?;
            }
        } else {
            let init = self
                .init_legacy
                .ok_or_else(|| anyhow::anyhow!("oneVPL runtime has no session initializer"))?;
            let implementation = legacy_impl(index)?;
            // Request the minimum compatible Media SDK 1.x version so older
            // `libmfxhw64.dll` drivers (such as Intel UHD 620 / Media SDK 1.19–1.34)
            // do not immediately refuse MFXInit with MFX_ERR_UNSUPPORTED.
            let mut version = mfxVersion {
                Version: (1 << 16) | u32::from(LEGACY_MIN_API_MINOR),
            };
            // SAFETY: `version` and `session` are live locals; the implementation requests
            // hardware only through D3D11.
            let status = unsafe { init(implementation, &mut version, &mut session) };
            from_modern = false;
            if status == WRN_PARTIAL_ACCELERATION || status < 0 {
                self.close_failed_session(session);
                ensure_hardware(status, "MFXInit")?;
            }
        }
        if session.is_null() {
            bail!(
                "Intel Quick Sync runtime returned no session ({} initializer)",
                if from_modern {
                    "MFXInitialize"
                } else {
                    "MFXInit"
                }
            );
        }
        let mut version: mfxVersion = unsafe {
            // SAFETY: plain C union output for MFXQueryVersion.
            zeroed()
        };
        // SAFETY: `session` is the live session just created and `version` a live out-pointer.
        let status = unsafe { (self.query_version)(session, &mut version) };
        if status < 0 {
            self.close_failed_session(session);
            return Err(mfx_error(status, "MFXQueryVersion"));
        }
        let raw = unsafe {
            // SAFETY: MFXQueryVersion initialized the version union.
            version.Version
        };
        let major = (raw >> 16) as u16;
        let minor = (raw & 0xffff) as u16;
        if !supported_api(major, minor) {
            self.close_failed_session(session);
            bail!(
                "Intel runtime API {major}.{minor} is unsupported. Install an Intel driver providing Media SDK 1.{LEGACY_MIN_API_MINOR}+ or VPL 2.x"
            );
        }
        Ok((session, (major, minor)))
    }

    fn close_failed_session(&self, session: mfxSession) {
        if !session.is_null() {
            // SAFETY: `session` is the raw session created just above and not yet owned by a
            // Session guard; closing it here releases it on the error path.
            let status = unsafe { (self.close)(session) };
            if status < 0 {
                tracing::debug!(status = %status_name(status), "closing failed Quick Sync session");
            }
        }
    }

    pub(super) fn set_device(&self, session: mfxSession, device: *mut c_void) -> Result<()> {
        // SAFETY: `session` is a live session and `device` is a live ID3D11Device pointer held by
        // the capture Device for the session's lifetime.
        let status =
            unsafe { (self.set_handle)(session, mfxHandleType_MFX_HANDLE_D3D11_DEVICE, device) };
        ensure_hardware(status, "MFXVideoCORE_SetHandle")?;
        Ok(())
    }

    pub(super) fn implementation(&self, session: mfxSession) -> Result<mfxIMPL> {
        let mut implementation: mfxIMPL = 0;
        // SAFETY: `session` is live and `implementation` a live out-pointer.
        let status = unsafe { (self.query_impl)(session, &mut implementation) };
        ensure_hardware(status, "MFXQueryIMPL")?;
        Ok(implementation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_compatible_hardware_session_versions_and_indices_are_used() {
        assert!(!supported_api(1, 12));
        assert!(supported_api(1, 13));
        assert!(supported_api(1, 19));
        assert!(supported_api(1, 34));
        assert!(supported_api(1, 35));
        assert!(supported_api(2, 0));
        assert!(!supported_api(3, 0));
        assert_eq!(
            legacy_impl(1).unwrap(),
            (MFX_IMPL_HARDWARE2 | MFX_IMPL_VIA_D3D11) as mfxIMPL
        );
        assert!(legacy_impl(4).is_err());
    }
}
