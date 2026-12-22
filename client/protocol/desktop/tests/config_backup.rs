//! The platform backup (`config::set_backup`, tvOS) keeps copies of the files that matter and
//! puts them back when the config directory was emptied. Its own test binary: the backup is
//! process-wide, and other tests' stores must not see it.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use nightjar_core::hosts::{HostStore, IdentityFile, IdentityStore};
use nightjar_desktop_config::config::{self, Backup, HostRecord, Settings, Store};

static LOCKED: AtomicBool = AtomicBool::new(false);
static KEPT: Mutex<BTreeMap<String, Vec<u8>>> = Mutex::new(BTreeMap::new());

fn save(name: &str, bytes: &[u8]) -> bool {
    KEPT.lock().unwrap().insert(name.to_owned(), bytes.to_vec());
    true
}

fn load(name: &str) -> std::io::Result<Option<Vec<u8>>> {
    if LOCKED.load(Ordering::Relaxed) && name == "identity.json" {
        return Err(std::io::Error::other("Keychain unavailable"));
    }
    Ok(KEPT.lock().unwrap().get(name).cloned())
}

#[test]
fn an_emptied_config_directory_gets_its_kept_files_back() {
    config::set_backup(Backup { save, load });
    nightjar_core::hosts::io::set_backup_on_save(config::back_up_copy);
    let dir = std::env::temp_dir().join(format!("nightjar-config-backup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let store = Store::at(dir.clone()).unwrap();
    let mut settings = Settings {
        width: 1280,
        ..Settings::default()
    };
    store.save_settings(&settings).unwrap();
    // Production writes these through nightjar-core, not desktop-config.
    let identity = IdentityFile {
        unique_id: "example".into(),
        certificate_pem: "certificate".into(),
        private_key_pem: "test key".into(),
    };
    IdentityStore::open(&dir).save_identity(&identity).unwrap();
    let hosts = HostStore::open(&dir);
    hosts.save_records::<HostRecord>(&[]).unwrap();
    let record = HostRecord {
        unique_id: "pc".into(),
        name: "Living room".into(),
        address: "127.0.0.1".into(),
        http_port: 47989,
        ..HostRecord::default()
    };
    hosts.save_records(std::slice::from_ref(&record)).unwrap();
    store.save_recents(&[]).unwrap();
    let kept: Vec<String> = KEPT.lock().unwrap().keys().cloned().collect();
    assert_eq!(
        kept,
        ["hosts.json", "identity.json", "settings.json"],
        "recents are not worth a copy"
    );

    // tvOS emptied Library/Caches while the app wasn't running.
    std::fs::remove_dir_all(&dir).unwrap();
    // A transient Keychain failure must not look like the app's first launch.
    LOCKED.store(true, Ordering::Relaxed);
    assert!(Store::at(dir.clone()).is_err());
    assert!(!dir.join("identity.json").exists());
    LOCKED.store(false, Ordering::Relaxed);
    let store = Store::at(dir.clone()).unwrap();
    assert_eq!(store.settings().width, 1280);
    assert_eq!(
        IdentityStore::open(&dir).identity().unwrap(),
        Some(identity)
    );
    assert_eq!(
        HostStore::open(&dir).load_records::<HostRecord, _>(|_| {}),
        [record]
    );
    assert!(!dir.join("recent.json").exists());

    // A file that is there is never replaced by its copy.
    settings.width = 1920;
    std::fs::write(
        dir.join("settings.json"),
        serde_json::to_string(&settings).unwrap(),
    )
    .unwrap();
    let store = Store::at(dir.clone()).unwrap();
    assert_eq!(store.settings().width, 1920);

    // A file written before there was a copy (an older build) gets one when the store opens.
    KEPT.lock().unwrap().remove("hosts.json");
    Store::at(dir.clone()).unwrap();
    assert!(KEPT.lock().unwrap().contains_key("hosts.json"));

    // Forgetting the last PC must update the backup too.
    hosts.save_records::<HostRecord>(&[]).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    Store::at(dir.clone()).unwrap();
    assert!(hosts.load_records::<HostRecord, _>(|_| {}).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
