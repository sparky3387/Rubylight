//! Windows Firewall rules that keep Moonlight from reaching the host. The
//! installer allows the host on every network, but a block rule (left when
//! Windows' "allow access" prompt was dismissed, for instance on a network
//! marked public) overrides any allow rule.

use anyhow::Result;
use windows::{
    Win32::{
        NetworkManagement::WindowsFirewall::*,
        System::{Com::*, Ole::IEnumVARIANT, Variant::*},
    },
    core::Interface,
};

struct ComUninit(bool);
impl Drop for ComUninit {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: pairs with CoInitializeEx returning S_OK or S_FALSE on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

fn expand_env_path(text: &str) -> String {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    if !text.contains('%') {
        return text.to_owned();
    }
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated; two-call buffer sizing reads only into `out`.
    unsafe {
        let len = ExpandEnvironmentStringsW(windows::core::PCWSTR(wide.as_ptr()), None);
        if len == 0 {
            return text.to_owned();
        }
        let mut out = vec![0u16; len as usize];
        let written =
            ExpandEnvironmentStringsW(windows::core::PCWSTR(wide.as_ptr()), Some(&mut out));
        if written == 0 || written as usize > out.len() {
            return text.to_owned();
        }
        String::from_utf16_lossy(&out[..written.saturating_sub(1) as usize])
    }
}

fn wildcard_field(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed.is_empty() || trimmed == "*"
}

fn rule_applies(
    app_name: Option<&str>,
    local_ports: Option<&str>,
    remote_addresses: Option<&str>,
    action: NET_FW_ACTION,
    program_lower: &str,
) -> bool {
    let app_matches = match app_name.map(str::trim).filter(|s| !s.is_empty()) {
        None => true, // Empty ApplicationName matches all programs.
        Some(name) => expand_env_path(name).to_lowercase() == program_lower,
    };
    if !app_matches {
        return false;
    }
    let any_port = local_ports.is_none_or(wildcard_field);
    let any_remote = remote_addresses.is_none_or(wildcard_field);
    match action {
        NET_FW_ACTION_BLOCK => {
            // Broad block-all or any block targeting the host executable overrides allow rules.
            app_name.is_some_and(|n| !n.trim().is_empty()) || (any_port && any_remote)
        }
        NET_FW_ACTION_ALLOW => {
            // A generic wildcard allow without ports/remotes counts only when unrestricted;
            // program-scoped allow rules still require unrestricted ports/remotes or all.
            any_port && any_remote
        }
        _ => false,
    }
}

fn protocol_mask(protocol: i32) -> (bool, bool) {
    if protocol == NET_FW_IP_PROTOCOL_ANY.0 {
        (true, true)
    } else if protocol == NET_FW_IP_PROTOCOL_TCP.0 {
        (true, false)
    } else if protocol == NET_FW_IP_PROTOCOL_UDP.0 {
        (false, true)
    } else {
        (false, false)
    }
}

struct RuleSummary<'a> {
    name: &'a str,
    direction: NET_FW_RULE_DIRECTION,
    enabled: bool,
    profiles: i32,
    action: NET_FW_ACTION,
    protocol: i32,
    app_name: Option<&'a str>,
    local_ports: Option<&'a str>,
    remote_addresses: Option<&'a str>,
}

struct FirewallTracker {
    enabled_profiles: i32,
    blocking_profiles: i32,
    block_all_profiles: i32,
    allowed_tcp: i32,
    allowed_udp: i32,
    problems: Vec<String>,
}

impl FirewallTracker {
    fn new(enabled_profiles: i32, blocking_profiles: i32, block_all_profiles: i32) -> Self {
        Self {
            enabled_profiles,
            blocking_profiles,
            block_all_profiles,
            allowed_tcp: 0,
            allowed_udp: 0,
            problems: Vec::new(),
        }
    }

    fn record(&mut self, rule: RuleSummary<'_>, program_lower: &str) {
        let matched_profiles = rule.profiles & self.enabled_profiles;
        if rule.direction != NET_FW_RULE_DIR_IN || !rule.enabled || matched_profiles == 0 {
            return;
        }
        let (covers_tcp, covers_udp) = protocol_mask(rule.protocol);
        if !covers_tcp && !covers_udp {
            return;
        }
        if !rule_applies(
            rule.app_name,
            rule.local_ports,
            rule.remote_addresses,
            rule.action,
            program_lower,
        ) {
            return;
        }
        match rule.action {
            NET_FW_ACTION_BLOCK => self.problems.push(format!(
                "Windows Firewall rule \"{}\" blocks incoming connections to the host",
                rule.name
            )),
            NET_FW_ACTION_ALLOW => {
                let allowable = matched_profiles & !self.block_all_profiles;
                if covers_tcp {
                    self.allowed_tcp |= allowable;
                }
                if covers_udp {
                    self.allowed_udp |= allowable;
                }
            }
            _ => {}
        }
    }

    fn finish(mut self) -> Vec<String> {
        let missing_allow = (self.allowed_tcp & self.blocking_profiles) != self.blocking_profiles
            || (self.allowed_udp & self.blocking_profiles) != self.blocking_profiles;
        if missing_allow && self.problems.is_empty() {
            self.problems.push(
                "no Windows Firewall rule allows incoming connections to the host on this network"
                    .into(),
            );
        }
        self.problems
    }
}

/// Extracts an [`INetFwRule`] only when `variant` carries a `VT_DISPATCH` object.
///
/// # Safety
/// `variant` must be an initialized Win32 `VARIANT`.
unsafe fn variant_rule(variant: &VARIANT) -> Option<INetFwRule> {
    // SAFETY: Reading the tag `vt` on a valid `VARIANT` is always safe; `pdispVal` is read only
    // when `vt == VT_DISPATCH`.
    unsafe {
        if variant.Anonymous.Anonymous.vt != VT_DISPATCH {
            return None;
        }
        variant
            .Anonymous
            .Anonymous
            .Anonymous
            .pdispVal
            .as_ref()
            .and_then(|dispatch| dispatch.cast::<INetFwRule>().ok())
    }
}

/// What Windows Firewall does to inbound traffic for `program` on the networks
/// the PC is on now: each enabled block rule naming it, or the absence of any
/// allow rule. Empty when nothing stands in the way or the firewall is off.
pub fn problems(program: &std::path::Path) -> Result<Vec<String>> {
    // SAFETY: COM is initialised on this thread (and uninitialised strictly when CoInitializeEx
    // returned S_OK or S_FALSE), and each enumerated VARIANT is tag-checked before VariantClear.
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _com = ComUninit(
            init == windows::Win32::Foundation::S_OK || init == windows::Win32::Foundation::S_FALSE,
        );
        let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
        let active = policy.CurrentProfileTypes()?;
        let mut enabled_profiles = 0i32;
        let mut blocking_profiles = 0i32;
        let mut block_all_profiles = 0i32;
        for profile in [
            NET_FW_PROFILE2_DOMAIN,
            NET_FW_PROFILE2_PRIVATE,
            NET_FW_PROFILE2_PUBLIC,
        ] {
            if active & profile.0 != 0 && policy.get_FirewallEnabled(profile)?.as_bool() {
                enabled_profiles |= profile.0;
                if policy
                    .get_BlockAllInboundTraffic(profile)
                    .is_ok_and(|b| b.as_bool())
                {
                    block_all_profiles |= profile.0;
                    blocking_profiles |= profile.0;
                } else if policy.get_DefaultInboundAction(profile) == Ok(NET_FW_ACTION_BLOCK) {
                    blocking_profiles |= profile.0;
                }
            }
        }
        if enabled_profiles == 0 {
            return Ok(vec![]);
        }
        let program = program.to_string_lossy().to_lowercase();
        let items: IEnumVARIANT = policy.Rules()?._NewEnum()?.cast()?;
        let mut tracker =
            FirewallTracker::new(enabled_profiles, blocking_profiles, block_all_profiles);
        loop {
            let mut item = [VARIANT::default()];
            let mut fetched = 0;
            if items.Next(&mut item, &mut fetched).is_err() || fetched == 0 {
                break;
            }
            let rule = variant_rule(&item[0]);
            let _ = VariantClear(&mut item[0]);
            let Some(rule) = rule else {
                continue;
            };
            let (Ok(direction), Ok(enabled), Ok(profiles), Ok(action), Ok(protocol)) = (
                rule.Direction(),
                rule.Enabled(),
                rule.Profiles(),
                rule.Action(),
                rule.Protocol(),
            ) else {
                continue;
            };
            let name = rule.Name().map(|n| n.to_string()).unwrap_or_default();
            let app_name = rule.ApplicationName().ok().map(|b| b.to_string());
            let local_ports = rule.LocalPorts().ok().map(|b| b.to_string());
            let remote_addrs = rule.RemoteAddresses().ok().map(|b| b.to_string());
            tracker.record(
                RuleSummary {
                    name: &name,
                    direction,
                    enabled: enabled.as_bool(),
                    profiles,
                    action,
                    protocol,
                    app_name: app_name.as_deref(),
                    local_ports: local_ports.as_deref(),
                    remote_addresses: remote_addrs.as_deref(),
                },
                &program,
            );
        }
        Ok(tracker.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firewall_rule_matcher_handles_env_vars_block_all_and_port_restrictions() {
        let prog = r"c:\program files\butterpollo\butterpollo.exe";
        assert!(rule_applies(
            Some(r"%ProgramFiles%\Butterpollo\butterpollo.exe"),
            Some("*"),
            Some("*"),
            NET_FW_ACTION_ALLOW,
            prog,
        ));
        assert!(rule_applies(None, None, None, NET_FW_ACTION_BLOCK, prog,));
        assert!(!rule_applies(
            Some(prog),
            Some("80"),
            Some("*"),
            NET_FW_ACTION_ALLOW,
            prog,
        ));
        assert!(!rule_applies(
            Some(prog),
            Some("*"),
            Some("192.168.1.99"),
            NET_FW_ACTION_ALLOW,
            prog,
        ));
    }

    #[test]
    fn a_program_without_rules_is_reported_when_the_firewall_is_on() {
        let problems = super::problems(std::path::Path::new(
            r"C:\no\such\butterpollo-firewall-probe.exe",
        ))
        .unwrap();
        // Either the firewall is off on this network, or nothing allows the probe.
        assert!(problems.len() <= 1);
        let installed = std::path::Path::new(r"C:\Program Files\Butterpollo\butterpollo.exe");
        if installed.exists() {
            // The installer's rule allows the installed host.
            assert_eq!(super::problems(installed).unwrap(), Vec::<String>::new());
        }
        assert!(
            problems
                .iter()
                .all(|p| p.starts_with("no Windows Firewall rule"))
        );
    }

    #[test]
    fn tracker_ignores_disabled_profiles_and_requires_both_tcp_and_udp_across_blocking_profiles() {
        let prog = r"c:\program files\butterpollo\butterpollo.exe";
        let allow_rule = |profiles, protocol| RuleSummary {
            name: "Rubylight",
            direction: NET_FW_RULE_DIR_IN,
            enabled: true,
            profiles,
            action: NET_FW_ACTION_ALLOW,
            protocol,
            app_name: Some(prog),
            local_ports: Some("*"),
            remote_addresses: Some("*"),
        };

        // Only Public is enabled and blocking; a Private-only allow rule must NOT hide Public block.
        let mut tracker =
            FirewallTracker::new(NET_FW_PROFILE2_PUBLIC.0, NET_FW_PROFILE2_PUBLIC.0, 0);
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PRIVATE.0, NET_FW_IP_PROTOCOL_ANY.0),
            prog,
        );
        assert_eq!(tracker.finish().len(), 1);

        // TCP-only allow rule leaves UDP uncovered.
        let mut tracker =
            FirewallTracker::new(NET_FW_PROFILE2_PUBLIC.0, NET_FW_PROFILE2_PUBLIC.0, 0);
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PUBLIC.0, NET_FW_IP_PROTOCOL_TCP.0),
            prog,
        );
        assert_eq!(tracker.finish().len(), 1);

        // Separate TCP + UDP rules cover Public; Private-only missing if both are blocking.
        let mut tracker = FirewallTracker::new(
            NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_PUBLIC.0,
            NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_PUBLIC.0,
            0,
        );
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PUBLIC.0, NET_FW_IP_PROTOCOL_TCP.0),
            prog,
        );
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PUBLIC.0, NET_FW_IP_PROTOCOL_UDP.0),
            prog,
        );
        assert_eq!(tracker.finish().len(), 1);

        // Adding Private ANY covers both Private and Public.
        let mut tracker = FirewallTracker::new(
            NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_PUBLIC.0,
            NET_FW_PROFILE2_PRIVATE.0 | NET_FW_PROFILE2_PUBLIC.0,
            0,
        );
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PUBLIC.0, NET_FW_IP_PROTOCOL_TCP.0),
            prog,
        );
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PUBLIC.0, NET_FW_IP_PROTOCOL_UDP.0),
            prog,
        );
        tracker.record(
            allow_rule(NET_FW_PROFILE2_PRIVATE.0, NET_FW_IP_PROTOCOL_ANY.0),
            prog,
        );
        assert!(tracker.finish().is_empty());

        // ICMP-only block rule does not block TCP/UDP streaming, while UDP block rule does.
        let mut tracker = FirewallTracker::new(NET_FW_PROFILE2_PUBLIC.0, 0, 0);
        tracker.record(
            RuleSummary {
                name: "Block ICMP",
                action: NET_FW_ACTION_BLOCK,
                ..allow_rule(NET_FW_PROFILE2_PUBLIC.0, 1)
            },
            prog,
        );
        assert!(tracker.finish().is_empty());

        let mut tracker = FirewallTracker::new(NET_FW_PROFILE2_PUBLIC.0, 0, 0);
        tracker.record(
            RuleSummary {
                name: "Block UDP",
                action: NET_FW_ACTION_BLOCK,
                ..allow_rule(NET_FW_PROFILE2_PUBLIC.0, NET_FW_IP_PROTOCOL_UDP.0)
            },
            prog,
        );
        assert_eq!(tracker.finish().len(), 1);
    }

    #[test]
    fn variant_rule_ignores_non_dispatch_variants() {
        let mut variant = VARIANT::default();
        // SAFETY: Setting the integer variant tag and value on a fresh local VARIANT is safe.
        unsafe {
            (*variant.Anonymous.Anonymous).vt = VT_I4;
            (*variant.Anonymous.Anonymous).Anonymous.lVal = 42;
            assert!(variant_rule(&variant).is_none());
        }
    }
}
