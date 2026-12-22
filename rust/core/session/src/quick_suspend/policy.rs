//! Which processes of a running game Quick Suspend pauses, and in which order.
//!
//! The candidates are the app's verified game processes (pid and creation
//! time, as the host tracks them) and every process they started; nothing
//! outside that tree. A tree with an anti-cheat in it, or an anti-cheat that
//! started with the game anywhere on the PC, is refused whole, as is one with a
//! system process or the host. Launchers and console hosts in the tree are
//! left running. The rest is suspended children first, so that a parent
//! watching its child never sees it hang while the parent still runs.
use crate::steam::Process;
use rubylight_protocol::quick_suspend::Reason;
use std::collections::{BTreeMap, HashMap, VecDeque};

/// One process to suspend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub pid: u32,
    pub started: u64,
    pub name: String,
}

/// Why nothing is suspended, and the program that decided it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub reason: Reason,
    /// The program that caused it, or the anti-cheat's name.
    pub program: Option<String>,
}

impl Refused {
    fn new(reason: Reason, program: Option<&str>) -> Self {
        Self {
            reason,
            program: program.map(str::to_owned),
        }
    }
}

/// What a suspend would pause, and what it leaves running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Children before their parents.
    pub targets: Vec<Target>,
    /// Launchers and helpers in the tree that stay running.
    pub left_running: Vec<String>,
}

/// Processes Windows needs to keep running, which no game tree may hold: a
/// tree with one of them is refused.
const SYSTEM: &[&str] = &[
    "csrss.exe",
    "smss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "svchost.exe",
    "dwm.exe",
    "explorer.exe",
    "fontdrvhost.exe",
    "sihost.exe",
    "taskhostw.exe",
    "runtimebroker.exe",
    "audiodg.exe",
    "butterpollo.exe",
    "butterpollo-service.exe",
];

/// Helpers a game's tree may hold that stay running: suspending a console
/// host would freeze its window, a crash reporter or store helper belongs to
/// no game.
const HELPERS: &[&str] = &[
    "conhost.exe",
    "openconsole.exe",
    "werfault.exe",
    "steamwebhelper.exe",
    "steamservice.exe",
    "steamerrorreporter.exe",
    "steamerrorreporter64.exe",
    "gameoverlayui.exe",
    "gameoverlayui64.exe",
    "epicwebhelper.exe",
    "socialclubhelper.exe",
    // A launcher's own browser and helper processes: its window hangs without them.
    "unrealcefsubprocess.exe",
    "qtwebengineprocess.exe",
    "galaxyclient helper.exe",
    "battle.net helper.exe",
    "uplaywebcore.exe",
];

/// The anti-cheat `name` belongs to, if any.
pub fn anti_cheat(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    let starts = |prefix: &str| lower.starts_with(prefix);
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    Some(match lower.as_str() {
        _ if starts("easyanticheat")
            || starts("eac_launcher")
            || lower == "start_protected_game.exe" =>
        {
            "Easy Anti-Cheat"
        }
        "battleye" => "BattlEye",
        _ if starts("beservice")
            || starts("beclient")
            || lower.ends_with("_be.exe")
            || matches!(stem, "bedaisy" | "bedaisy.sys") =>
        {
            "BattlEye"
        }
        "vgc.exe" | "vgk.sys" | "riot vanguard" => "Riot Vanguard",
        _ if matches!(stem, "vgtray" | "vgc") => "Riot Vanguard",
        _ if lower.contains("randgrid") || stem == "atvi-brynhildr" => "Ricochet",
        _ if starts("mhyprot") => "mhyprot",
        "gameguard" | "nprotect" | "gameguard.des" => "nProtect GameGuard",
        _ if (starts("npgg") && lower.ends_with(".des")) || stem.starts_with("gamemon") => {
            "nProtect GameGuard"
        }
        "x3.xem" => "XIGNCODE3",
        _ if starts("xigncode") || starts("xhunter") => "XIGNCODE3",
        "pbsvc.exe" | "punkbuster" => "PunkBuster",
        _ if starts("pnkbstr") => "PunkBuster",
        _ if starts("equ8") => "EQU8",
        _ if starts("faceit") => "FACEIT",
        "anticheatexpert" => "Anti-Cheat Expert",
        _ if starts("sguard") || starts("ace-base") => "Anti-Cheat Expert",
        _ if starts("eaanticheat") || stem.starts_with("eaanticheat") => "EA Javelin",
        _ if lower.contains("denuvo") && lower.contains("anti") => "Denuvo Anti-Cheat",
        _ if starts("neacsafe") || starts("neaccontroller") => "NetEase Anti-Cheat",
        "hshield" | "ehsvc.dll" => "AhnLab HackShield",
        _ if stem == "hoyokprotect" => "HoYoKProtect",
        _ => return None,
    })
}

fn listed(list: &[&str], name: &str) -> bool {
    list.iter().any(|entry| entry.eq_ignore_ascii_case(name))
}

/// A launcher or store client, never a game.
fn launcher(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    [
        "steam",
        "upc",
        "ubisoftconnect",
        "battle.net",
        "eadesktop",
        "origin",
        "galaxyclient",
        "amazon games",
        "amazon games ui",
        "itch",
        "heroic",
        "xboxpcapp",
        "gamelaunchhelper",
    ]
    .contains(&stem)
        || stem.contains("launcher")
        || stem.starts_with("playnite.")
}

/// The processes to suspend for the game whose verified processes are `owned`
/// (pid to creation time), among every running process (`all`, any session),
/// for the host `host_pid`.
pub fn plan(owned: &BTreeMap<u32, u64>, all: &[Process], host_pid: u32) -> Result<Plan, Refused> {
    // Collect all matched owned processes and their descendants first, then
    // compute depths from true roots so recycled smaller child PIDs never stay
    // at depth 0 below a parent.
    fn insert_node<'a>(
        process: &'a Process,
        nodes: &mut Vec<&'a Process>,
        by_pid: &mut HashMap<u32, usize>,
    ) {
        by_pid.entry(process.pid).or_insert_with(|| {
            let idx = nodes.len();
            nodes.push(process);
            idx
        });
    }
    let mut nodes: Vec<&Process> = Vec::new();
    let mut by_pid: HashMap<u32, usize> = HashMap::new();
    let mut protected_root: Option<&Process> = None;
    for (&pid, &started) in owned {
        if started == 0 {
            // Never match `started == 0` into the suspend tree (which would match
            // recycled PIDs or walk unrelated children). If `all` still lists the
            // process with `started == 0`, its creation time could not be read
            // (e.g. protected/PPL), so refuse whole instead of misreporting NoOwnedProcess.
            if let Some(root) = all.iter().find(|p| p.pid == pid && p.started == 0) {
                if let Some(name) = anti_cheat(&root.name) {
                    return Err(Refused::new(Reason::AntiCheatDetected, Some(name)));
                }
                if root.pid <= 4 || root.pid == host_pid || listed(SYSTEM, &root.name) {
                    return Err(Refused::new(Reason::DenylistedProcess, Some(&root.name)));
                }
                protected_root.get_or_insert(root);
            }
            continue;
        }
        let Some(root) = all.iter().find(|p| p.pid == pid && p.started == started) else {
            continue;
        };
        insert_node(root, &mut nodes, &mut by_pid);
    }
    let mut at = 0;
    while let Some(&parent) = nodes.get(at) {
        at += 1;
        for child in all.iter().filter(|p| {
            p.parent == parent.pid
                && p.pid != parent.pid
                && p.started != 0
                && p.started >= parent.started
        }) {
            insert_node(child, &mut nodes, &mut by_pid);
        }
    }
    if let Some(root) = protected_root {
        for process in &nodes {
            if let Some(name) = anti_cheat(&process.name) {
                return Err(Refused::new(Reason::AntiCheatDetected, Some(name)));
            }
            if process.pid <= 4 || process.pid == host_pid || listed(SYSTEM, &process.name) {
                return Err(Refused::new(Reason::DenylistedProcess, Some(&process.name)));
            }
        }
        if let Some(name) = all.iter().find_map(|p| anti_cheat(&p.name)) {
            return Err(Refused::new(Reason::AntiCheatDetected, Some(name)));
        }
        return Err(Refused::new(Reason::ProtectedProcess, Some(&root.name)));
    }
    if nodes.is_empty() {
        return Err(Refused::new(Reason::NoOwnedProcess, None));
    }
    for process in &nodes {
        if let Some(name) = anti_cheat(&process.name) {
            return Err(Refused::new(Reason::AntiCheatDetected, Some(name)));
        }
        if process.pid <= 4 || process.pid == host_pid || listed(SYSTEM, &process.name) {
            return Err(Refused::new(Reason::DenylistedProcess, Some(&process.name)));
        }
    }
    // An anti-cheat anywhere on the PC, whenever it started: a service runs in
    // another session and descends from no game, and a launcher or the PC's
    // start may have started it long before the game it watches.
    if let Some(name) = all.iter().find_map(|p| anti_cheat(&p.name)) {
        return Err(Refused::new(Reason::AntiCheatDetected, Some(name)));
    }
    let mut children = vec![Vec::new(); nodes.len()];
    let mut has_parent = vec![false; nodes.len()];
    for (child_idx, child) in nodes.iter().enumerate() {
        if let Some(&parent_idx) = by_pid.get(&child.parent)
            && parent_idx != child_idx
            && child.started >= nodes[parent_idx].started
        {
            children[parent_idx].push(child_idx);
            has_parent[child_idx] = true;
        }
    }
    let mut depths: Vec<Option<usize>> = vec![None; nodes.len()];
    let mut queue = VecDeque::new();
    for (idx, &parented) in has_parent.iter().enumerate() {
        if !parented {
            depths[idx] = Some(0);
            queue.push_back(idx);
        }
    }
    let bfs = |queue: &mut VecDeque<usize>, depths: &mut [Option<usize>]| {
        while let Some(parent_idx) = queue.pop_front() {
            let next_depth = depths[parent_idx].unwrap_or(0) + 1;
            for &child_idx in &children[parent_idx] {
                if depths[child_idx].is_none() {
                    depths[child_idx] = Some(next_depth);
                    queue.push_back(child_idx);
                }
            }
        }
    };
    bfs(&mut queue, &mut depths);
    for start in 0..nodes.len() {
        if depths[start].is_none() {
            depths[start] = Some(0);
            queue.push_back(start);
            bfs(&mut queue, &mut depths);
        }
    }
    let tree: Vec<(usize, &Process)> = nodes
        .into_iter()
        .enumerate()
        .map(|(idx, p)| (depths[idx].unwrap_or(0), p))
        .collect();
    let (kept, mut targets): (Vec<_>, Vec<_>) = tree
        .into_iter()
        .partition(|(_, p)| launcher(&p.name) || listed(HELPERS, &p.name));
    if targets.is_empty() {
        return Err(Refused::new(
            Reason::NoOwnedProcess,
            kept.first().map(|(_, p)| p.name.as_str()),
        ));
    }
    // Deepest first; a stable sort keeps siblings in the order found.
    targets.sort_by_key(|target| std::cmp::Reverse(target.0));
    Ok(Plan {
        targets: targets
            .into_iter()
            .map(|(_, p)| Target {
                pid: p.pid,
                started: p.started,
                name: p.name.clone(),
            })
            .collect(),
        left_running: kept.into_iter().map(|(_, p)| p.name.clone()).collect(),
    })
}

/// The plain-English refusal a client can show as it is.
pub fn message(refused: &Refused) -> String {
    let program = refused.program.as_deref().unwrap_or("a process");
    match refused.reason {
        Reason::None => String::new(),
        Reason::DisabledForApp => "Quick Suspend is off on this PC. Turn it on in the host's settings, under App behavior, to pause games.".into(),
        Reason::NoOwnedProcess => match &refused.program {
            Some(launcher) => format!("Only {launcher} runs for this app, and Quick Suspend never pauses a launcher."),
            None => "Quick Suspend works only for games Rubylight launched, not Desktop sessions.".into(),
        },
        Reason::AntiCheatDetected => format!("Anti-cheat protection ({program}) runs on this PC, so no game is paused while it does."),
        Reason::ProtectedProcess => format!("Windows blocked pausing {program}, so the game was left running."),
        Reason::DenylistedProcess => format!("The game's processes include {program}, which Quick Suspend never pauses."),
        Reason::GuestsActive => "The game cannot be suspended while guests are watching or playing.".into(),
        Reason::CoopSession => "Quick Suspend is unavailable during co-op sessions.".into(),
        Reason::NotOwner => "Only the device that started the game, or one with host control, can suspend or resume it.".into(),
        Reason::SessionBusy => "A launch or a session end is under way; try again in a moment.".into(),
        Reason::NoSession => "No game is running.".into(),
        Reason::IoOrOsError => format!("Windows could not pause or resume {program}. Rubylight resumes whatever it paused as soon as it can."),
    }
}

#[cfg(test)]
mod tests;
