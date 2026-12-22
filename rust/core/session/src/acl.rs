//! Pure Windows folder ACL and reparse-point trust verdicts shared by host
//! components (RTSS trust checks, NVIDIA component verification, Nucleus Co-op,
//! and Rubylight setup).

/// TrustedInstaller's service SID.
pub const TRUSTED_INSTALLER: &str =
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

/// SYSTEM's, the Administrators group's and TrustedInstaller's SIDs (what
/// Program Files holds).
pub const ADMINISTRATORS: [&str; 3] = ["S-1-5-18", "S-1-5-32-544", TRUSTED_INSTALLER];

/// Whether an entry for `sid` lets anyone do what it allows. One for an app
/// package or a capability (`S-1-15-2-…`, `S-1-15-3-…`) never does by
/// itself: Windows grants a process in an app container only what its
/// user's own SIDs are allowed too, and a process outside one holds no such
/// SID. Windows 11 puts a capability's entry on `C:\`.
pub fn grants_alone(sid: &str) -> bool {
    !(sid.starts_with("S-1-15-2-") || sid.starts_with("S-1-15-3-"))
}

/// Who may change a folder, as [`security_verdict`] judges it.
#[derive(Debug)]
pub struct Security {
    pub link: bool,
    pub owner: String,
    /// Those its permissions give the [`Rights`] asked about.
    pub writers: Vec<String>,
}

/// What a folder ACL query asks who may do to a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rights {
    /// Change it or what it holds.
    Change,
    /// Move or delete what it holds, as for a drive's root, which lets
    /// users add folders, which moves nothing.
    MoveContents,
    /// That, or move or delete the folder itself, as for a folder above the
    /// cache: `C:\ProgramData` lets users add folders too.
    Move,
}

/// Whether only administrators may change `path_display`, resolving unknown
/// SIDs via `account_name`.
pub fn security_verdict(
    path_display: &str,
    security: &Security,
    account_name: impl Fn(&str) -> String,
) -> Result<(), String> {
    if security.link {
        return Err(format!("{path_display} is a link to elsewhere"));
    }
    if !ADMINISTRATORS.contains(&security.owner.as_str()) {
        return Err(format!(
            "{path_display} is owned by {}, not by SYSTEM or Administrators",
            account_name(&security.owner)
        ));
    }
    match security
        .writers
        .iter()
        .find(|sid| grants_alone(sid) && !ADMINISTRATORS.contains(&sid.as_str()))
    {
        Some(other) => Err(format!(
            "{path_display} can be changed by {}",
            account_name(other)
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const C_CAPABILITY: &str = "S-1-15-3-65536-1888954469-739942743-1668119174-2468466756-4239452838-1296943325-355587736-700089176";

    #[test]
    fn grants_alone_excludes_app_package_and_capability_sids_only() {
        assert!(!grants_alone(C_CAPABILITY));
        assert!(!grants_alone("S-1-15-2-1"));
        assert!(!grants_alone("S-1-15-2-2"));
        assert!(!grants_alone("S-1-15-2-12345-67890"));
        assert!(!grants_alone("S-1-15-3-1024-1"));

        for sid in [
            "S-1-1-0",
            "S-1-5-11",
            "S-1-5-18",
            "S-1-5-32-544",
            "S-1-5-32-545",
            "S-1-5-21-100-200-300-1001",
            "S-1-15-1-0",
            "S-1-15-2",
            "S-1-15-3",
            "ACE type 9",
        ] {
            assert!(grants_alone(sid), "{sid} should grant alone");
        }
    }

    #[test]
    fn security_verdict_allows_admins_and_rejects_links_and_non_admin_writers() {
        let ok_sec = Security {
            link: false,
            owner: "S-1-5-32-544".into(),
            writers: vec!["S-1-5-18".into()],
        };
        assert_eq!(security_verdict("C:\\Games", &ok_sec, |s| s.into()), Ok(()));

        // AppContainer package and capability SIDs never grant access on their own.
        let cap_sec = Security {
            link: false,
            owner: "S-1-5-32-544".into(),
            writers: vec!["S-1-5-18".into(), C_CAPABILITY.into(), "S-1-15-2-1".into()],
        };
        assert_eq!(security_verdict("C:\\", &cap_sec, |s| s.into()), Ok(()));

        // A capability SID as owner is still rejected (owners get implicit WRITE_DAC).
        let cap_owner = Security {
            link: false,
            owner: C_CAPABILITY.into(),
            writers: vec!["S-1-5-18".into()],
        };
        assert!(
            security_verdict("C:\\", &cap_owner, |s| s.into())
                .unwrap_err()
                .contains("owned by")
        );

        // A real non-admin writer beside a capability SID is still rejected.
        let cap_plus_user = Security {
            link: false,
            owner: "S-1-5-18".into(),
            writers: vec![C_CAPABILITY.into(), "S-1-5-11".into()],
        };
        assert!(
            security_verdict("C:\\", &cap_plus_user, |s| s.into())
                .unwrap_err()
                .contains("S-1-5-11")
        );

        let link_sec = Security {
            link: true,
            owner: "S-1-5-18".into(),
            writers: vec![],
        };
        assert!(
            security_verdict("C:\\Games", &link_sec, |s| s.into())
                .unwrap_err()
                .contains("link")
        );

        let user_owner = Security {
            link: false,
            owner: "S-1-5-32-545".into(),
            writers: vec![],
        };
        assert!(
            security_verdict("C:\\Games", &user_owner, |_| "BUILTIN\\Users".into())
                .unwrap_err()
                .contains("BUILTIN\\Users")
        );

        let user_writer = Security {
            link: false,
            owner: "S-1-5-18".into(),
            writers: vec!["S-1-5-32-545".into()],
        };
        assert!(
            security_verdict("C:\\Games", &user_writer, |_| "BUILTIN\\Users".into())
                .unwrap_err()
                .contains("BUILTIN\\Users")
        );
    }
}
