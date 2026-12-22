//! Explicitly local handoff of one pinned approved executable into one
//! host-launched workstation worker over an already trusted private SYSTEM
//! control pipe.
//!
//! The host duplicates only attribute-read and synchronize access from its
//! pinned read-only file handle into the exact live worker process and sends
//! the resulting handle value with a digest of the canonical native path and
//! file identity. The authenticated limited worker receives that fresh handle
//! once, validates it, independently pins the same executable under its own
//! token, and rechecks its identity before the duplicate is closed. No path,
//! command, network location or user-selected executable is accepted here.

use super::super::{ensure_no_thread_impersonation, owned, raw};
use super::{ApprovedExecutable, FileIdentity, inspect_regular_file, same_path};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{ffi::c_void, os::windows::io::AsRawHandle, path::Path};
use windows::Win32::{
    Foundation::{DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, HANDLE},
    Storage::FileSystem::{FILE_READ_ATTRIBUTES, SYNCHRONIZE},
    System::Threading::GetCurrentProcess,
};

const HANDOFF_ACCESS: u32 = FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0;
const HANDOFF_DIGEST_DOMAIN: &[u8] = b"rubylight.workstation.approved-executable.v1\0";

impl ApprovedExecutable {
    /// Duplicate this pinned executable into exactly one host-launched worker
    /// process and return the worker-side handle value with its identity
    /// digest.
    ///
    /// The caller must hold the exact live process handle for one authenticated
    /// worker, stamp the returned pair to one generation and ordered control
    /// request, and retire the helper if delivery is lost so its duplicate is
    /// closed. The duplicate grants only `FILE_READ_ATTRIBUTES` and
    /// `SYNCHRONIZE`, is non-inheritable, and never uses `DUPLICATE_SAME_ACCESS`.
    pub(crate) fn duplicate_for_worker(
        &self,
        worker: std::os::windows::io::BorrowedHandle<'_>,
    ) -> Result<(u64, [u8; 32])> {
        ensure_no_thread_impersonation("launcher")?;
        self.verify()?;
        let digest = executable_digest(&self.inner.nt_path, self.inner.identity);
        let target = HANDLE(worker.as_raw_handle());
        ensure!(
            !target.is_invalid() && valid_handoff_handle(target.0 as usize as u64),
            "workstation executable handoff target is invalid"
        );
        let mut duplicate = HANDLE::default();
        // SAFETY: `self.inner.file` is the live pinned source handle in this
        // process, `target` is the caller-held live worker process handle,
        // `duplicate` is a writable local, and the call requests only
        // attribute-read plus synchronize access without inheritance.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                raw(&self.inner.file),
                target,
                &mut duplicate,
                HANDOFF_ACCESS,
                false,
                DUPLICATE_HANDLE_OPTIONS(0),
            )
        }
        .context("cannot provision workstation executable")?;
        Ok((duplicate.0 as usize as u64, digest))
    }

    /// Accept one fresh executable handle from the trusted local SYSTEM host
    /// and return an independently pinned executable under this worker's own
    /// token.
    ///
    /// # Safety
    /// The caller must be the authenticated limited child worker receiving
    /// this value exactly once from the host over the already trusted private
    /// SYSTEM control pipe. `handle` must be a fresh owned handle duplicated
    /// into this process specifically for this call, never a stale, reused,
    /// closed, self-chosen or remote-supplied value. Supplying any other value
    /// can inspect and close an unrelated handle in this process.
    pub(crate) unsafe fn accept_from_host(handle: u64, digest: [u8; 32]) -> Result<Self> {
        validate_handoff_handle(handle)?;
        // SAFETY: the caller contract guarantees `handle` is a fresh owned
        // handle in this process. Taking it into RAII ownership immediately
        // ensures every validation failure closes the duplicate exactly once.
        let duplicate = owned(HANDLE(handle as usize as *mut c_void));
        ensure_no_thread_impersonation("worker")?;
        let (identity, launch_path, nt_path) = inspect_regular_file(&duplicate)?;
        validate_handoff_digest(digest, executable_digest(&nt_path, identity))?;
        let pinned = Self::pin(Path::new(&launch_path))?;
        validate_pinned_handoff(&pinned, identity, &launch_path, &nt_path, digest)?;
        let (retained_identity, retained_launch_path, retained_nt_path) =
            inspect_regular_file(&duplicate)?;
        ensure!(
            retained_identity == identity
                && same_path(&retained_launch_path, &launch_path)
                && retained_nt_path.as_slice() == nt_path.as_slice(),
            "workstation executable handoff identity changed"
        );
        validate_handoff_digest(
            digest,
            executable_digest(&retained_nt_path, retained_identity),
        )?;
        pinned.verify()?;
        drop(duplicate);
        Ok(pinned)
    }
}

fn executable_digest(nt_path: &[u16], identity: FileIdentity) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(HANDOFF_DIGEST_DOMAIN);
    hasher.update((nt_path.len() as u64).to_le_bytes());
    for unit in nt_path {
        hasher.update(unit.to_le_bytes());
    }
    hasher.update(identity.volume.to_le_bytes());
    hasher.update(identity.id);
    let mut digest = [0u8; 32];
    digest.copy_from_slice(&hasher.finalize());
    digest
}

fn valid_handoff_handle(handle: u64) -> bool {
    handle != 0 && handle <= i32::MAX as u64 && handle.is_multiple_of(4)
}

fn validate_handoff_handle(handle: u64) -> Result<()> {
    ensure!(
        valid_handoff_handle(handle),
        "workstation executable handoff handle is invalid"
    );
    Ok(())
}

fn validate_handoff_digest(expected: [u8; 32], observed: [u8; 32]) -> Result<()> {
    ensure!(
        expected == observed,
        "workstation executable handoff digest changed"
    );
    Ok(())
}

fn validate_pinned_handoff(
    pinned: &ApprovedExecutable,
    identity: FileIdentity,
    launch_path: &str,
    nt_path: &[u16],
    digest: [u8; 32],
) -> Result<()> {
    ensure!(
        pinned.inner.identity == identity
            && same_path(&pinned.inner.launch_path, launch_path)
            && pinned.inner.nt_path.as_slice() == nt_path,
        "workstation executable handoff identity changed"
    );
    validate_handoff_digest(
        digest,
        executable_digest(&pinned.inner.nt_path, pinned.inner.identity),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_APPEND_DATA, FILE_READ_DATA, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
    };

    const SAMPLE_PATH: &str = r"\Device\HarddiskVolume3\Program Files\App\app.exe";
    const SAMPLE_IDENTITY: FileIdentity = FileIdentity {
        volume: 0x1122_3344_5566_7788,
        id: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    };

    fn sample_path_wide() -> Vec<u16> {
        SAMPLE_PATH.encode_utf16().collect()
    }

    #[test]
    fn handoff_handle_validation_rejects_zero_sentinels_and_out_of_range_values() {
        for valid in [4, 0x2468, 0x7fff_fffc] {
            validate_handoff_handle(valid).unwrap();
        }
        for invalid in [
            0,
            1,
            5,
            0x8000_0000,
            u64::MAX,
            (isize::MAX as u64) + 1,
            (-2i64) as u64,
            0x8000_0000_0000_2468,
        ] {
            assert!(
                validate_handoff_handle(invalid).is_err(),
                "invalid handle accepted: {invalid:#x}"
            );
        }
    }

    #[test]
    fn executable_digest_uses_domain_canonical_path_utf16le_and_file_identity() {
        let path = sample_path_wide();
        let digest = executable_digest(&path, SAMPLE_IDENTITY);
        assert_eq!(
            digest,
            [
                0x39, 0xc4, 0xe9, 0x9e, 0xfb, 0x53, 0xf3, 0xfd, 0x50, 0xe6, 0x38, 0xf7, 0x5f, 0x39,
                0xf6, 0x98, 0x69, 0xb9, 0x4b, 0xed, 0x8b, 0xf1, 0xb1, 0xd7, 0x97, 0xc7, 0x08, 0xa8,
                0xa4, 0x3e, 0xde, 0xd3,
            ]
        );
        assert_eq!(digest, executable_digest(&path, SAMPLE_IDENTITY));

        let mut changed_path = path.clone();
        changed_path[0] ^= 1;
        assert_ne!(
            digest,
            executable_digest(&changed_path, SAMPLE_IDENTITY),
            "path changes must change the digest"
        );

        let changed_volume = FileIdentity {
            volume: SAMPLE_IDENTITY.volume ^ 1,
            ..SAMPLE_IDENTITY
        };
        assert_ne!(
            digest,
            executable_digest(&path, changed_volume),
            "volume changes must change the digest"
        );

        let mut changed_id = SAMPLE_IDENTITY;
        changed_id.id[15] ^= 1;
        assert_ne!(
            digest,
            executable_digest(&path, changed_id),
            "file id changes must change the digest"
        );
        assert_ne!(
            digest,
            executable_digest(&[], SAMPLE_IDENTITY),
            "path length must change the digest"
        );
    }

    #[test]
    fn handoff_access_is_attributes_and_synchronize_only() {
        assert_eq!(HANDOFF_ACCESS, FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0);
        for forbidden in [
            FILE_READ_DATA.0,
            FILE_WRITE_DATA.0,
            FILE_APPEND_DATA.0,
            FILE_WRITE_ATTRIBUTES.0,
            DELETE.0,
        ] {
            assert_eq!(HANDOFF_ACCESS & forbidden, 0);
        }
    }

    /// Native smoke check for both ends of DuplicateHandle. Use a real
    /// process handle targeting this test process and the executing image.
    /// No app is created and there is no desktop or pipe dependency.
    #[test]
    fn native_handoff_repins_the_current_image_and_rejects_identity_drift() -> Result<()> {
        use std::os::windows::io::AsHandle;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_DUP_HANDLE};

        let executable = std::env::current_exe()?;
        let path = executable.to_str().context("test image path unavailable")?;
        let image = ApprovedExecutable::pin(Path::new(path.strip_prefix(r"\\?\").unwrap_or(path)))?;
        // SAFETY: OpenProcess returns one new owned handle to this process.
        let target = owned(unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, std::process::id())? });
        let (handle, digest) = image.duplicate_for_worker(target.as_handle())?;
        // SAFETY: the trusted sender in this test just made the duplicate
        // in this process and passes it directly to the sole recipient.
        let verified = unsafe { ApprovedExecutable::accept_from_host(handle, digest) }?;
        assert!(image.same_file(&verified));
        let (handle, mut wrong) = image.duplicate_for_worker(target.as_handle())?;
        wrong[0] ^= 1;
        // SAFETY: this is a second fresh duplicate owned by this process.
        let rejected = unsafe { ApprovedExecutable::accept_from_host(handle, wrong) };
        assert!(rejected.is_err());
        verified.verify()
    }

    #[test]
    fn handoff_errors_do_not_echo_handles_or_digests() {
        let error = validate_handoff_handle(0x8000_0000_0000_2468)
            .unwrap_err()
            .to_string();
        assert!(!error.contains("2468"));
        assert!(!error.contains("8000"));
        assert!(!error.contains("18446744073709551615"));

        let error = validate_handoff_digest([0x24; 32], [0x68; 32])
            .unwrap_err()
            .to_string();
        assert!(!error.contains("24"));
        assert!(!error.contains("36"));
        assert!(!error.contains("104"));
        assert!(!error.contains("68"));
    }
}
