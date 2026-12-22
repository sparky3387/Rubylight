//! Steam executable launch resolution, library app identification, and VAC checks.
use super::{Vdf, appinfo_entries, installed, libraries, manifests, on_this_pc, same_path};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

/// How Steam starts an installed game on Windows ([`game_executable`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub exe: PathBuf,
    pub install_dir: PathBuf,
    /// The launch option's `arguments`, which Steam passes the .exe.
    pub arguments: String,
    /// Whether the store lists Valve Anti-Cheat for it (`common/category`
    /// `category_8`).
    pub vac: bool,
}

/// The .exe Steam starts for `appid` on Windows and the game's install
/// folder: the app cache's first launch option for Windows that is no
/// beta's and starts an .exe below the folder, a 64-bit one first.
pub fn game_executable(appid: u32, roots: &[PathBuf]) -> Result<Launch, String> {
    let install_dir = libraries(roots)
        .iter()
        .find_map(|steamapps| {
            let manifest = steamapps.join(format!("appmanifest_{appid}.acf"));
            installed(steamapps, &manifest).map(|(_, _, folder)| folder)
        })
        .ok_or_else(|| format!("Steam app {appid} is not installed"))?;
    let info = cached_app(appid, roots)?;
    let (relative, arguments) = launch_executable(&info)
        .ok_or_else(|| format!("Steam app {appid} has no launch option that starts an .exe"))?;
    let parts: Vec<&str> = relative
        .split(['\\', '/'])
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts.iter().any(|part| *part == ".." || part.contains(':')) {
        return Err(format!(
            "Steam app {appid} starts {relative}, outside its folder"
        ));
    }
    let exe = parts
        .iter()
        .fold(install_dir.clone(), |path, part| path.join(part));
    if !exe.is_file() {
        return Err(format!(
            "{} is missing: verify the game's files in Steam",
            exe.display()
        ));
    }
    Ok(Launch {
        exe,
        install_dir,
        arguments,
        vac: vac(&info),
    })
}

/// The Steam app an .exe in a Steam library belongs to ([`library_app`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryApp {
    pub appid: u32,
    pub install_dir: PathBuf,
    /// As [`Launch::vac`].
    pub vac: bool,
}

/// The Steam app whose install folder holds `exe`, an .exe started directly
/// with `arguments`: for `<library>\steamapps\common\<installdir>\...`, an
/// app of that library's `appmanifest_<id>.acf` files with the same
/// `installdir` (in any case), with its Valve Anti-Cheat flag from the app
/// cache, as a link to the app gives it ([`game_executable`]).
///
/// None only for an .exe in no `steamapps\common`, or in one that no Steam
/// installation of `roots` lists and whose manifests name no app there: a
/// plain folder. An app's files in a library no installation lists are
/// refused, as Steam's flag for them can't be trusted, and so is a folder
/// of a listed library that no manifest names, or an app the cache does
/// not list. Several apps in one folder (Half-Life 2 and its episodes)
/// narrow to [`one_of`] them. Nothing is opened for a path off this PC's
/// drives.
pub fn library_app(
    exe: &Path,
    arguments: &str,
    roots: &[PathBuf],
) -> Result<Option<LibraryApp>, String> {
    let Some((steamapps, folder, relative)) = library_folder(exe) else {
        return Ok(None);
    };
    let named: Vec<(u32, PathBuf)> = manifests(&steamapps)
        .iter()
        .filter_map(|manifest| {
            let (appid, state, install_dir) = installed(&steamapps, manifest)?;
            state
                .get("installdir")
                .and_then(Vdf::text)
                .is_some_and(|name| {
                    name.trim_end_matches(['\\', '/'])
                        .eq_ignore_ascii_case(&folder)
                })
                .then_some((appid, install_dir))
        })
        .collect();
    let listed = libraries(roots)
        .iter()
        .any(|library| same_library(library, &steamapps));
    match (named.first(), listed) {
        (None, false) => return Ok(None),
        (None, true) => {
            return Err(format!(
                "{} is in Steam's library {}, but no Steam app there installs to {folder}: verify the game's files in Steam",
                exe.display(),
                steamapps.display()
            ));
        }
        (Some((appid, _)), false) => {
            return Err(format!(
                "{} is Steam app {appid}'s, but no Steam installation on this PC lists its library {}: start Steam once while signed in, or start the game from its Steam link",
                exe.display(),
                steamapps.display()
            ));
        }
        (Some(_), true) => {}
    }
    let wanted: BTreeSet<u32> = named.iter().map(|(appid, _)| *appid).collect();
    let infos = cached_apps(&wanted, roots);
    if let Some(appid) = wanted.iter().find(|appid| !infos.contains_key(appid)) {
        return Err(not_cached(*appid));
    }
    let candidates: Vec<(u32, &Vdf)> = named
        .iter()
        .map(|(appid, _)| (*appid, &infos[appid]))
        .collect();
    let (appid, vac) = one_of(&candidates, &relative, arguments).ok_or_else(|| {
        let ids: Vec<String> = wanted.iter().map(u32::to_string).collect();
        format!(
            "Steam apps {} install to {folder}, and none of them starts {relative}: start the game from its Steam link",
            ids.join(", ")
        )
    })?;
    // Every candidate installs to the folder.
    let install_dir = named[0].1.clone();
    Ok(Some(LibraryApp {
        appid,
        install_dir,
        vac,
    }))
}

/// The app an .exe at `relative` in their shared install folder, started
/// with `arguments`, belongs to among `candidates`, and whether Valve
/// Anti-Cheat comes with it. One app is its own. Of several, those whose
/// launch option starts the .exe; then those whose option's arguments the
/// .exe's include, the most of them (Half-Life 2: Episode One is `hl2.exe
/// -game episodic`); then games before tools and demos. The lowest app id
/// stands for those left. Valve Anti-Cheat comes with it when any app that
/// starts the .exe has it: the arguments only choose the app id, and the
/// .exe may still load the anti-cheat app's game. None when several share
/// the folder and none starts the .exe.
fn one_of(candidates: &[(u32, &Vdf)], relative: &str, arguments: &str) -> Option<(u32, bool)> {
    if let [(appid, info)] = candidates {
        return Some((*appid, vac(info)));
    }
    // `-game "cstrike"` is `-game cstrike`.
    let tokens = |arguments: &str| -> Vec<String> {
        arguments
            .split_whitespace()
            .map(|token| token.trim_matches('"').to_ascii_lowercase())
            .filter(|token| !token.is_empty())
            .collect()
    };
    let given = tokens(arguments);
    // Each app that starts the .exe, with the most of its options' arguments
    // the .exe has, when all of one option's are.
    let starting: Vec<(u32, &Vdf, Option<usize>)> = candidates
        .iter()
        .filter_map(|(appid, info)| {
            let options: Vec<String> = launch_options(info)
                .into_iter()
                .filter(|(exe, _)| {
                    exe.replace('/', "\\")
                        .trim_start_matches(".\\")
                        .trim_start_matches('\\')
                        .eq_ignore_ascii_case(relative)
                })
                .map(|(_, arguments)| arguments)
                .collect();
            let matched = options
                .iter()
                .filter_map(|option| {
                    let tokens = tokens(option);
                    tokens
                        .iter()
                        .all(|token| given.contains(token))
                        .then_some(tokens.len())
                })
                .max();
            (!options.is_empty()).then_some((*appid, *info, matched))
        })
        .collect();
    let best = starting.iter().filter_map(|(_, _, matched)| *matched).max();
    let mut left: Vec<(u32, &Vdf)> = starting
        .iter()
        .filter(|(_, _, matched)| best.is_none() || *matched == best)
        .map(|(appid, info, _)| (*appid, *info))
        .collect();
    let game = |info: &Vdf| {
        info.at(&["common", "type"])
            .and_then(Vdf::text)
            .is_some_and(|kind| kind.eq_ignore_ascii_case("game"))
    };
    if left.iter().any(|(_, info)| game(info)) {
        left.retain(|(_, info)| game(info));
    }
    let appid = left.iter().map(|(appid, _)| *appid).min()?;
    Some((appid, starting.iter().any(|(_, info, _)| vac(info))))
}

/// The executables and arguments of an app's launch options for Windows
/// that are no beta's.
fn launch_options(info: &Vdf) -> Vec<(String, String)> {
    let Some(options) = info.at(&["config", "launch"]) else {
        return vec![];
    };
    options
        .entries()
        .iter()
        .filter_map(|(_, option)| {
            let config = |key: &str| {
                option
                    .at(&["config", key])
                    .and_then(Vdf::text)
                    .unwrap_or("")
                    .to_ascii_lowercase()
            };
            let windows = config("oslist").is_empty() || config("oslist").contains("windows");
            let executable = option.get("executable").and_then(Vdf::text)?.trim();
            let arguments = option.get("arguments").and_then(Vdf::text).unwrap_or("");
            (windows && config("betakey").is_empty())
                .then(|| (executable.to_string(), arguments.trim().to_string()))
        })
        .collect()
}

/// Whether two `steamapps` folders on this PC's drives are one, also when
/// spelled differently (a junction, a short name, another case).
fn same_library(a: &Path, b: &Path) -> bool {
    same_path(a, b)
        || (on_this_pc(a)
            && on_this_pc(b)
            && matches!(
                (std::fs::canonicalize(a), std::fs::canonicalize(b)),
                (Ok(a), Ok(b)) if a == b
            ))
}

/// For an .exe below `<library>\steamapps\common\<folder>`, on this PC's
/// drives: that `steamapps` folder, `<folder>`, and the .exe's path below
/// it. Tries the path lexically first so a game folder moved elsewhere and
/// linked back into `steamapps\common` (`mklink /J`) still resolves to its
/// Steam app, then falls back to `canonicalize` for an alias pointing into a
/// Steam library.
pub(super) fn library_folder(exe: &Path) -> Option<(PathBuf, String, String)> {
    library_folder_lexical(exe).or_else(|| {
        let canonical = std::fs::canonicalize(exe).ok()?;
        library_folder_lexical(&canonical)
    })
}

fn library_folder_lexical(source: &Path) -> Option<(PathBuf, String, String)> {
    let local = super::local_path(&source.to_string_lossy())?;
    let separator = if local.starts_with('/') { "/" } else { "\\" };
    let mut raw = local.split(separator);
    let root = raw.next()?;
    let mut parts: Vec<&str> = vec![root];
    for part in raw {
        match part {
            "" | "." => {}
            ".." => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            other => parts.push(other),
        }
    }
    let is = |at: usize, name: &str| parts.get(at).is_some_and(|p| p.eq_ignore_ascii_case(name));
    // The last `steamapps\common` with a folder and something in it below.
    let at = (1..parts.len().saturating_sub(3))
        .rev()
        .find(|&at| is(at, "steamapps") && is(at + 1, "common"))?;
    let library = PathBuf::from(parts[..=at].join(separator));
    let game_folder = &parts[at + 2];
    if let Ok(common_real) = std::fs::canonicalize(library.join("common").join(game_folder))
        && !on_this_pc(&common_real)
    {
        return None;
    }
    if let Ok(exe_real) = std::fs::canonicalize(source)
        && !on_this_pc(&exe_real)
    {
        return None;
    }
    Some((
        library,
        (*game_folder).to_string(),
        parts[at + 3..].join("\\"),
    ))
}

/// `appid`'s entry in the app cache of the first of `roots` that has one.
fn cached_app(appid: u32, roots: &[PathBuf]) -> Result<Vdf, String> {
    cached_apps(&BTreeSet::from([appid]), roots)
        .remove(&appid)
        .ok_or_else(|| not_cached(appid))
}

type AppEntriesStamp = (PathBuf, u64, std::time::SystemTime);

struct AppEntriesCache {
    stamp: AppEntriesStamp,
    entries: BTreeMap<u32, Option<Vdf>>,
}

static APP_ENTRIES: std::sync::Mutex<Option<AppEntriesCache>> = std::sync::Mutex::new(None);
const MAX_CACHED_APPINFO_ENTRIES: usize = 256;

/// Reads `wanted` from the app cache at `path`, enforcing [`super::MAX_APPINFO_BYTES`],
/// rejecting reparse points, and caching entries by `(path, len, mtime)` across
/// repeated launch checks.
pub(super) fn cached_apps_in_path(
    path: &Path,
    wanted: &BTreeSet<u32>,
) -> Option<BTreeMap<u32, Vdf>> {
    cached_apps_in_path_with(path, wanted, || {})
}

#[inline(always)]
fn cached_apps_in_path_with(
    path: &Path,
    wanted: &BTreeSet<u32>,
    mut after_unlock: impl FnMut(),
) -> Option<BTreeMap<u32, Vdf>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if super::shortcuts::is_reparse_point(&meta)
        || !meta.is_file()
        || meta.len() > super::MAX_APPINFO_BYTES
    {
        return None;
    }
    if wanted.is_empty() {
        return Some(BTreeMap::new());
    }
    let stamp = meta
        .modified()
        .ok()
        .map(|modified| (path.to_owned(), meta.len(), modified));
    if let Some(stamp) = &stamp {
        let cache = APP_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.as_ref().filter(|c| &c.stamp == stamp) {
            let mut result = BTreeMap::new();
            let mut missing = BTreeSet::new();
            for &id in wanted {
                match cached.entries.get(&id) {
                    Some(Some(vdf)) => {
                        result.insert(id, vdf.clone());
                    }
                    Some(None) => {}
                    None => {
                        missing.insert(id);
                    }
                }
            }
            if missing.is_empty() {
                return Some(result);
            }
            drop(cache);
            after_unlock();
            let data = super::read_appinfo_capped(path)?;
            let parsed = appinfo_entries(&data, &missing);
            for (&id, vdf) in &parsed {
                result.insert(id, vdf.clone());
            }
            let mut cache = APP_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
            let entry = match cache.as_mut().filter(|c| &c.stamp == stamp) {
                Some(existing) => {
                    let additions = missing
                        .iter()
                        .filter(|id| !existing.entries.contains_key(id))
                        .count();
                    if existing.entries.len().saturating_add(additions) > MAX_CACHED_APPINFO_ENTRIES
                    {
                        existing.entries.clear();
                    }
                    existing
                }
                None => {
                    *cache = Some(AppEntriesCache {
                        stamp: stamp.clone(),
                        entries: BTreeMap::new(),
                    });
                    cache.as_mut().unwrap()
                }
            };
            for id in missing {
                if !entry.entries.contains_key(&id)
                    && entry.entries.len() >= MAX_CACHED_APPINFO_ENTRIES
                {
                    break;
                }
                entry.entries.insert(id, parsed.get(&id).cloned());
            }
            for (&id, vdf) in &result {
                if entry.entries.len() >= MAX_CACHED_APPINFO_ENTRIES {
                    break;
                }
                entry.entries.entry(id).or_insert_with(|| Some(vdf.clone()));
            }
            return Some(result);
        }
    }
    let data = super::read_appinfo_capped(path)?;
    let parsed = appinfo_entries(&data, wanted);
    if let Some(stamp) = stamp {
        let mut entries = BTreeMap::new();
        for &id in wanted.iter().take(MAX_CACHED_APPINFO_ENTRIES) {
            entries.insert(id, parsed.get(&id).cloned());
        }
        *APP_ENTRIES.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(AppEntriesCache { stamp, entries });
    }
    Some(parsed)
}

/// The entries of `wanted` in the app cache of the first of `roots` that
/// has one.
fn cached_apps(wanted: &BTreeSet<u32>, roots: &[PathBuf]) -> BTreeMap<u32, Vdf> {
    roots
        .iter()
        .filter(|root| on_this_pc(root))
        .find_map(|root| cached_apps_in_path(&root.join("appcache").join("appinfo.vdf"), wanted))
        .unwrap_or_default()
}

fn not_cached(appid: u32) -> String {
    format!("Steam's app cache does not list app {appid}: start it once in Steam")
}

/// Whether the store lists Valve Anti-Cheat for an app (`common/category`
/// `category_8`).
fn vac(info: &Vdf) -> bool {
    info.at(&["common", "category", "category_8"])
        .and_then(Vdf::text)
        .is_some_and(|flag| flag.trim() == "1")
}

/// Whether Steam lists Valve Anti-Cheat for a game: for a Steam game's link
/// (`appid`) its app cache entry's flag, for an .exe started directly its
/// Steam app's ([`library_app`]), and none for an .exe in a plain folder.
/// An error when Steam can't say.
pub fn valve_anti_cheat(
    appid: Option<u32>,
    exe: &Path,
    arguments: &str,
    roots: &[PathBuf],
) -> Result<bool, String> {
    match appid {
        Some(appid) => cached_app(appid, roots).map(|info| vac(&info)),
        None => Ok(library_app(exe, arguments, roots)?.is_some_and(|app| app.vac)),
    }
}

/// The executable of the launch option (`config/launch`) Steam starts on
/// Windows, relative to the install folder, and its arguments.
fn launch_executable(info: &Vdf) -> Option<(String, String)> {
    let options = info.at(&["config", "launch"])?.entries();
    options
        .iter()
        .filter_map(|(_, option)| {
            let executable = option.get("executable").and_then(Vdf::text)?.trim();
            let config = |key: &str| {
                option
                    .at(&["config", key])
                    .and_then(Vdf::text)
                    .unwrap_or("")
                    .to_ascii_lowercase()
            };
            let windows = config("oslist").is_empty() || config("oslist").contains("windows");
            let kind = option
                .get("type")
                .and_then(Vdf::text)
                .unwrap_or("")
                .to_ascii_lowercase();
            (windows
                && config("betakey").is_empty()
                && executable.to_ascii_lowercase().ends_with(".exe")
                && matches!(kind.as_str(), "" | "default" | "none"))
            .then(|| {
                let arguments = option.get("arguments").and_then(Vdf::text).unwrap_or("");
                (
                    config("osarch") == "32",
                    (executable.to_string(), arguments.trim().to_string()),
                )
            })
        })
        // 64-bit first, then Steam's order.
        .min_by_key(|(only_32, _)| *only_32)
        .map(|(_, launch)| launch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_folder_normalizes_dot_dot_and_verbatim_paths_inside_steam_library() {
        assert_eq!(
            library_folder(Path::new(
                r"C:\Steam\steamapps\common\CSGO\game\bin\win64\..\win64\cs2.exe"
            )),
            Some((
                PathBuf::from(r"C:\Steam\steamapps"),
                "CSGO".into(),
                r"game\bin\win64\cs2.exe".into()
            ))
        );
        assert_eq!(
            library_folder(Path::new(
                r"C:\Steam\steamapps\common\Other\..\CSGO\game\bin\win64\cs2.exe"
            )),
            Some((
                PathBuf::from(r"C:\Steam\steamapps"),
                "CSGO".into(),
                r"game\bin\win64\cs2.exe".into()
            ))
        );
        assert_eq!(
            library_folder(Path::new(
                r"\\?\C:\Steam\steamapps\common\CSGO\game\bin\win64\..\win64\cs2.exe"
            )),
            Some((
                PathBuf::from(r"C:\Steam\steamapps"),
                "CSGO".into(),
                r"game\bin\win64\cs2.exe".into()
            ))
        );
        assert_eq!(
            library_folder(Path::new(r"\\.\C:\Steam\steamapps\common\CSGO\cs2.exe")),
            Some((
                PathBuf::from(r"C:\Steam\steamapps"),
                "CSGO".into(),
                "cs2.exe".into()
            ))
        );
        // Traversing out of `steamapps\common` is no longer in the library.
        assert_eq!(
            library_folder(Path::new(
                r"D:\Steam\steamapps\common\Game\..\..\..\Other\g.exe"
            )),
            None
        );
    }

    #[test]
    fn vac_check_is_not_bypassed_by_dot_dot_or_verbatim_prefix() {
        let root = tempfile::tempdir().unwrap();
        let steamapps = root.path().join("steamapps");
        let bin = steamapps
            .join("common")
            .join("CSGO")
            .join("game")
            .join("bin")
            .join("win64");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("cs2.exe"), b"MZ").unwrap();
        std::fs::write(
            steamapps.join("appmanifest_730.acf"),
            "\"AppState\" { \"appid\" \"730\" \"installdir\" \"CSGO\" }",
        )
        .unwrap();
        let mut kv = Vec::new();
        for key in ["appinfo", "common", "category"] {
            kv.push(0x00);
            kv.extend(key.as_bytes());
            kv.push(0);
        }
        kv.push(0x01);
        kv.extend(b"category_8\0");
        kv.extend(b"1\0");
        kv.extend([0x08; 5]);
        let mut data = 0x0756_4428u32.to_le_bytes().to_vec();
        data.extend(1u32.to_le_bytes());
        data.extend(730u32.to_le_bytes());
        data.extend(((60 + kv.len()) as u32).to_le_bytes());
        data.extend([0; 60]);
        data.extend(kv);
        data.extend(0u32.to_le_bytes());
        std::fs::create_dir_all(root.path().join("appcache")).unwrap();
        std::fs::write(root.path().join("appcache/appinfo.vdf"), data).unwrap();

        let roots = [root.path().to_path_buf()];
        let traversal = bin.join("..").join("win64").join("cs2.exe");
        let mut paths = vec![traversal.clone()];
        if cfg!(windows) {
            for path in [bin.join("cs2.exe"), traversal] {
                paths.push(PathBuf::from(format!(r"\\?\{}", path.display())));
            }
        }
        for exe in &paths {
            assert_eq!(
                valve_anti_cheat(None, exe, "", &roots),
                Ok(true),
                "{}",
                exe.display()
            );
        }
    }

    static APP_CACHE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn build_appinfo_v29(apps: &[(u32, &str)]) -> Vec<u8> {
        let keys = ["appinfo", "common", "name"];
        let mut data = 0x0756_4429u32.to_le_bytes().to_vec();
        data.extend(1u32.to_le_bytes());
        data.extend([0; 8]);
        for &(appid, name) in apps {
            let mut kv = vec![0x00];
            kv.extend(0u32.to_le_bytes());
            kv.push(0x00);
            kv.extend(1u32.to_le_bytes());
            kv.push(0x01);
            kv.extend(2u32.to_le_bytes());
            kv.extend(name.as_bytes());
            kv.push(0);
            kv.extend([0x08, 0x08, 0x08]);
            data.extend(appid.to_le_bytes());
            data.extend(((60 + kv.len()) as u32).to_le_bytes());
            data.extend([0; 60]);
            data.extend(&kv);
        }
        data.extend(0u32.to_le_bytes());
        let table = data.len() as u64;
        data[8..16].copy_from_slice(&table.to_le_bytes());
        data.extend((keys.len() as u32).to_le_bytes());
        for key in keys {
            data.extend(key.as_bytes());
            data.push(0);
        }
        data
    }

    #[test]
    fn cached_apps_in_path_enforces_size_cap_reparse_and_stamp_cache() {
        let _guard = APP_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().unwrap();
        let appcache = root.path().join("appcache");
        std::fs::create_dir_all(&appcache).unwrap();
        let path = appcache.join("appinfo.vdf");
        let data = build_appinfo_v29(&[(70, "Alpha")]);
        std::fs::write(&path, &data).unwrap();

        let wanted = BTreeSet::from([70]);
        let first = cached_apps_in_path(&path, &wanted).unwrap();
        assert_eq!(
            first[&70].at(&["common", "name"]).and_then(Vdf::text),
            Some("Alpha")
        );

        // Same size and mtime: returns cached entry without re-reading disk.
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let at = data.windows(5).position(|w| w == b"Alpha").unwrap();
        let mut modified_bytes = data.clone();
        modified_bytes[at..at + 5].copy_from_slice(b"Bravo");
        std::fs::write(&path, &modified_bytes).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        let hit = cached_apps_in_path(&path, &wanted).unwrap();
        assert_eq!(
            hit[&70].at(&["common", "name"]).and_then(Vdf::text),
            Some("Alpha")
        );

        // New mtime invalidates cache.
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified + std::time::Duration::from_secs(2))
            .unwrap();
        drop(file);
        let refreshed = cached_apps_in_path(&path, &wanted).unwrap();
        assert_eq!(
            refreshed[&70].at(&["common", "name"]).and_then(Vdf::text),
            Some("Bravo")
        );

        // Oversized sparse file (> MAX_APPINFO_BYTES) is rejected before reading.
        let oversized = root.path().join("huge.vdf");
        let file = std::fs::File::create(&oversized).unwrap();
        file.set_len(crate::steam::MAX_APPINFO_BYTES + 1).unwrap();
        assert!(cached_apps_in_path(&oversized, &wanted).is_none());
    }

    #[test]
    fn cached_apps_in_path_preserves_cached_hits_across_eviction_and_stamp_rotation() {
        let _guard = APP_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().unwrap();
        let appcache = root.path().join("appcache");
        std::fs::create_dir_all(&appcache).unwrap();
        let path = appcache.join("appinfo.vdf");
        let other = appcache.join("other.vdf");

        let data = build_appinfo_v29(&[(70, "Alpha"), (71, "Bravo"), (72, "Charlie")]);
        std::fs::write(&path, &data).unwrap();
        std::fs::write(&other, build_appinfo_v29(&[(99, "Other")])).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();

        // Fill APP_ENTRIES to MAX_CACHED_APPINFO_ENTRIES (70 plus 255 negative entries).
        let mut seed_set: BTreeSet<u32> = (1000..1255).collect();
        seed_set.insert(70);
        let seeded = cached_apps_in_path(&path, &seed_set).unwrap();
        assert_eq!(seeded.len(), 1);
        assert_eq!(
            APP_ENTRIES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .unwrap()
                .entries
                .len(),
            MAX_CACHED_APPINFO_ENTRIES
        );

        // Mutate app 70 on disk while keeping size and mtime unchanged so any fallback to
        // disk for 70 would show "Delta" instead of the cached "Alpha".
        let at = data.windows(5).position(|w| w == b"Alpha").unwrap();
        let mut stale_disk = data.clone();
        stale_disk[at..at + 5].copy_from_slice(b"Delta");
        std::fs::write(&path, &stale_disk).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
        drop(file);

        // Partial hit {70, 71} crosses the 256-entry eviction boundary: both cached 70 and
        // newly parsed 71 must be returned, and cache size must stay within the cap.
        let evicted = cached_apps_in_path(&path, &BTreeSet::from([70, 71])).unwrap();
        assert_eq!(
            evicted
                .get(&70)
                .and_then(|v| v.at(&["common", "name"]))
                .and_then(Vdf::text),
            Some("Alpha")
        );
        assert_eq!(
            evicted
                .get(&71)
                .and_then(|v| v.at(&["common", "name"]))
                .and_then(Vdf::text),
            Some("Bravo")
        );
        assert!(
            APP_ENTRIES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .unwrap()
                .entries
                .len()
                <= MAX_CACHED_APPINFO_ENTRIES
        );

        // Partial hit with > MAX_CACHED_APPINFO_ENTRIES missing entries must still return all
        // parsed hits while capping APP_ENTRIES at MAX_CACHED_APPINFO_ENTRIES.
        let mut huge_wanted: BTreeSet<u32> = (2000..2300).collect();
        huge_wanted.extend([70, 71, 72]);
        let huge = cached_apps_in_path(&path, &huge_wanted).unwrap();
        assert_eq!(huge.len(), 3);
        assert_eq!(
            APP_ENTRIES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .unwrap()
                .entries
                .len(),
            MAX_CACHED_APPINFO_ENTRIES
        );

        // Seed only 70, mutate 70 on disk with preserved stamp, then simulate concurrent stamp
        // rotation by overwriting APP_ENTRIES with `other` between unlock and re-lock during
        // a partial-hit query for {70, 71}.
        *APP_ENTRIES.lock().unwrap_or_else(|e| e.into_inner()) = None;
        assert_eq!(
            cached_apps_in_path(&path, &BTreeSet::from([70]))
                .unwrap()
                .len(),
            1
        );
        stale_disk[at..at + 5].copy_from_slice(b"Echo1");
        std::fs::write(&path, &stale_disk).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        let rotated = cached_apps_in_path_with(&path, &BTreeSet::from([70, 71]), || {
            let other_res = cached_apps_in_path(&other, &BTreeSet::from([99])).unwrap();
            assert_eq!(other_res.len(), 1);
        })
        .unwrap();
        assert_eq!(
            rotated
                .get(&70)
                .and_then(|v| v.at(&["common", "name"]))
                .and_then(Vdf::text),
            Some("Delta")
        );
        assert_eq!(
            rotated
                .get(&71)
                .and_then(|v| v.at(&["common", "name"]))
                .and_then(Vdf::text),
            Some("Bravo")
        );
    }
}
