//! Drives on this PC, for the console's file picker, and deleting a set of
//! files all or none.

/// The drive roots Windows reports, e.g. `C:\`.
pub fn drives() -> Vec<String> {
    // SAFETY: GetLogicalDrives takes no arguments and has no preconditions.
    let mask = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
    (0..26u8)
        .filter(|bit| mask & (1 << bit) != 0)
        .map(|bit| format!("{}:\\", char::from(b'A' + bit)))
        .collect()
}

/// Whether `path` is on a local drive this process sees, so that a file
/// missing there is missing for the signed-in user too. A host running as
/// SYSTEM sees neither the drive letters the user mapped or substituted
/// nor, usually, the network shares the user's own token can open.
pub fn local_volume(path: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};
    let letter = match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
            _ => return false,
        },
        _ => return false,
    };
    let root: Vec<u16> = format!("{}:\\", char::from(letter))
        .encode_utf16()
        .chain(Some(0))
        .collect();
    // SAFETY: The root path is NUL-terminated and outlives the call.
    let kind = unsafe {
        windows::Win32::Storage::FileSystem::GetDriveTypeW(windows::core::PCWSTR(root.as_ptr()))
    };
    // DRIVE_UNKNOWN, DRIVE_NO_ROOT_DIR and DRIVE_REMOTE.
    !matches!(kind, 0 | 1 | 4)
}

fn io_error(error: windows::core::Error) -> std::io::Error {
    let code = error.code().0 as u32;
    if code & 0xFFFF_0000 == 0x8007_0000 {
        std::io::Error::from_raw_os_error((code & 0xFFFF) as i32)
    } else {
        std::io::Error::other(error)
    }
}

/// Whether two already-open handles refer to the exact same file on the same
/// volume (matching volume serial number and 64-bit file index, catching hard
/// links, casing differences, and 8.3 aliases).
pub fn same_open_file(a: &std::fs::File, b: &std::fs::File) -> std::io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle},
    };
    fn info(file: &std::fs::File) -> std::io::Result<BY_HANDLE_FILE_INFORMATION> {
        let mut out = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `file` is a live open handle and `out` is a valid writable struct.
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut out) }
            .map_err(io_error)?;
        Ok(out)
    }
    let ia = info(a)?;
    let ib = info(b)?;
    Ok(ia.dwVolumeSerialNumber == ib.dwVolumeSerialNumber
        && ia.nFileIndexHigh == ib.nFileIndexHigh
        && ia.nFileIndexLow == ib.nFileIndexLow)
}

/// Opens `path` for read + delete through one handle, never following a
/// reparse point and refusing any reparse point or directory. Only reading is
/// shared (`FILE_SHARE_READ`), so no other process can modify, rename, or
/// replace the file between verification and [`delete_open_all`].
pub fn open_for_verified_delete(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_READ_DATA, FILE_SHARE_READ, SYNCHRONIZE,
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(DELETE.0 | FILE_READ_DATA.0 | FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let meta = file.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refused reparse point or directory",
        ));
    }
    Ok(file)
}

/// Opens `path` for read + in-place rewrite through one handle, never
/// following a reparse point and refusing any reparse point or directory.
/// Only reading is shared (`FILE_SHARE_READ`), so no other process can
/// modify, rename, or replace the file between inspection and rewrite.
pub fn open_for_verified_rewrite(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
        FILE_GENERIC_WRITE, FILE_SHARE_READ,
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let meta = file.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refused reparse point or directory",
        ));
    }
    Ok(file)
}

/// Atomically creates a brand-new regular file at `path` (`CREATE_NEW`) with
/// read + write + delete access (`FILE_GENERIC_READ | FILE_GENERIC_WRITE |
/// DELETE`), `FILE_SHARE_READ` only (no write or delete sharing), and
/// `FILE_FLAG_OPEN_REPARSE_POINT`. Including `DELETE` access lets an aborted
/// initial write mark and delete that exact open handle via
/// [`delete_open_all`] without ever dropping or reopening by pathname. Returns
/// `ErrorKind::AlreadyExists` if any file, directory, or reparse point already
/// exists at `path`, never truncating or overwriting an existing file.
pub fn create_new_exclusive(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
        FILE_SHARE_READ,
    };
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .access_mode(FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0 | DELETE.0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

/// Rewrites an already-open verified handle in place from offset 0, truncating
/// to the exact length of `bytes` and flushing to disk without reopening by
/// pathname.
pub fn rewrite_open_file(file: &mut std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    file.seek(SeekFrom::Start(0))?;
    file.write_all(bytes)?;
    file.set_len(bytes.len() as u64)?;
    file.sync_all()?;
    Ok(())
}

/// Opens directory `path` unfollowed with `DELETE` access and without sharing
/// deletion (`FILE_SHARE_READ | FILE_SHARE_WRITE`), refusing reparse points
/// and non-directories. No other process can rename, replace, or delete the
/// directory while this handle lives, and passing the handle to
/// [`delete_open_all`] removes it only if it is empty (`ERROR_DIR_NOT_EMPTY`
/// otherwise) without reopening by pathname.
pub fn open_dir_for_pinned_delete(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
        FILE_SHARE_WRITE, READ_CONTROL, SYNCHRONIZE,
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(
            FILE_LIST_DIRECTORY.0
                | FILE_READ_ATTRIBUTES.0
                | READ_CONTROL.0
                | DELETE.0
                | SYNCHRONIZE.0,
        )
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let meta = file.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || !meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refused reparse point or non-directory",
        ));
    }
    Ok(file)
}

fn mark_all_or_rollback<H>(
    files: &[(std::path::PathBuf, H)],
    mut mark_ex: impl FnMut(&H, bool) -> std::io::Result<()>,
    mut mark_plain: impl FnMut(&H, bool) -> std::io::Result<()>,
    is_unsupported: impl Fn(&std::io::Error) -> bool,
) -> Result<(), (std::path::PathBuf, std::io::Error)> {
    // Mark each open handle, recording whether the plain fallback was used.
    let mut marked: Vec<(usize, bool)> = Vec::with_capacity(files.len());
    for (idx, (path, file)) in files.iter().enumerate() {
        let result = match mark_ex(file, true) {
            Err(error) if is_unsupported(&error) => mark_plain(file, true).map(|()| true),
            other => other.map(|()| false),
        };
        match result {
            Ok(plain) => marked.push((idx, plain)),
            Err(error) => {
                let mut rollback_failures = Vec::new();
                for (done_idx, plain) in marked {
                    let (done_path, done_file) = &files[done_idx];
                    let rollback = if plain {
                        mark_plain(done_file, false)
                    } else {
                        mark_ex(done_file, false)
                    };
                    if let Err(rollback_error) = rollback {
                        tracing::error!(
                            path = %done_path.display(),
                            failed_path = %path.display(),
                            error = %rollback_error,
                            "could not roll back delete disposition on previously marked handle"
                        );
                        rollback_failures
                            .push(format!("{}: {rollback_error}", done_path.display()));
                    }
                }
                if rollback_failures.is_empty() {
                    return Err((path.clone(), error));
                }
                let kind = error.kind();
                let combined = std::io::Error::new(
                    kind,
                    format!(
                        "{error}; rollback of delete disposition also failed for: {}",
                        rollback_failures.join(", ")
                    ),
                );
                return Err((path.clone(), combined));
            }
        }
    }
    Ok(())
}

/// Marks every already-open handle in `files` for deletion all or none,
/// without reopening any path (eliminating verify-to-delete TOCTOU). Each
/// handle must have been opened with `DELETE` access (for example via
/// [`open_for_verified_delete`] or [`open_dir_for_pinned_delete`]).
///
/// Marks use POSIX delete semantics ignoring the read-only attribute
/// (`FileDispositionInfoEx`), falling back to plain `FileDispositionInfo` on
/// file systems or Windows 10 builds before 1709 that do not support it. If
/// any handle fails to mark (for example a loaded DLL or non-empty directory),
/// every earlier mark is cleared before the handles drop so zero items are
/// deleted; any rollback failure is logged and included in the returned error.
pub fn delete_open_all(
    files: Vec<(std::path::PathBuf, std::fs::File)>,
) -> Result<(), (std::path::PathBuf, std::io::Error)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::{
            ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, HANDLE,
        },
        Storage::FileSystem::{
            FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_DO_NOT_DELETE,
            FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
            FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_DISPOSITION_INFO_EX_FLAGS,
            FileDispositionInfo, FileDispositionInfoEx, SetFileInformationByHandle,
        },
    };
    // SetFileInformationByHandle with FILE_DISPOSITION_INFO_EX (Windows 10
    // 1709 and later): DELETE marks, DO_NOT_DELETE (no flag) clears.
    let mark_ex = |file: &std::fs::File, delete: bool| {
        let info = FILE_DISPOSITION_INFO_EX {
            Flags: if delete {
                FILE_DISPOSITION_INFO_EX_FLAGS(
                    FILE_DISPOSITION_FLAG_DELETE.0
                        | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
                        | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0,
                )
            } else {
                FILE_DISPOSITION_FLAG_DO_NOT_DELETE
            },
        };
        // SAFETY: the handle is open for the call, and info is a live
        // FILE_DISPOSITION_INFO_EX of the size passed.
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileDispositionInfoEx,
                (&raw const info).cast(),
                size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
            )
        }
        .map_err(io_error)
    };
    let mark_plain = |file: &std::fs::File, delete: bool| {
        let info = FILE_DISPOSITION_INFO { DeleteFile: delete };
        // SAFETY: the handle is open for the call, and info is a live
        // FILE_DISPOSITION_INFO of the size passed.
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        }
        .map_err(io_error)
    };
    let unsupported = |error: &std::io::Error| {
        [
            ERROR_INVALID_PARAMETER.0,
            ERROR_NOT_SUPPORTED.0,
            ERROR_INVALID_FUNCTION.0,
        ]
        .map(|code| Some(code as i32))
        .contains(&error.raw_os_error())
    };
    mark_all_or_rollback(&files, mark_ex, mark_plain, unsupported)?;
    // Closing the handles deletes the files or empty directories.
    drop(files);
    Ok(())
}

/// Deletes every file in `paths`, or none of them: each is opened for
/// delete, without following a link, then all are marked for deletion in
/// one pass, and they go together once all are marked, when their handles
/// close. One a program holds (a DLL a game has loaded, a file open without
/// delete sharing) clears the marks already set, so every file stays; the
/// error names that file. "All or none" holds once every mark is made: a
/// mark on a network folder can stall too, and a process killed during
/// that pass deletes the files it marked and leaves the rest.
///
/// A mark is a POSIX delete that ignores the read-only attribute: the name
/// goes as the handle closes even while another program (an antivirus
/// scan, the indexer) holds the file open with delete sharing, and a
/// read-only file goes too. A file system or Windows without it (FAT,
/// Windows 10 before 1709) gets the plain mark, which waits for every
/// handle and refuses a read-only file.
pub fn delete_all(
    paths: &[std::path::PathBuf],
) -> Result<(), (std::path::PathBuf, std::io::Error)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    // Every file opened first: an open may wait on a share that stalls, and
    // a helper killed then must leave no file marked, which its closing
    // handles would delete.
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let file = std::fs::OpenOptions::new()
            .access_mode(DELETE.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
            .map_err(|error| (path.clone(), error))?;
        files.push((path.clone(), file));
    }
    delete_open_all(files)
}

#[cfg(test)]
mod tests {
    /// A DLL a program has loaded stops the delete before any file goes,
    /// as does a file open without delete sharing; otherwise all go.
    #[test]
    fn files_are_deleted_all_or_none() {
        use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};
        let folder = std::env::temp_dir().join(format!("rl-delete-all-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let system =
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let first = folder.join("a.dll");
        let loaded = folder.join("b.dll");
        std::fs::write(&first, b"first").unwrap();
        std::fs::copy(system.join("version.dll"), &loaded).unwrap();
        let wide: Vec<u16> = loaded.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: the path is NUL-terminated and outlives the call.
        let module = unsafe {
            windows::Win32::System::LibraryLoader::LoadLibraryW(windows::core::PCWSTR(
                wide.as_ptr(),
            ))
        }
        .unwrap();
        let (held, _) = super::delete_all(&[first.clone(), loaded.clone()]).unwrap_err();
        assert_eq!(held, loaded);
        assert!(first.is_file() && loaded.is_file());
        // SAFETY: the module was loaded above and is not used after.
        unsafe { windows::Win32::Foundation::FreeLibrary(module) }.unwrap();
        // Open without delete sharing.
        let open = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ
            .open(&loaded)
            .unwrap();
        let (held, error) = super::delete_all(&[first.clone(), loaded.clone()]).unwrap_err();
        assert_eq!((held, error.raw_os_error()), (loaded.clone(), Some(32)));
        assert!(first.is_file());
        drop(open);
        super::delete_all(&[first.clone(), loaded.clone()]).unwrap();
        assert!(!first.exists() && !loaded.exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// A read-only file goes like any other, and one another program holds
    /// open with delete sharing (an antivirus scan) leaves its folder at
    /// once rather than staying there pending delete.
    #[test]
    fn read_only_and_shared_files_are_deleted_at_once() {
        use std::os::windows::fs::OpenOptionsExt;
        let folder =
            std::env::temp_dir().join(format!("rl-delete-readonly-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let read_only = folder.join("a.dll");
        let shared = folder.join("b.dll");
        std::fs::write(&read_only, b"read only").unwrap();
        std::fs::write(&shared, b"shared").unwrap();
        let mut permissions = std::fs::metadata(&read_only).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&read_only, permissions).unwrap();
        // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE.
        let scan = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(7)
            .open(&shared)
            .unwrap();
        super::delete_all(std::slice::from_ref(&read_only)).unwrap();
        super::delete_all(std::slice::from_ref(&shared)).unwrap();
        let left: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(left.is_empty(), "{left:?}");
        drop(scan);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn only_drives_this_process_sees_locally_are_local_volumes() {
        let program = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32\\cmd.exe");
        assert!(super::local_volume(&program));
        let verbatim = format!("\\\\?\\{}", program.display());
        assert!(super::local_volume(std::path::Path::new(&verbatim)));
        let drives = super::drives();
        let unused = (b'D'..=b'Z')
            .map(char::from)
            .find(|letter| !drives.contains(&format!("{letter}:\\")))
            .expect("a free drive letter");
        for path in [
            format!("{unused}:\\Games\\game.exe"),
            "\\\\rubylight-test.invalid\\games\\game.exe".into(),
            "relative\\game.exe".into(),
        ] {
            assert!(!super::local_volume(std::path::Path::new(&path)), "{path}");
        }
    }

    #[test]
    fn verified_open_handles_block_writes_and_delete_all_or_none() {
        use std::io::Read;
        use std::os::windows::ffi::OsStrExt;
        let folder =
            std::env::temp_dir().join(format!("rl-verified-delete-all-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let system =
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let first = folder.join("a.dll");
        let loaded = folder.join("b.dll");
        std::fs::write(&first, b"first").unwrap();
        std::fs::copy(system.join("version.dll"), &loaded).unwrap();

        let mut h_first = super::open_for_verified_delete(&first).unwrap();
        let h_loaded = super::open_for_verified_delete(&loaded).unwrap();
        // Reading works through the handle, while concurrent write opens fail.
        let mut buf = Vec::new();
        h_first.read_to_end(&mut buf).unwrap();
        assert_eq!(buf, b"first");
        let write_err = std::fs::OpenOptions::new()
            .write(true)
            .open(&first)
            .unwrap_err();
        assert_eq!(write_err.raw_os_error(), Some(32));

        // Loading the second DLL causes `delete_open_all` to unmark the first and delete neither.
        let wide: Vec<u16> = loaded.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: the path is NUL-terminated and outlives the call.
        let module = unsafe {
            windows::Win32::System::LibraryLoader::LoadLibraryW(windows::core::PCWSTR(
                wide.as_ptr(),
            ))
        }
        .unwrap();
        let (held, _) =
            super::delete_open_all(vec![(first.clone(), h_first), (loaded.clone(), h_loaded)])
                .unwrap_err();
        assert_eq!(held, loaded);
        assert!(first.is_file() && loaded.is_file());
        // SAFETY: the module was loaded above and is not used after.
        unsafe { windows::Win32::Foundation::FreeLibrary(module) }.unwrap();

        // Once unloaded, the verified open handles delete all files together without reopening paths.
        let h_first = super::open_for_verified_delete(&first).unwrap();
        let h_loaded = super::open_for_verified_delete(&loaded).unwrap();
        super::delete_open_all(vec![(first.clone(), h_first), (loaded.clone(), h_loaded)]).unwrap();
        assert!(!first.exists() && !loaded.exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn disposition_rollback_failures_are_logged_and_surfaced_without_skipping_other_handles() {
        use std::cell::RefCell;
        use std::io::{Error, ErrorKind};
        use std::path::PathBuf;

        let items = vec![
            (PathBuf::from("first.dll"), 0usize),
            (PathBuf::from("second.dll"), 1usize),
            (PathBuf::from("third.dll"), 2usize),
        ];

        // 1. Rollback failure on #0 must still attempt rollback on #1 and include
        //    both the triggering failure and the rollback failure details.
        let ops = RefCell::new(Vec::new());
        let (failed_path, err) = super::mark_all_or_rollback(
            &items,
            |&id, delete| {
                ops.borrow_mut().push(("ex", id, delete));
                if delete && id == 2 {
                    return Err(Error::new(ErrorKind::PermissionDenied, "loaded dll"));
                }
                if !delete && id == 0 {
                    return Err(Error::other("rollback ex failed on first"));
                }
                Ok(())
            },
            |&id, delete| {
                ops.borrow_mut().push(("plain", id, delete));
                Ok(())
            },
            |_| false,
        )
        .unwrap_err();
        assert_eq!(failed_path, PathBuf::from("third.dll"));
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        let msg = err.to_string();
        assert!(msg.contains("loaded dll"), "{msg}");
        assert!(msg.contains("first.dll"), "{msg}");
        assert!(msg.contains("rollback ex failed on first"), "{msg}");
        assert_eq!(
            *ops.borrow(),
            vec![
                ("ex", 0, true),
                ("ex", 1, true),
                ("ex", 2, true),
                ("ex", 0, false),
                ("ex", 1, false),
            ]
        );

        // 2. Plain-disposition fallback records per-handle mode and surfaces
        //    plain rollback errors too.
        let fallback_ops = RefCell::new(Vec::new());
        let (failed_path, err) = super::mark_all_or_rollback(
            &items[..2],
            |&id, delete| {
                fallback_ops.borrow_mut().push(("ex", id, delete));
                if delete && id == 0 {
                    return Err(Error::from_raw_os_error(50));
                }
                if delete && id == 1 {
                    return Err(Error::new(ErrorKind::ResourceBusy, "sharing violation"));
                }
                Ok(())
            },
            |&id, delete| {
                fallback_ops.borrow_mut().push(("plain", id, delete));
                if !delete && id == 0 {
                    return Err(Error::other("rollback plain failed"));
                }
                Ok(())
            },
            |e| e.raw_os_error() == Some(50),
        )
        .unwrap_err();
        assert_eq!(failed_path, PathBuf::from("second.dll"));
        assert_eq!(err.kind(), ErrorKind::ResourceBusy);
        let msg = err.to_string();
        assert!(msg.contains("sharing violation"), "{msg}");
        assert!(msg.contains("first.dll"), "{msg}");
        assert!(msg.contains("rollback plain failed"), "{msg}");
        assert_eq!(
            *fallback_ops.borrow(),
            vec![
                ("ex", 0, true),
                ("plain", 0, true),
                ("ex", 1, true),
                ("plain", 0, false),
            ]
        );
    }

    #[test]
    fn verified_rewrite_and_pinned_dir_delete_operate_through_open_handles() {
        use std::io::Read;
        let folder =
            std::env::temp_dir().join(format!("rl-rewrite-and-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let sub = folder.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let ini = sub.join("OptiScaler.ini");
        assert_eq!(
            super::open_for_verified_rewrite(&ini).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        std::fs::write(&ini, "[FrameGen]\r\nFGInput=changed\r\n").unwrap();

        // Opening for verified rewrite fails with sharing violation if another
        // writer already holds the file open.
        let external_writer = std::fs::OpenOptions::new().write(true).open(&ini).unwrap();
        assert_eq!(
            super::open_for_verified_rewrite(&ini)
                .unwrap_err()
                .raw_os_error(),
            Some(32)
        );
        drop(external_writer);

        let mut rw = super::open_for_verified_rewrite(&ini).unwrap();
        let mut content = String::new();
        rw.read_to_string(&mut content).unwrap();
        assert_eq!(content, "[FrameGen]\r\nFGInput=changed\r\n");
        // Concurrent writers, renames, and deletes are all blocked while the
        // verified rewrite handle is open (`FILE_SHARE_READ` only).
        let write_err = std::fs::OpenOptions::new()
            .write(true)
            .open(&ini)
            .unwrap_err();
        assert_eq!(write_err.raw_os_error(), Some(32));
        let rename_err = std::fs::rename(&ini, sub.join("renamed.ini")).unwrap_err();
        assert_eq!(rename_err.raw_os_error(), Some(32));
        let remove_err = std::fs::remove_file(&ini).unwrap_err();
        assert_eq!(remove_err.raw_os_error(), Some(32));
        // Rewrite in place (shorter content, verifying truncation) through the same handle.
        let restored = b"[FrameGen]\r\nFGInput=ok\r\n";
        super::rewrite_open_file(&mut rw, restored).unwrap();
        drop(rw);
        assert_eq!(std::fs::read(&ini).unwrap(), restored);

        // Pinned directory handle refuses deletion while non-empty (ERROR_DIR_NOT_EMPTY = 145).
        let dir_handle = super::open_dir_for_pinned_delete(&sub).unwrap();
        let (failed, err) = super::delete_open_all(vec![(sub.clone(), dir_handle)]).unwrap_err();
        assert_eq!(failed, sub);
        assert_eq!(err.raw_os_error(), Some(145));
        assert!(sub.is_dir());

        // Removing the child lets the pinned directory handle delete the directory atomically.
        std::fs::remove_file(&ini).unwrap();
        let dir_handle = super::open_dir_for_pinned_delete(&sub).unwrap();
        super::delete_open_all(vec![(sub.clone(), dir_handle)]).unwrap();
        assert!(!sub.exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn create_new_exclusive_creates_atomically_and_refuses_existing_file() {
        let folder =
            std::env::temp_dir().join(format!("rl-create-new-exclusive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let target = folder.join("apps.json");

        // Creates a new file exclusively (`FILE_SHARE_READ` only) and blocks
        // concurrent writers, renames, and deletes while held open.
        let mut handle = super::create_new_exclusive(&target).unwrap();
        let write_err = std::fs::OpenOptions::new()
            .write(true)
            .open(&target)
            .unwrap_err();
        assert_eq!(write_err.raw_os_error(), Some(32));
        let rename_err = std::fs::rename(&target, folder.join("moved.json")).unwrap_err();
        assert_eq!(rename_err.raw_os_error(), Some(32));
        let remove_err = std::fs::remove_file(&target).unwrap_err();
        assert_eq!(remove_err.raw_os_error(), Some(32));
        super::rewrite_open_file(&mut handle, br#"{"apps":[]}"#).unwrap();
        drop(handle);
        assert_eq!(std::fs::read(&target).unwrap(), br#"{"apps":[]}"#);

        // Refuses an already-existing file with `AlreadyExists` without truncating it.
        let exists_err = super::create_new_exclusive(&target).unwrap_err();
        assert_eq!(exists_err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&target).unwrap(), br#"{"apps":[]}"#);

        // Created handle includes `DELETE` access so an aborted write can delete
        // directly through the open handle via `delete_open_all` without reopening.
        let aborted = folder.join("aborted-apps.json");
        let abort_handle = super::create_new_exclusive(&aborted).unwrap();
        assert!(aborted.is_file());
        super::delete_open_all(vec![(aborted.clone(), abort_handle)]).unwrap();
        assert!(!aborted.exists());

        std::fs::remove_dir_all(&folder).unwrap();
    }
}
