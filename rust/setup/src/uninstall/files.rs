//! Profile, Vulkan layer, package and staging folder removal during uninstall.
use super::is_package;
use crate::{log::line, payload, system};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY};

/// The note for a factory reset that left `left` (from [`remove_profile`])
/// in `root`; None when it removed everything.
pub(super) fn profile_note(root: &Path, left: &[PathBuf]) -> Option<String> {
    const LISTED: usize = 5;
    if left.is_empty() {
        return None;
    }
    let mut paths: Vec<String> = left
        .iter()
        .take(LISTED)
        .map(|path| path.display().to_string())
        .collect();
    if left.len() > LISTED {
        paths.push(format!("{} more", left.len() - LISTED));
    }
    Some(format!(
        "The factory reset could not delete everything in {}, so credentials, paired devices or their certificates may remain on this PC. Still there: {}. Close the programs using them and delete that folder.",
        root.display(),
        paths.join(", ")
    ))
}
/// Whether `name` names a copy setup moved aside from `root_name` itself:
/// `Butterpollo.untrusted-<seconds>` beside `Butterpollo`.
pub(super) fn is_untrusted_sibling(root_name: &str, name: &str) -> bool {
    name.strip_prefix(root_name)
        .is_some_and(|rest| rest.starts_with(".untrusted-"))
}
/// The `.untrusted-*` sibling folders of `root` (real folders only, beside
/// it). A factory reset deletes the whole data folder, these copies of it
/// included; anything else beside `root` is not setup's to delete.
pub(super) fn untrusted_siblings(root: &Path) -> Vec<PathBuf> {
    let (Some(parent), Some(root_name)) = (root.parent(), root.file_name()) else {
        return Vec::new();
    };
    let root_name = root_name.to_string_lossy();
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut siblings: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| is_untrusted_sibling(&root_name, &name.to_string_lossy()))
                && std::fs::symlink_metadata(path)
                    .is_ok_and(|meta| !is_reparse_point(&meta) && meta.is_dir())
        })
        .collect();
    siblings.sort();
    siblings
}
/// Delete `root` for a factory reset, all but `keep` (files inside it).
/// Every step is tried; what is still there afterwards is returned.
pub(super) fn remove_profile(root: &Path, keep: &[PathBuf]) -> Vec<PathBuf> {
    let keep: Vec<&PathBuf> = keep
        .iter()
        .filter(|keep| keep.starts_with(root) && keep.is_file())
        .collect();
    remove_profile_entries(root, &keep);
    let mut left = Vec::new();
    leftovers(root, &keep, &mut left);
    left
}
/// One file that cannot be deleted (open in an indexer or antivirus) stops
/// `remove_dir_all`; the rest of that folder is then deleted one by one.
pub(super) fn remove_profile_entries(root: &Path, keep: &[&PathBuf]) {
    if std::fs::symlink_metadata(root).is_ok_and(|meta| is_reparse_point(&meta)) {
        remove_link(root);
        return;
    }
    if keep.is_empty() && std::fs::remove_dir_all(root).is_ok() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if keep.contains(&&path) {
            continue;
        }
        let inside: Vec<&PathBuf> = keep
            .iter()
            .copied()
            .filter(|keep| keep.starts_with(&path))
            .collect();
        if std::fs::symlink_metadata(&path)
            .is_ok_and(|meta| !is_reparse_point(&meta) && meta.is_dir())
        {
            remove_profile_entries(&path, &inside);
        } else {
            // A link to a folder goes with remove_dir on Windows.
            let _ = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path));
        }
    }
    if keep.is_empty() {
        let _ = std::fs::remove_dir(root);
    }
}
/// What is still in `root` but `keep`: files, links, and folders that could
/// not be read; folders only through what is in them. Links are not followed.
pub(super) fn leftovers(root: &Path, keep: &[&PathBuf], left: &mut Vec<PathBuf>) {
    match root.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Ok(metadata) if !is_reparse_point(&metadata) && metadata.is_dir() => {}
        _ => {
            left.push(root.to_path_buf());
            return;
        }
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        left.push(root.to_path_buf());
        return;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            left.push(root.to_path_buf());
            return;
        };
        let path = entry.path();
        if keep.contains(&&path) {
            continue;
        }
        if std::fs::symlink_metadata(&path)
            .is_ok_and(|meta| !is_reparse_point(&meta) && meta.is_dir())
        {
            leftovers(&path, keep, left);
        } else {
            left.push(path);
        }
    }
}
/// The HDR Vulkan layer that the host registers from `install` while it runs.
pub(crate) fn remove_layers(install: &Path) {
    for value in system::values(HKEY_LOCAL_MACHINE, LAYERS, KEY_WOW64_64KEY) {
        if layer_in(&value, install) {
            system::delete_value(HKEY_LOCAL_MACHINE, LAYERS, &value, KEY_WOW64_64KEY);
        }
    }
    remove_stale_layers();
}
pub(super) const LAYERS: &str = "SOFTWARE\\Khronos\\Vulkan\\ImplicitLayers";
pub(super) const LAYER_MANIFEST: &str = "VkLayer_butterpollo_hdr.json";
/// Earlier install folders' HDR layers whose manifest is gone (the
/// ButterpolloRust folder before the rename): every Vulkan program would
/// still look for them.
pub(crate) fn remove_stale_layers() {
    for value in system::values(HKEY_LOCAL_MACHINE, LAYERS, KEY_WOW64_64KEY) {
        if stale_layer(&value, |path| path.exists()) {
            system::delete_value(HKEY_LOCAL_MACHINE, LAYERS, &value, KEY_WOW64_64KEY);
        }
    }
}
/// A layer value as a plain path: the host registers the folder it runs
/// from, which is verbatim (`\\?\C:\...`) when the service started it so.
pub(super) fn plain(value: &str) -> String {
    match value.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => value.strip_prefix(r"\\?\").unwrap_or(value).to_owned(),
    }
}
pub(super) fn layer_in(value: &str, install: &Path) -> bool {
    // With the separator, so removing ...\Butterpollo keeps ...\Butterpollo2's layer.
    let prefix = format!(
        "{}\\",
        plain(&install.display().to_string()).trim_end_matches('\\')
    )
    .to_ascii_lowercase();
    plain(value).to_ascii_lowercase().starts_with(&prefix)
}
pub(super) fn stale_layer(value: &str, exists: impl Fn(&Path) -> bool) -> bool {
    let path = PathBuf::from(plain(value));
    path.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(LAYER_MANIFEST))
        && !exists(&path)
}
/// The folder Rubylight installed into before its rename. Once nothing runs
/// from it, what can remain is empty folders (files deleted at a restart
/// leave theirs behind); they go, anything else in it stays.
pub(crate) fn remove_earlier_folder(install: &Path) {
    let earlier = system::program_files().join("ButterpolloRust");
    if !plain(&install.display().to_string()).eq_ignore_ascii_case(&earlier.display().to_string())
        && !is_package(&earlier)
    {
        remove_empty_folders(&earlier);
    }
}
/// Delete `folder` and its subfolders, deepest first, as long as they are
/// empty; a folder holding any file stays, with the folders above it. Links
/// are not followed: an empty folder elsewhere is not ours.
pub(super) fn remove_empty_folders(folder: &Path) {
    if !std::fs::symlink_metadata(folder)
        .is_ok_and(|meta| !is_reparse_point(&meta) && meta.is_dir())
    {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(folder) {
        for entry in entries.flatten() {
            let path = entry.path();
            if std::fs::symlink_metadata(&path)
                .is_ok_and(|meta| !is_reparse_point(&meta) && meta.is_dir())
            {
                remove_empty_folders(&path);
            }
        }
    }
    let _ = std::fs::remove_dir(folder);
}
/// Whether `a` and `b` name the same file (handling verbatim prefixes, case,
/// and 8.3 short names when both exist on disk).
pub(super) fn same_file_path(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (a.canonicalize(), b.canonicalize()) {
        return ca == cb;
    }
    plain(&a.display().to_string())
        .replace('/', "\\")
        .eq_ignore_ascii_case(&plain(&b.display().to_string()).replace('/', "\\"))
}
/// Delete what the installer put in `install`: the manifest's files, the
/// manifest, the uninstaller and driver folders carried over from Vibepollo.
/// Anything else stays, and so does every folder that is not empty then: the
/// install folder may also hold the user's own files. Returns the folders that
/// held a package file.
#[cfg(test)]
pub(super) fn remove_package(install: &Path) -> BTreeSet<PathBuf> {
    remove_package_with(install, None, &mut system::remove_file_later)
}
/// [`remove_package`] skipping `skip` (the running `uninstall.exe`, which the
/// post-exit `cmd.exe` step removes without queuing a reboot deletion) and
/// delegating file deletions to `later`.
pub(super) fn remove_package_with(
    install: &Path,
    skip: Option<&Path>,
    later: &mut dyn FnMut(&Path),
) -> BTreeSet<PathBuf> {
    let mut folders = BTreeSet::new();
    let mut remove = |path: PathBuf| {
        folders.extend(
            path.ancestors()
                .skip(1)
                .take_while(|folder| *folder != install && folder.starts_with(install))
                .map(Path::to_path_buf),
        );
        if skip.is_some_and(|skipped| same_file_path(&path, skipped)) {
            return;
        }
        later(&path);
    };
    if let Ok(entries) = payload::manifest(install) {
        for entry in entries {
            if let Ok(path) = payload::safe_join(install, &entry.path) {
                remove(path);
            }
        }
    }
    // Drivers carried over from Vibepollo are not in the manifest; only the
    // installer's own driver folders go, recognised by their script. Verify
    // neither `drivers` nor the child folder is a reparse point before recursing.
    let drivers_root = install.join("drivers");
    if std::fs::symlink_metadata(&drivers_root)
        .is_ok_and(|meta| !is_reparse_point(&meta) && meta.is_dir())
    {
        for folder in ["drivers\\display", "drivers\\gamepad"] {
            let folder = install.join(folder);
            if std::fs::symlink_metadata(&folder)
                .is_ok_and(|meta| !is_reparse_point(&meta) && meta.is_dir())
                && folder.join("install.ps1").is_file()
                && let Ok(files) = files_in(&folder)
            {
                files.into_iter().for_each(&mut remove);
            }
        }
    }
    remove(install.join("manifest.json"));
    remove(install.join("uninstall.exe"));
    // Deepest first, so a parent is empty by the time it comes up.
    for folder in folders.iter().rev() {
        let _ = std::fs::remove_dir(folder);
    }
    folders
}
/// Folders earlier versions shipped that are Rubylight's alone, with whatever
/// an update left in them: the Intel VPL (libvpl) licenses of 2.6.x.
pub(super) const LEGACY_FOLDERS: [&str; 1] = ["licenses\\libvpl"];
/// What `remove_package` leaves of the install folder besides the user's own
/// files: the legacy folders no manifest lists any more (an update deletes the
/// files a new version stops shipping, not their folders, and 3.0 stopped
/// shipping libvpl's), setup's staging folder, and the folders that were `touched` (held a package
/// file) or hold a legacy folder, once they are empty. Other empty folders are
/// the user's, in a folder they may have chosen themselves (D:\Games), and stay,
/// as does everything when `install` is a drive root. Everything stays inside
/// `install`: a link is removed itself, never followed.
pub(super) fn remove_leftover_folders(install: &Path, touched: &BTreeSet<PathBuf>) {
    if install.parent().is_none() {
        return;
    }
    let mut folders = touched.clone();
    for legacy in LEGACY_FOLDERS {
        // Every step must be a real folder: a junction at `licenses` would
        // lead the removal out of the install folder.
        let mut folder = install.to_path_buf();
        let real = Path::new(legacy).components().all(|part| {
            folder.push(part);
            std::fs::symlink_metadata(&folder)
                .is_ok_and(|meta| !is_reparse_point(&meta) && meta.is_dir())
        });
        if real {
            let _ = std::fs::remove_dir_all(&folder);
            folders.extend(
                folder
                    .ancestors()
                    .take_while(|folder| *folder != install && folder.starts_with(install))
                    .map(Path::to_path_buf),
            );
        }
    }
    remove_staging(&install.join(STAGING), &mut system::remove_file_later);
    // Deepest first, so a parent is empty by the time it comes up.
    for folder in folders.iter().rev() {
        let _ = std::fs::remove_dir(folder);
    }
}
/// Setup's staging folder in the install folder: packages being installed,
/// the previous version a transaction keeps for its rollback, and the
/// updater's downloads. No manifest lists it.
pub(super) const STAGING: &str = ".staging";
/// Delete the staging folder with everything in it: it is Rubylight's alone.
/// A link there is removed itself, never followed; a file of that name stays.
/// What can't go now (a file in use) is handed to `later`, as the package's
/// files are, and every failure is logged.
/// Whether `meta` is any Windows reparse point (symbolic link OR NTFS directory
/// junction). `file_type().is_symlink()` is false for NTFS junctions on Windows.
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0 || meta.file_type().is_symlink()
}
pub(super) fn remove_staging(staging: &Path, later: &mut dyn FnMut(&Path)) {
    match std::fs::symlink_metadata(staging) {
        Ok(meta) if is_reparse_point(&meta) => remove_link(staging),
        // remove_dir_all removes the links inside without following them.
        Ok(meta) if meta.is_dir() => {
            if let Err(error) = std::fs::remove_dir_all(staging) {
                line(format!(
                    "warning: {} could not be removed now: {error}; what is left goes at the next restart",
                    staging.display()
                ));
                remove_tree_later(staging, later);
            }
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => line(format!(
            "warning: {} could not be read: {error}",
            staging.display()
        )),
    }
}
/// Remove the junction or symbolic link `link` itself: on Windows a link to a
/// folder goes with remove_dir, one to a file with remove_file.
pub(super) fn remove_link(link: &Path) {
    if let Err(error) = std::fs::remove_dir(link).or_else(|_| std::fs::remove_file(link)) {
        line(format!(
            "warning: the link {} could not be removed: {error}",
            link.display()
        ));
    }
}
/// Hand every file in `folder` to `later`, then each folder that isn't empty
/// by then, deepest first. A link or junction is removed now or left: deleting
/// it at a restart (`MOVEFILE_DELAY_UNTIL_REBOOT`) might follow it.
pub(super) fn remove_tree_later(folder: &Path, later: &mut dyn FnMut(&Path)) {
    match std::fs::read_dir(folder) {
        Ok(entries) => {
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        line(format!(
                            "warning: listing {} failed: {error}",
                            folder.display()
                        ));
                        continue;
                    }
                };
                let path = entry.path();
                match std::fs::symlink_metadata(&path) {
                    Ok(meta) if is_reparse_point(&meta) => remove_link(&path),
                    Ok(meta) if meta.is_dir() => remove_tree_later(&path, later),
                    Ok(_) => later(&path),
                    Err(error) => line(format!(
                        "warning: reading {} failed: {error}",
                        path.display()
                    )),
                }
            }
        }
        Err(error) => line(format!(
            "warning: listing {} failed: {error}",
            folder.display()
        )),
    }
    if std::fs::remove_dir(folder).is_err() {
        later(folder);
    }
}
pub(super) fn files_in(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if is_reparse_point(&meta) {
            continue;
        }
        if meta.is_dir() {
            files.extend(files_in(&path)?);
        } else {
            files.push(path);
        }
    }
    Ok(files)
}
