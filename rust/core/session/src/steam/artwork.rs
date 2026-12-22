//! Local library-cache artwork lookup and Steam CDN store portrait URLs.
use super::shortcuts::{is_local_dir, leaf_is_local_dir, leaf_is_local_file};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

type Artwork = (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>);

#[derive(Clone, Copy)]
struct Validators {
    dir: fn(&Path) -> bool,
    leaf_dir: fn(&Path) -> bool,
    leaf_file: fn(&Path) -> bool,
}

impl Validators {
    const LOCAL: Self = Self {
        dir: is_local_dir,
        leaf_dir: leaf_is_local_dir,
        leaf_file: leaf_is_local_file,
    };
}

/// Filename index of a single directory built from one `read_dir` pass so
/// absent artwork candidates incur zero filesystem syscalls.
#[derive(Default)]
struct DirFiles {
    #[cfg(windows)]
    entries: HashMap<String, OsString>,
    #[cfg(not(windows))]
    entries: std::collections::HashSet<OsString>,
}

impl DirFiles {
    fn insert(&mut self, name: OsString) {
        #[cfg(windows)]
        {
            let key = name.to_string_lossy().to_ascii_lowercase();
            let exact = name.to_string_lossy() == key;
            if exact || !self.entries.contains_key(&key) {
                self.entries.insert(key, name);
            }
        }
        #[cfg(not(windows))]
        {
            self.entries.insert(name);
        }
    }

    fn get(&self, name: &str) -> Option<&OsStr> {
        #[cfg(windows)]
        {
            self.entries
                .get(&name.to_ascii_lowercase())
                .map(OsString::as_os_str)
        }
        #[cfg(not(windows))]
        {
            self.entries.get(OsStr::new(name)).map(OsString::as_os_str)
        }
    }

    fn find(&self, dir: &Path, name: &str, v: Validators) -> Option<PathBuf> {
        let exact = self.get(name)?;
        let candidate = dir.join(exact);
        (v.leaf_file)(&candidate).then_some(candidate)
    }
}

struct AppCacheDir {
    path: PathBuf,
    files: DirFiles,
    hashed: Vec<(PathBuf, DirFiles)>,
}

struct CacheDir {
    path: PathBuf,
    flat_files: DirFiles,
    app_dirs: HashMap<u32, OsString>,
    scanned_apps: HashMap<u32, Option<AppCacheDir>>,
}

impl CacheDir {
    fn scan(path: PathBuf) -> Self {
        let mut flat_files = DirFiles::default();
        let mut app_dirs = HashMap::new();
        if let Ok(entries) = std::fs::read_dir(&path) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(appid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) {
                    app_dirs.insert(appid, name.clone());
                }
                let is_plain_dir = entry
                    .file_type()
                    .is_ok_and(|ft| ft.is_dir() && !ft.is_symlink());
                if !is_plain_dir {
                    flat_files.insert(name);
                }
            }
        }
        Self {
            path,
            flat_files,
            app_dirs,
            scanned_apps: HashMap::new(),
        }
    }

    fn app_dir(&mut self, appid: u32, v: Validators) -> Option<&AppCacheDir> {
        if !self.app_dirs.contains_key(&appid) {
            return None;
        }
        if !self.scanned_apps.contains_key(&appid) {
            let scanned = self.scan_app_dir(appid, v);
            self.scanned_apps.insert(appid, scanned);
        }
        self.scanned_apps.get(&appid).and_then(Option::as_ref)
    }

    fn scan_app_dir(&self, appid: u32, v: Validators) -> Option<AppCacheDir> {
        let dir_name = self.app_dirs.get(&appid)?;
        let app_dir = self.path.join(dir_name);
        if !(v.leaf_dir)(&app_dir) {
            return None;
        }
        let entries = std::fs::read_dir(&app_dir).ok()?;
        let mut files = DirFiles::default();
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let path = app_dir.join(&name);
            match entry.file_type() {
                Ok(ft) if ft.is_dir() => subdirs.push(path),
                Ok(ft) if ft.is_symlink() => {
                    // Skip symlinks here (`leaf_dir` would reject them anyway), or check file via `find`.
                    files.insert(name);
                }
                Ok(_) => files.insert(name),
                Err(_) => {
                    subdirs.push(path);
                    files.insert(name);
                }
            }
        }
        subdirs.sort();
        let mut hashed = Vec::new();
        for subdir in subdirs {
            if !(v.leaf_dir)(&subdir) {
                continue;
            }
            let mut subfiles = DirFiles::default();
            if let Ok(subentries) = std::fs::read_dir(&subdir) {
                for entry in subentries.flatten() {
                    let is_plain_dir = entry
                        .file_type()
                        .is_ok_and(|ft| ft.is_dir() && !ft.is_symlink());
                    if !is_plain_dir {
                        subfiles.insert(entry.file_name());
                    }
                }
            }
            hashed.push((subdir, subfiles));
        }
        Some(AppCacheDir {
            path: app_dir,
            files,
            hashed,
        })
    }
}

struct GridDir {
    path: PathBuf,
    files: DirFiles,
}

impl GridDir {
    fn scan(path: PathBuf) -> Self {
        let mut files = DirFiles::default();
        if let Ok(entries) = std::fs::read_dir(&path) {
            for entry in entries.flatten() {
                let is_plain_dir = entry
                    .file_type()
                    .is_ok_and(|ft| ft.is_dir() && !ft.is_symlink());
                if !is_plain_dir {
                    files.insert(entry.file_name());
                }
            }
        }
        Self { path, files }
    }
}

struct RootDirs {
    caches: Vec<usize>,
    grids: Vec<usize>,
}

/// Pre-indexed Steam cache and grid folders shared across every game in a
/// discovery pass so directories and `<appid>` folders are scanned once.
pub(super) struct ArtworkIndex {
    validators: Validators,
    caches: Vec<CacheDir>,
    grids: Vec<GridDir>,
    roots: HashMap<String, RootDirs>,
}

fn root_key(path: &Path) -> String {
    #[cfg(windows)]
    {
        path.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_string_lossy().trim_end_matches('/').to_owned()
    }
}

impl ArtworkIndex {
    pub(super) fn new<'a>(
        roots: &[PathBuf],
        extra_libraries: impl IntoIterator<Item = &'a Path>,
    ) -> Self {
        let mut index = Self::with_validators(Validators::LOCAL);
        for root in roots {
            index.ensure_root(root);
        }
        for lib in extra_libraries {
            index.ensure_root(lib);
        }
        index
    }

    fn with_validators(validators: Validators) -> Self {
        Self {
            validators,
            caches: Vec::new(),
            grids: Vec::new(),
            roots: HashMap::new(),
        }
    }

    fn ensure_root(&mut self, root: &Path) -> &RootDirs {
        let key = root_key(root);
        if !self.roots.contains_key(&key) {
            let mut cache_indices = Vec::new();
            for cache in [
                root.join("appcache").join("librarycache"),
                root.join("librarycache"),
            ] {
                if (self.validators.dir)(&cache) {
                    let cache_key = root_key(&cache);
                    let idx = if let Some(pos) = self
                        .caches
                        .iter()
                        .position(|existing| root_key(&existing.path) == cache_key)
                    {
                        pos
                    } else {
                        let pos = self.caches.len();
                        self.caches.push(CacheDir::scan(cache));
                        pos
                    };
                    cache_indices.push(idx);
                }
            }
            let mut grid_indices = Vec::new();
            let userdata = root.join("userdata");
            if (self.validators.dir)(&userdata)
                && let Ok(users) = std::fs::read_dir(&userdata)
            {
                let mut user_dirs: Vec<PathBuf> = users
                    .flatten()
                    .map(|u| u.path())
                    .filter(|u| (self.validators.leaf_dir)(u))
                    .collect();
                user_dirs.sort();
                for user in user_dirs {
                    let config = user.join("config");
                    if !(self.validators.leaf_dir)(&config) {
                        continue;
                    }
                    let grid = config.join("grid");
                    if (self.validators.leaf_dir)(&grid) {
                        let grid_key = root_key(&grid);
                        let idx = if let Some(pos) = self
                            .grids
                            .iter()
                            .position(|existing| root_key(&existing.path) == grid_key)
                        {
                            pos
                        } else {
                            let pos = self.grids.len();
                            self.grids.push(GridDir::scan(grid));
                            pos
                        };
                        grid_indices.push(idx);
                    }
                }
            }
            self.roots.insert(
                key.clone(),
                RootDirs {
                    caches: cache_indices,
                    grids: grid_indices,
                },
            );
        }
        &self.roots[&key]
    }

    fn collect_dirs(&mut self, library: &Path, roots: &[PathBuf]) -> (Vec<usize>, Vec<usize>) {
        let mut cache_indices = Vec::new();
        let mut grid_indices = Vec::new();
        let mut seen_roots = Vec::new();
        for root in std::iter::once(library).chain(roots.iter().map(PathBuf::as_path)) {
            let key = root_key(root);
            if seen_roots.contains(&key) {
                continue;
            }
            seen_roots.push(key);
            let dirs = self.ensure_root(root);
            for &idx in &dirs.caches {
                if !cache_indices.contains(&idx) {
                    cache_indices.push(idx);
                }
            }
            for &idx in &dirs.grids {
                if !grid_indices.contains(&idx) {
                    grid_indices.push(idx);
                }
            }
        }
        (cache_indices, grid_indices)
    }

    fn flat_caches(&self, caches: &[usize], id: &str, suffixes: &[String]) -> Option<PathBuf> {
        let v = self.validators;
        for &idx in caches {
            let cache = &self.caches[idx];
            for suffix in suffixes {
                let name = format!("{id}{suffix}");
                if let Some(found) = cache.flat_files.find(&cache.path, &name, v) {
                    return Some(found);
                }
            }
        }
        None
    }

    fn flat_grids(
        &self,
        grids: &[usize],
        id: &str,
        rungame_id: Option<&str>,
        suffixes: &[&str],
    ) -> Option<PathBuf> {
        let v = self.validators;
        let find_with = |target_id: &str| {
            for &idx in grids {
                let grid = &self.grids[idx];
                for suffix in suffixes {
                    let name = format!("{target_id}{suffix}");
                    if let Some(found) = grid.files.find(&grid.path, &name, v) {
                        return Some(found);
                    }
                }
            }
            None
        };
        find_with(id).or_else(|| rungame_id.and_then(find_with))
    }

    fn nested_in(&mut self, caches: &[usize], appid: u32, names: &[String]) -> Option<PathBuf> {
        let v = self.validators;
        for &idx in caches {
            if let Some(app_dir) = self.caches[idx].app_dir(appid, v) {
                for name in names {
                    if let Some(found) = app_dir.files.find(&app_dir.path, name, v) {
                        return Some(found);
                    }
                }
            }
        }
        None
    }

    fn hashed_in(&mut self, caches: &[usize], appid: u32, names: &[String]) -> Option<PathBuf> {
        let v = self.validators;
        for &idx in caches {
            if let Some(app_dir) = self.caches[idx].app_dir(appid, v) {
                for (folder, files) in &app_dir.hashed {
                    for name in names {
                        if let Some(found) = files.find(folder, name, v) {
                            return Some(found);
                        }
                    }
                }
            }
        }
        None
    }

    /// Resolves `(portrait, hero, header, icon)` in a single pass for `appid`.
    pub(super) fn resolve(
        &mut self,
        appid: u32,
        library: &Path,
        roots: &[PathBuf],
    ) -> (
        Option<PathBuf>,
        Option<PathBuf>,
        Option<PathBuf>,
        Option<PathBuf>,
    ) {
        let (caches, grids) = self.collect_dirs(library, roots);
        let id = appid.to_string();
        let rungame_id =
            (appid >= 0x8000_0000).then(|| super::shortcut_rungameid(appid).to_string());
        let (portrait, header, icon) =
            self.resolve_artwork(&caches, &grids, appid, &id, rungame_id.as_deref());
        let hero = self.resolve_hero(&caches, &grids, appid, &id, rungame_id.as_deref());
        (portrait, hero, header, icon)
    }

    fn resolve_artwork(
        &mut self,
        caches: &[usize],
        grids: &[usize],
        appid: u32,
        id: &str,
        rungame_id: Option<&str>,
    ) -> Artwork {
        let images = |stem: &str| ["jpg", "png", "webp"].map(|ext| format!("{stem}.{ext}"));
        let portrait = self
            .flat_caches(caches, id, &images("_library_600x900_2x"))
            .or_else(|| self.nested_in(caches, appid, &images("library_600x900_2x")))
            .or_else(|| self.flat_caches(caches, id, &images("_library_600x900")))
            .or_else(|| self.nested_in(caches, appid, &images("library_600x900")))
            .or_else(|| {
                // Older hashed folders hold library_capsule, newer apps library_600x900.
                let mut names = images("library_capsule").to_vec();
                names.extend(images("library_600x900"));
                self.hashed_in(caches, appid, &names)
            })
            .or_else(|| {
                self.flat_grids(
                    grids,
                    id,
                    rungame_id,
                    &["p.png", "p.jpg", "p.jpeg", "p.webp", "_p.png", "_p.jpg"],
                )
            });
        let header = self
            .flat_caches(caches, id, &images("_header"))
            .or_else(|| self.nested_in(caches, appid, &images("header")))
            .or_else(|| self.hashed_in(caches, appid, &images("library_header")))
            .or_else(|| {
                self.flat_grids(
                    grids,
                    id,
                    rungame_id,
                    &["_hero.png", "_hero.jpg", "_hero.webp"],
                )
            });
        let icon = self
            .flat_caches(caches, id, &images("_icon"))
            .or_else(|| self.nested_in(caches, appid, &images("icon")))
            .or_else(|| {
                self.flat_grids(
                    grids,
                    id,
                    rungame_id,
                    &["_icon.png", "_icon.jpg", ".png", ".jpg"],
                )
            });
        (portrait, header, icon)
    }

    fn resolve_hero(
        &mut self,
        caches: &[usize],
        grids: &[usize],
        appid: u32,
        id: &str,
        rungame_id: Option<&str>,
    ) -> Option<PathBuf> {
        let images = |stem: &str| ["jpg", "jpeg", "png"].map(|ext| format!("{stem}.{ext}"));
        self.flat_grids(
            grids,
            id,
            rungame_id,
            &["_hero.png", "_hero.jpg", "_hero.jpeg"],
        )
        .or_else(|| self.flat_caches(caches, id, &images("_library_hero_2x")))
        .or_else(|| self.nested_in(caches, appid, &images("library_hero_2x")))
        .or_else(|| self.flat_caches(caches, id, &images("_library_hero")))
        .or_else(|| self.nested_in(caches, appid, &images("library_hero")))
        .or_else(|| self.hashed_in(caches, appid, &images("library_hero")))
        .or_else(|| self.flat_caches(caches, id, &images("_header")))
        .or_else(|| self.nested_in(caches, appid, &images("header")))
        .or_else(|| self.hashed_in(caches, appid, &images("library_header")))
    }
}

/// Wide hero artwork from Steam's library cache (`library_hero`), the user's
/// custom grid (`_hero`), or falling back to Steam's landscape header artwork.
/// Rejects reparse points on target and parent components before touching files.
pub fn hero_artwork(appid: u32, library: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let mut index = ArtworkIndex::with_validators(Validators::LOCAL);
    let (caches, grids) = index.collect_dirs(library, roots);
    let id = appid.to_string();
    let rungame_id = (appid >= 0x8000_0000).then(|| super::shortcut_rungameid(appid).to_string());
    index.resolve_hero(&caches, &grids, appid, &id, rungame_id.as_deref())
}

/// Portrait, header and icon from Steam's library cache, or the user's
/// custom grid artwork. Rejects reparse points on target and parent components
/// before touching files.
pub fn artwork(appid: u32, library: &Path, roots: &[PathBuf]) -> Artwork {
    let mut index = ArtworkIndex::with_validators(Validators::LOCAL);
    let (caches, grids) = index.collect_dirs(library, roots);
    let id = appid.to_string();
    let rungame_id = (appid >= 0x8000_0000).then(|| super::shortcut_rungameid(appid).to_string());
    index.resolve_artwork(&caches, &grids, appid, &id, rungame_id.as_deref())
}

/// Steam's store portrait at its fixed CDN path. Newer apps publish it only
/// under the content-hash folder, see [`hashed_store_portrait_url`].
pub fn store_portrait_url(appid: u32) -> String {
    format!(
        "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{appid}/library_600x900_2x.jpg"
    )
}
/// The CDN's 2x portrait in the same content-hash folder as a cached
/// `<appid>/<40 hex>/library_600x900.*` or `library_capsule.*`, as Steam
/// serves it for apps without a fixed-path portrait.
pub fn hashed_store_portrait_url(appid: u32, local: &Path) -> Option<String> {
    let hash = local.parent()?.file_name()?.to_str()?;
    let stem = local.file_stem()?.to_str()?;
    let hex = hash.len() == 40 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (hex && matches!(stem, "library_600x900" | "library_capsule")).then(|| {
        format!(
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{appid}/{hash}/{stem}_2x.jpg"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::is_reparse_point;
    use super::*;

    fn test_dir_ok(path: &Path) -> bool {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return false;
        };
        !is_reparse_point(&meta) && meta.is_dir()
    }

    fn test_file_ok(path: &Path) -> bool {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return false;
        };
        !is_reparse_point(&meta) && meta.is_file()
    }

    const TEST_VALIDATORS: Validators = Validators {
        dir: test_dir_ok,
        leaf_dir: test_dir_ok,
        leaf_file: test_file_ok,
    };

    #[test]
    fn artwork_index_deduplicates_roots_and_preserves_precedence() {
        let temp = tempfile::tempdir().unwrap();
        let steam = temp.path().join("Steam");
        let extra_lib = temp.path().join("Library");
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let cache_steam = steam.join("appcache").join("librarycache");
        let cache_lib = extra_lib.join("librarycache");
        let grid = steam
            .join("userdata")
            .join("1001")
            .join("config")
            .join("grid");
        std::fs::create_dir_all(cache_steam.join("570").join(hash)).unwrap();
        std::fs::create_dir_all(&cache_lib).unwrap();
        std::fs::create_dir_all(&grid).unwrap();

        let expected_portrait = cache_steam
            .join("570")
            .join(hash)
            .join("library_600x900.jpg");
        let expected_hero = grid.join("570_hero.png");
        let expected_header = cache_steam.join("570_header.jpg");
        let expected_icon = cache_steam.join("570").join("icon.png");
        std::fs::write(&expected_portrait, b"portrait").unwrap();
        std::fs::write(&expected_hero, b"hero").unwrap();
        std::fs::write(&expected_header, b"header").unwrap();
        std::fs::write(&expected_icon, b"icon").unwrap();
        // Lower-priority duplicate in `extra_lib` must lose when `steam` has the same tier,
        // while `extra_lib` as `library` wins when it has a higher-priority file.
        let lib_portrait = cache_lib.join("570_library_600x900_2x.png");
        std::fs::write(&lib_portrait, b"lib2x").unwrap();

        let mut index = ArtworkIndex::with_validators(TEST_VALIDATORS);
        let roots = vec![steam.clone(), steam.clone()];
        index.ensure_root(&steam);
        index.ensure_root(&extra_lib);
        assert_eq!(index.caches.len(), 2);
        assert_eq!(index.grids.len(), 1);

        let (portrait, hero, header, icon) = index.resolve(570, &steam, &roots);
        assert_eq!(portrait.as_deref(), Some(expected_portrait.as_path()));
        assert_eq!(hero.as_deref(), Some(expected_hero.as_path()));
        assert_eq!(header.as_deref(), Some(expected_header.as_path()));
        assert_eq!(icon.as_deref(), Some(expected_icon.as_path()));

        // Library-first order still prefers `extra_lib`'s higher-priority 2x flat portrait.
        let (lib_p, _, _, _) = index.resolve(570, &extra_lib, &roots);
        assert_eq!(lib_p.as_deref(), Some(lib_portrait.as_path()));
    }

    // Unix test symlink helper; Windows uses junctions in steam/tests/shortcuts.rs.
    #[cfg(unix)]
    #[test]
    fn artwork_index_rejects_symlinks_on_files_and_subdirectories() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let steam = temp.path().join("Steam");
        let cache = steam.join("appcache").join("librarycache");
        let app_dir = cache.join("730");
        let target = temp.path().join("secret.png");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(&target, b"secret").unwrap();

        symlink(&target, cache.join("730_header.png")).unwrap();
        let target_dir = temp.path().join("outside_dir");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::write(target_dir.join("library_600x900.jpg"), b"secret").unwrap();
        symlink(
            &target_dir,
            app_dir.join("0123456789abcdef0123456789abcdef01234567"),
        )
        .unwrap();

        let mut index = ArtworkIndex::with_validators(TEST_VALIDATORS);
        let (portrait, hero, header, icon) =
            index.resolve(730, &steam, std::slice::from_ref(&steam));
        assert_eq!((portrait, hero, header, icon), (None, None, None, None));
    }
}
