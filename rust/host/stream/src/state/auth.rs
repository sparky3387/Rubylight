//! Host credential persistence/reloading, console web-session rotation, and app-library
//! save/reload operations.

use super::*;
use std::sync::LazyLock;

const REFRESH_ROTATION_GRACE: Duration = Duration::from_secs(15);
const CREDENTIALS_RELOAD_INTERVAL: Duration = Duration::from_secs(2);
const CREDENTIALS_RELOAD_CACHE_MAX: usize = 128;

/// Pre-rotation CSRF tokens kept alongside [`Host::rotated_web_sessions`], bucketed by
/// `aliases_path` so distinct `Host` instances never clear or prune each other's grace entries.
type RotatedCsrfBuckets = HashMap<PathBuf, HashMap<String, (Instant, String)>>;
static ROTATED_CSRF: LazyLock<Mutex<RotatedCsrfBuckets>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Last time each credentials file path was stat-checked on hot web request paths.
static CREDENTIALS_RELOAD_AT: LazyLock<Mutex<HashMap<PathBuf, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Last time each app library file path was taken up from disk. Hot paths that
/// poll [`Host::reload_apps`] may gate the poll itself with
/// [`Host::apps_reload_due`], as the credentials reload is gated;
/// [`Host::reload_apps`] records each attempt here but is not gated by it.
static APPS_RELOAD_AT: LazyLock<Mutex<HashMap<PathBuf, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Stamp of the most recent failed `reload_apps` attempt per library path so
/// callers such as `retry_legacy_cleanup` never mistake a negative-cached
/// failed reload for a freshly synchronized library.
static APPS_RELOAD_FAILED_STAMP: LazyLock<Mutex<HashMap<PathBuf, Option<FileStamp>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Whether `err` (or any [`std::io::Error`] in its causal chain) represents a
/// transient Windows sharing/lock violation (`ERROR_SHARING_VIOLATION` = 32,
/// `ERROR_LOCK_VIOLATION` = 33) or non-blocking contention
/// (`ErrorKind::WouldBlock`). Permanent errors such as ACL `PermissionDenied`
/// or malformed JSON return `false` so they still negative-cache properly.
pub(crate) fn is_transient_sharing_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io_err| {
                matches!(io_err.raw_os_error(), Some(32 | 33))
                    || io_err.kind() == std::io::ErrorKind::WouldBlock
            })
    })
}

impl Host {
    /// Write the app library and remember the file as written, so [`Host::reload_apps`] does
    /// not read the host's own save back. Call it with [`Host::apps`] write-locked.
    pub fn save_apps(&self, document: &Value) -> Result<()> {
        butterpollo_session::state::write_json(&self.apps_path, document)?;
        self.note_apps_persisted(file_stamp(&self.apps_path));
        Ok(())
    }

    /// Whether a hot-path poll of the app library should run now for this host,
    /// mirroring [`Host::credentials_reload_due`]: at most once per
    /// [`CREDENTIALS_RELOAD_INTERVAL`]. This gates the poll itself (even the
    /// `stat` [`Host::reload_apps`] starts with); it does not gate
    /// [`Host::reload_apps`], whose stamp check already dedupes an unchanged
    /// file — including a damaged one whose failed read was stamped — and
    /// which always takes up a changed stamp, a repair included, instead of
    /// holding it behind the last attempt's throttle window.
    pub fn apps_reload_due(&self) -> bool {
        let now = Instant::now();
        let mut cache = APPS_RELOAD_AT.lock().unwrap();
        if let Some(last) = cache.get(&self.apps_path)
            && now.saturating_duration_since(*last) < CREDENTIALS_RELOAD_INTERVAL
        {
            return false;
        }
        Self::record_apps_reload(&mut cache, &self.apps_path, now);
        true
    }

    fn record_apps_reload(cache: &mut HashMap<PathBuf, Instant>, path: &PathBuf, now: Instant) {
        if cache.len() >= CREDENTIALS_RELOAD_CACHE_MAX && !cache.contains_key(path) {
            cache.retain(|_, at| now.saturating_duration_since(*at) < CREDENTIALS_RELOAD_INTERVAL);
            if cache.len() >= CREDENTIALS_RELOAD_CACHE_MAX {
                cache.clear();
            }
        }
        cache.insert(path.clone(), now);
    }

    fn record_failed_apps_reload(path: &PathBuf, stamp: Option<FileStamp>) {
        let mut failed = APPS_RELOAD_FAILED_STAMP.lock().unwrap();
        if failed.len() >= CREDENTIALS_RELOAD_CACHE_MAX && !failed.contains_key(path) {
            failed.retain(|p, _| p.exists());
            if failed.len() >= CREDENTIALS_RELOAD_CACHE_MAX {
                failed.clear();
            }
        }
        failed.insert(path.clone(), stamp);
    }

    fn apps_reload_failed_for(&self, stamp: Option<FileStamp>) -> bool {
        APPS_RELOAD_FAILED_STAMP
            .lock()
            .unwrap()
            .get(&self.apps_path)
            == Some(&stamp)
    }

    /// Record the file stamp after `apps.json` was written (e.g. through an
    /// exclusive verified rewrite handle) and clear reload throttle/failure
    /// caches so [`Host::reload_apps`] does not re-read our own write.
    /// Call with [`Host::apps`] write-locked.
    pub(super) fn note_apps_persisted(&self, stamp: Option<FileStamp>) {
        *self.apps_stamp.lock().unwrap() = stamp;
        APPS_RELOAD_AT.lock().unwrap().remove(&self.apps_path);
        APPS_RELOAD_FAILED_STAMP
            .lock()
            .unwrap()
            .remove(&self.apps_path);
    }

    /// Take up an app library another program changed on disk (ApolloSync, MoonDeckBuddy or a
    /// hand edit) before the apps are read or changed, so clients see it without a restart and
    /// the next save or sync builds on it instead of writing the old list back. A file that
    /// cannot be read as a library, or one that is gone, keeps the apps in memory.
    pub fn reload_apps(&self) {
        let _ = self.reload_apps_checked();
    }

    /// Reload an externally modified `apps.json` purely in memory (performing
    /// zero game-folder cleanup or user-impersonation I/O under
    /// [`Host::apps`] write lock), scheduling the off-lock background retry
    /// worker whenever unresolved legacy cleanup entries are present. Returns
    /// `Err` if the on-disk file could not be freshly read or parsed (including
    /// when a prior permanent failed reload of the same on-disk stamp was
    /// negative-cached). Transient sharing/lock errors are never negative-cached.
    pub(crate) fn reload_apps_checked(&self) -> Result<()> {
        self.reload_apps_checked_with(
            |path| std::fs::read(path),
            crate::library::legacy_cleanup::open_exclusive_apps_handle,
        )
    }

    pub(crate) fn reload_apps_checked_with<
        H: crate::library::legacy_cleanup::ExclusiveAppsHandle,
    >(
        &self,
        read_apps: impl FnOnce(&std::path::Path) -> std::io::Result<Vec<u8>>,
        open_exclusive: impl FnOnce(&std::path::Path) -> std::io::Result<H>,
    ) -> Result<()> {
        let current = file_stamp(&self.apps_path);
        if *self.apps_stamp.lock().unwrap() == current {
            if self.apps_reload_failed_for(current) {
                anyhow::bail!(
                    "the app library {} could not be read on its last reload",
                    self.apps_path.display()
                );
            }
            return Ok(());
        }
        // A changed stamp always reloads: the check above is the dedupe for
        // unchanged polls (a failed read stamps the file too), so the 2s
        // throttle must not hold a genuine change — notably the repair of a
        // damaged library — behind the last attempt. Record the attempt so
        // apps_reload_due callers still see when the library was last taken up.
        {
            let mut cache = APPS_RELOAD_AT.lock().unwrap();
            Self::record_apps_reload(&mut cache, &self.apps_path, Instant::now());
        }
        // The saves' lock order: apps, then the stamp.
        let mut apps = self.apps.write().unwrap();
        let seen = self.apps_stamp.lock().unwrap();
        let read_stamp = file_stamp(&self.apps_path);
        if *seen == read_stamp {
            drop(seen);
            drop(apps);
            if self.apps_reload_failed_for(read_stamp) {
                anyhow::bail!(
                    "the app library {} could not be read on its last reload",
                    self.apps_path.display()
                );
            }
            return Ok(());
        }
        let before = *seen;
        // The stamp is not held across the read: a normalization save
        // stamps the file itself, under the same lock.
        drop(seen);
        // Carry unresolved legacy cleanup entries already held in memory across
        // external edits that omitted them, and protect legacy app records from
        // `normalize_library` purely in memory (zero cleanup I/O under lock).
        let previous_pending =
            crate::library::legacy_cleanup::pending_entries(&self.app_document.read().unwrap());
        // Stamp the file as it was before the read, not as it is after: a
        // write landing mid-read then differs from the stamp and is taken
        // up by the next reload instead of being silently skipped (the
        // credentials reload's order). A permanent failure stamps the failed
        // read too, so every call does not re-read, re-parse and re-warn until
        // the file changes again; transient sharing/lock errors and concurrent
        // modifications are never negative-cached so the next call retries as
        // soon as the lock clears.
        struct ReloadedApps<H> {
            document: Value,
            apps: Vec<App>,
            held_handle: Option<(H, Option<FileStamp>)>,
        }
        let mut concurrent_change = false;
        let loaded = (|| -> Result<ReloadedApps<H>> {
            let bytes = read_apps(&self.apps_path)
                .with_context(|| format!("reading {}", self.apps_path.display()))?;
            let json = butterpollo_session::state::json_bytes(&bytes)
                .context("the file is empty or not text")?;
            let mut document: Value = serde_json::from_slice(json)?;
            if !document.is_object() {
                anyhow::bail!("the app library must be a JSON object");
            }
            let _: Vec<App> =
                serde_json::from_value(document.get("apps").cloned().unwrap_or(json!([])))?;
            let needs_write = crate::library::legacy_cleanup::preserve_pending_without_io(
                &mut document,
                &previous_pending,
                normalize_library,
            );
            let mut next: Vec<App> =
                serde_json::from_value(document.get("apps").cloned().unwrap_or(json!([])))?;
            self.assign_apps(&mut next)?;
            let held_handle = if needs_write {
                let mut handle = open_exclusive(&self.apps_path).with_context(|| {
                    format!(
                        "opening {} exclusively during reload",
                        self.apps_path.display()
                    )
                })?;
                let current_bytes = handle.read_to_end().with_context(|| {
                    format!(
                        "re-reading {} through exclusive handle during reload",
                        self.apps_path.display()
                    )
                })?;
                if current_bytes != bytes {
                    concurrent_change = true;
                    anyhow::bail!(
                        "the app library {} changed concurrently while reloading",
                        self.apps_path.display()
                    );
                }
                let new_bytes = serde_json::to_vec_pretty(&document)?;
                crate::library::legacy_cleanup::rewrite_exclusive_with_backup(
                    &self.apps_path,
                    &mut handle,
                    &current_bytes,
                    &new_bytes,
                )?;
                let stamp = handle.current_stamp(&self.apps_path);
                Some((handle, stamp))
            } else {
                None
            };
            Ok(ReloadedApps {
                document,
                apps: next,
                held_handle,
            })
        })();
        match loaded {
            Ok(ReloadedApps {
                document,
                apps: next,
                held_handle,
            }) => {
                let new_pending = crate::library::legacy_cleanup::pending_entries(&document);
                let has_new_pending = new_pending
                    .iter()
                    .any(|entry| !previous_pending.contains(entry));
                *apps = next;
                *self.app_document.write().unwrap() = document;
                self.config_version
                    .fetch_add(1, std::sync::atomic::Ordering::Release);
                if let Some((handle, stamp)) = held_handle {
                    self.note_apps_persisted(stamp);
                    drop(handle);
                } else {
                    APPS_RELOAD_FAILED_STAMP
                        .lock()
                        .unwrap()
                        .remove(&self.apps_path);
                    let mut seen = self.apps_stamp.lock().unwrap();
                    if *seen == before {
                        *seen = read_stamp;
                    }
                }
                let app_count = apps.len();
                drop(apps);
                tracing::info!(apps = app_count, "took up the app library changed on disk");
                if has_new_pending {
                    self.bump_legacy_cleanup_pending_generation();
                    self.ensure_legacy_cleanup_retry();
                }
                Ok(())
            }
            Err(error) => {
                if concurrent_change || is_transient_sharing_error(&error) {
                    let mut failed = APPS_RELOAD_FAILED_STAMP.lock().unwrap();
                    if failed.get(&self.apps_path) == Some(&read_stamp) {
                        failed.remove(&self.apps_path);
                    }
                    drop(failed);
                    APPS_RELOAD_AT.lock().unwrap().remove(&self.apps_path);
                } else {
                    let mut seen = self.apps_stamp.lock().unwrap();
                    if *seen == before {
                        *seen = read_stamp;
                    }
                    drop(seen);
                    Self::record_failed_apps_reload(&self.apps_path, read_stamp);
                }
                drop(apps);
                tracing::warn!(
                    error = %format!("{error:#}"),
                    file = %self.apps_path.display(),
                    "the app library changed on disk but cannot be read; the current apps stay"
                );
                Err(error)
            }
        }
    }

    pub fn assign_apps(&self, apps: &mut [App]) -> Result<()> {
        let mut aliases = self.aliases.lock().unwrap();
        let mut next = aliases.clone();
        butterpollo_session::catalog::assign(
            apps,
            &mut next,
            self.assets.parent().unwrap_or(&self.assets),
        )?;
        // Read-compare first: a reload that recomputes the same aliases the file
        // already holds does not rewrite it (and does not churn its stamp).
        let on_disk = butterpollo_session::state::load_json(&self.aliases_path, Value::Null).ok();
        if on_disk.as_ref() != Some(&next) {
            butterpollo_session::state::write_json(&self.aliases_path, &next)?;
        }
        *aliases = next;
        crate::host_warnings::network_covers(&self.warnings, apps);
        Ok(())
    }

    pub fn save_credentials(&self, credentials: &Credentials) -> Result<()> {
        let mut paired = self.paired.write().unwrap();
        // When credentials live in `sunshine_state.json`, flush through `PairedState::save`
        // first while holding `self.paired.write()`. That acquires `PairedState`'s `SaveOrder`
        // lock and advances `written` past every previously-taken `PairedSnapshot`, guaranteeing
        // no concurrent snapshot save can later overwrite our new credentials with stale ones.
        if self.credentials_path == self.paired_path {
            paired.save(&self.paired_path)?;
        }
        let mut document =
            butterpollo_session::state::load_json(&self.credentials_path, json!({}))?;
        let values = serde_json::to_value(credentials)?;
        for (key, value) in values.as_object().unwrap() {
            document[key] = value.clone();
            if self.credentials_path == self.paired_path {
                paired.document[key] = value.clone();
            }
        }
        butterpollo_session::state::write_json(&self.credentials_path, &document)?;
        *self.credentials_stamp.lock().unwrap() = file_stamp(&self.credentials_path);
        CREDENTIALS_RELOAD_AT
            .lock()
            .unwrap()
            .remove(&self.credentials_path);
        Ok(())
    }

    /// Whether a throttled web-path credentials check should run now for this host.
    pub fn credentials_reload_due(&self) -> bool {
        let now = Instant::now();
        let mut cache = CREDENTIALS_RELOAD_AT.lock().unwrap();
        if let Some(last) = cache.get(&self.credentials_path)
            && now.saturating_duration_since(*last) < CREDENTIALS_RELOAD_INTERVAL
        {
            return false;
        }
        if cache.len() >= CREDENTIALS_RELOAD_CACHE_MAX
            && !cache.contains_key(&self.credentials_path)
        {
            cache.retain(|_, at| now.saturating_duration_since(*at) < CREDENTIALS_RELOAD_INTERVAL);
            if cache.len() >= CREDENTIALS_RELOAD_CACHE_MAX {
                cache.clear();
            }
        }
        cache.insert(self.credentials_path.clone(), now);
        true
    }

    /// Take up a sign-in changed on disk, as `--creds` changes it while the
    /// host runs, so the console accepts it at once. Apollo and Sunshine
    /// profiles keep the sign-in in the paired-state file; updating that
    /// copy too keeps the next save of the paired state from writing the
    /// previous sign-in back. Signed-in browsers sign in again, as after a
    /// password change in the console.
    pub fn reload_credentials(&self) {
        if *self.credentials_stamp.lock().unwrap() == file_stamp(&self.credentials_path) {
            return;
        }
        // The password change's order: sessions, paired state, sign-in.
        let mut sessions = self.web_sessions.lock().unwrap();
        {
            let mut paired = self.paired.write().unwrap();
            let mut seen = self.credentials_stamp.lock().unwrap();
            let current = file_stamp(&self.credentials_path);
            if *seen == current {
                return;
            }
            let loaded = match Credentials::load(&self.credentials_path) {
                Ok(loaded) => {
                    *seen = current;
                    loaded
                }
                Err(error) => {
                    // Stamp the failed read too: an unreadable file is
                    // retried only once it changes, not re-warned on every
                    // call.
                    *seen = current;
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        "the console sign-in file is unreadable; the current sign-in stays"
                    );
                    return;
                }
            };
            let mut credentials = self.credentials.write().unwrap();
            if *credentials == loaded {
                return;
            }
            if self.credentials_path == self.paired_path
                && let Some(document) = paired.document.as_object_mut()
            {
                for key in ["username", "password", "salt"] {
                    document.remove(key);
                }
                if let Some(Value::Object(values)) =
                    loaded.as_ref().and_then(|c| serde_json::to_value(c).ok())
                {
                    document.extend(values);
                }
            }
            *credentials = loaded;
            tracing::info!(
                "the console sign-in was changed outside the console; browsers sign in again"
            );
        }
        if let Err(error) = self.revoke_sign_ins() {
            tracing::warn!(error = %format!("{error:#}"), "browser sessions and API tokens could not be cleared on disk; revoking in memory");
            let mut aliases = self.aliases.lock().unwrap();
            if !aliases["root"].is_object() {
                aliases["root"] = json!({});
            }
            aliases["root"]["session_tokens"] = json!([]);
            aliases["root"]["api_tokens"] = json!([]);
        }
        sessions.clear();
        self.rotated_web_sessions.lock().unwrap().clear();
        ROTATED_CSRF.lock().unwrap().remove(&self.aliases_path);
    }

    pub fn save_web_sessions(&self, sessions: &HashMap<String, WebSession>) -> Result<()> {
        let mut aliases = self.aliases.lock().unwrap();
        let mut document = aliases.clone();
        if !document["root"].is_object() {
            document["root"] = json!({});
        }
        let now = Instant::now();
        document["root"]["session_tokens"] = Value::Array(
            sessions
                .iter()
                .filter(|(_, s)| s.refresh_expires > now)
                .map(|(key, s)| web_sessions::record(key, s))
                .collect(),
        );
        butterpollo_session::state::write_json(&self.aliases_path, &document)?;
        *aliases = document;
        let mut rotated = self.rotated_web_sessions.lock().unwrap();
        rotated.retain(|_, entry| {
            entry.rotated_at.elapsed() < REFRESH_ROTATION_GRACE
                && sessions
                    .get(&entry.access_hash)
                    .is_some_and(|s| s.refresh_expires > now)
        });
        let mut csrf_buckets = ROTATED_CSRF.lock().unwrap();
        if let Some(bucket) = csrf_buckets.get_mut(&self.aliases_path) {
            bucket.retain(|old_hash, (at, _)| {
                at.elapsed() < REFRESH_ROTATION_GRACE && rotated.contains_key(old_hash)
            });
        }
        csrf_buckets.retain(|_, bucket| {
            bucket.retain(|_, (at, _)| at.elapsed() < REFRESH_ROTATION_GRACE);
            !bucket.is_empty()
        });
        Ok(())
    }

    /// Look up a browser refresh token across live sessions and recently rotated sessions still
    /// within the rotation grace window (so concurrent tabs sharing one refresh cookie all receive
    /// the rotated credentials instead of failing with 401).
    pub fn find_refresh_session(&self, token: &str) -> Option<WebSession> {
        let now = Instant::now();
        let sessions = self.web_sessions.lock().unwrap();
        if let Some(live) = sessions.values().find(|s| {
            butterpollo_crypto::crypto::matches_hash(token.as_bytes(), &s.refresh)
                && s.refresh_expires > now
        }) {
            return Some(live.clone());
        }
        let mut rotated = self.rotated_web_sessions.lock().unwrap();
        rotated.retain(|_, entry| entry.rotated_at.elapsed() < REFRESH_ROTATION_GRACE);
        let (old_hash, entry) = rotated.iter().find(|(old_hash, entry)| {
            butterpollo_crypto::crypto::matches_hash(token.as_bytes(), old_hash)
                && sessions
                    .get(&entry.access_hash)
                    .is_some_and(|s| s.refresh_expires > now)
        })?;
        let mut previous = sessions.get(&entry.access_hash)?.clone();
        previous.refresh = old_hash.clone();
        if let Some((_, old_csrf)) = ROTATED_CSRF
            .lock()
            .unwrap()
            .get(&self.aliases_path)
            .and_then(|bucket| bucket.get(old_hash))
        {
            previous.csrf = old_csrf.clone();
        }
        Some(previous)
    }

    /// A changed console sign-in ends what the old one let in: browser
    /// sessions and API tokens, in one write. A token is bound only to the
    /// username, so it would otherwise outlive the password it was made with.
    pub fn revoke_sign_ins(&self) -> Result<()> {
        let mut aliases = self.aliases.lock().unwrap();
        let mut document = aliases.clone();
        if !document["root"].is_object() {
            document["root"] = json!({});
        }
        document["root"]["session_tokens"] = json!([]);
        document["root"]["api_tokens"] = json!([]);
        butterpollo_session::state::write_json(&self.aliases_path, &document)?;
        *aliases = document;
        self.rotated_web_sessions.lock().unwrap().clear();
        ROTATED_CSRF.lock().unwrap().remove(&self.aliases_path);
        Ok(())
    }

    pub fn new_web_session(
        &self,
        username: String,
        remember_me: bool,
        user_agent: String,
        remote_address: String,
        previous: Option<WebSession>,
    ) -> Result<(String, String, String, u64)> {
        let ttl = self
            .config
            .read()
            .unwrap()
            .integer("session_token_ttl_seconds", 7200)
            .clamp(60, 604800) as u64;
        let access = hex::encode(butterpollo_crypto::crypto::random::<32>());
        let refresh = hex::encode(butterpollo_crypto::crypto::random::<32>());
        let csrf = hex::encode(butterpollo_crypto::crypto::random::<32>());
        let wall = web_sessions::now();
        let refresh_deadline = previous
            .as_ref()
            .map(|s| s.refresh_deadline)
            .unwrap_or_else(|| {
                wall + if remember_me {
                    self.config
                        .read()
                        .unwrap()
                        .integer("remember_me_refresh_token_ttl_seconds", 604800)
                        .clamp(60, 366 * 86400) as u64
                } else {
                    ttl.max(86400)
                }
            });
        let access_deadline = (wall + ttl).min(refresh_deadline);
        let mut extra = previous
            .as_ref()
            .map(|s| s.extra.clone())
            .unwrap_or_default();
        extra.insert(
            "rotation_id".into(),
            hex::encode(butterpollo_crypto::crypto::random::<12>()).into(),
        );
        let mut sessions = self.web_sessions.lock().unwrap();
        let live = previous.as_ref().map(|previous| {
            sessions
                .values()
                .find(|s| s.refresh == previous.refresh && s.refresh_expires > Instant::now())
        });
        if let Some(None) = live {
            if let Some(prev) = previous.as_ref() {
                let mut rotated = self.rotated_web_sessions.lock().unwrap();
                rotated.retain(|_, entry| entry.rotated_at.elapsed() < REFRESH_ROTATION_GRACE);
                if let Some(entry) = rotated.get(&prev.refresh)
                    && sessions
                        .get(&entry.access_hash)
                        .is_some_and(|s| s.refresh_expires > Instant::now())
                {
                    return Ok((
                        entry.access.clone(),
                        entry.refresh.clone(),
                        entry.csrf.clone(),
                        entry.refresh_deadline.saturating_sub(wall),
                    ));
                }
            }
            return Err(web_sessions::Rotated.into());
        }
        // A refresh keeps the sign-in. It is read under the lock: the console's stream socket may
        // have given the live session its ID after `previous` was copied.
        let sign_in = live
            .flatten()
            .and_then(|s| s.extra.get(web_sessions::SIGN_IN_ID).cloned())
            .unwrap_or_else(|| hex::encode(butterpollo_crypto::crypto::random::<16>()).into());
        extra.insert(web_sessions::SIGN_IN_ID.into(), sign_in);
        let mut next = sessions.clone();
        next.retain(|_, s| s.refresh_expires > Instant::now());
        if let Some(previous) = previous.as_ref() {
            next.retain(|_, s| s.refresh != previous.refresh);
        }
        if next.len() >= 64
            && let Some(key) = next
                .iter()
                .min_by_key(|(_, s)| s.created)
                .map(|(key, _)| key.clone())
        {
            next.remove(&key);
        }
        let access_hash = web_sessions::hash(&access);
        next.insert(
            access_hash.clone(),
            WebSession {
                created: wall,
                last_seen: wall,
                refresh: web_sessions::hash(&refresh),
                csrf: csrf.clone(),
                expires: Instant::now() + Duration::from_secs(access_deadline.saturating_sub(wall)),
                refresh_expires: Instant::now()
                    + Duration::from_secs(refresh_deadline.saturating_sub(wall)),
                access_deadline,
                refresh_deadline,
                username,
                remember_me,
                user_agent,
                remote_address,
                extra,
            },
        );
        self.save_web_sessions(&next)?;
        *sessions = next;
        if let Some(prev) = previous.as_ref() {
            let rotated_at = Instant::now();
            let mut rotated = self.rotated_web_sessions.lock().unwrap();
            rotated.retain(|_, entry| entry.rotated_at.elapsed() < REFRESH_ROTATION_GRACE);
            rotated.insert(
                prev.refresh.clone(),
                crate::state::RotatedWebSession {
                    rotated_at,
                    access: access.clone(),
                    refresh: refresh.clone(),
                    csrf: csrf.clone(),
                    refresh_deadline,
                    access_hash,
                },
            );
            let mut csrf_buckets = ROTATED_CSRF.lock().unwrap();
            csrf_buckets.retain(|_, bucket| {
                bucket.retain(|_, (at, _)| at.elapsed() < REFRESH_ROTATION_GRACE);
                !bucket.is_empty()
            });
            csrf_buckets
                .entry(self.aliases_path.clone())
                .or_default()
                .insert(prev.refresh.clone(), (rotated_at, prev.csrf.clone()));
        }
        Ok((access, refresh, csrf, refresh_deadline.saturating_sub(wall)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::legacy_cleanup::ExclusiveAppsHandle;
    use std::io::{self, Read, Seek, SeekFrom, Write};

    struct TestExclusiveHandle {
        file: std::fs::File,
        fail_read_err: Option<io::Error>,
        fail_rewrite_err: Option<io::Error>,
    }

    impl TestExclusiveHandle {
        fn open(path: &std::path::Path) -> io::Result<Self> {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)?;
            Ok(Self {
                file,
                fail_read_err: None,
                fail_rewrite_err: None,
            })
        }
    }

    impl ExclusiveAppsHandle for TestExclusiveHandle {
        fn read_to_end(&mut self) -> io::Result<Vec<u8>> {
            if let Some(err) = self.fail_read_err.take() {
                return Err(err);
            }
            let mut bytes = Vec::new();
            self.file.read_to_end(&mut bytes)?;
            Ok(bytes)
        }

        fn rewrite_and_sync(&mut self, bytes: &[u8]) -> io::Result<()> {
            if let Some(err) = self.fail_rewrite_err.take() {
                return Err(err);
            }
            self.file.seek(SeekFrom::Start(0))?;
            self.file.write_all(bytes)?;
            self.file.set_len(bytes.len() as u64)?;
            self.file.sync_all()?;
            Ok(())
        }

        fn current_stamp(&self, path: &std::path::Path) -> Option<FileStamp> {
            file_stamp(path)
        }
    }

    #[test]
    fn transient_sharing_error_classification_is_strict() {
        for io_err in [
            io::Error::from_raw_os_error(32),
            io::Error::from_raw_os_error(33),
            io::Error::new(io::ErrorKind::WouldBlock, "locked"),
        ] {
            let wrapped = anyhow::Error::new(io_err).context("reading apps.json");
            assert!(is_transient_sharing_error(&wrapped), "{wrapped:#}");
        }

        for permanent in [
            anyhow::Error::new(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "access denied",
            ))
            .context("reading apps.json"),
            anyhow::Error::new(io::Error::new(io::ErrorKind::NotFound, "missing")),
            anyhow::Error::new(serde_json::from_slice::<Value>(b"{").unwrap_err()),
            anyhow::anyhow!("the app library must be a JSON object"),
        ] {
            assert!(!is_transient_sharing_error(&permanent), "{permanent:#}");
        }
    }

    #[test]
    fn reload_apps_checked_never_negative_caches_transient_sharing_errors_but_caches_parse_errors()
    {
        let f = crate::state::test_support::Fixture::new();
        let h = &f.host;

        // 1. Transient sharing/lock errors on INITIAL READ (ERROR_SHARING_VIOLATION=32,
        //    ERROR_LOCK_VIOLATION=33, WouldBlock) must return Err, NOT negative-cache
        //    the file stamp, and succeed immediately on the very next call with the
        //    EXACT SAME file stamp once the lock clears.
        for (idx, make_err) in [
            (|| io::Error::from_raw_os_error(32)) as fn() -> io::Error,
            || io::Error::from_raw_os_error(33),
            || io::Error::new(io::ErrorKind::WouldBlock, "transient lock"),
        ]
        .into_iter()
        .enumerate()
        {
            let suffix = "x".repeat(idx + 1);
            let app_name = format!("Unlocked Read App {suffix}");
            let body = json!({
                "env": {},
                "apps": [{ "name": &app_name, "uuid": format!("read-uuid-{idx}") }]
            })
            .to_string();
            std::fs::write(&h.apps_path, &body).unwrap();
            let stamp = file_stamp(&h.apps_path);
            let stamp_before = *h.apps_stamp.lock().unwrap();
            assert_ne!(stamp_before, stamp);

            let err = h
                .reload_apps_checked_with(
                    |_| Err(make_err()),
                    |_| -> io::Result<TestExclusiveHandle> { unreachable!() },
                )
                .unwrap_err();
            assert!(is_transient_sharing_error(&err), "{err:#}");
            assert_eq!(
                *h.apps_stamp.lock().unwrap(),
                stamp_before,
                "transient initial-read error must not advance apps_stamp"
            );
            assert!(
                !h.apps_reload_failed_for(stamp),
                "transient initial-read error must not populate APPS_RELOAD_FAILED_STAMP"
            );

            // Exact same stamp on disk (file untouched): immediate retry succeeds!
            assert_eq!(file_stamp(&h.apps_path), stamp);
            h.reload_apps_checked_with(|p| std::fs::read(p), TestExclusiveHandle::open)
                .unwrap();
            assert_eq!(h.apps.read().unwrap()[0].name, app_name);
            assert_eq!(*h.apps_stamp.lock().unwrap(), stamp);
        }

        // 2. Transient sharing/lock errors on EXCLUSIVE OPEN (when normalization needs
        //    to write back, e.g. missing UUID) must also avoid negative caching and
        //    succeed immediately on the next attempt with the exact same stamp.
        for (idx, make_err) in [
            (|| io::Error::from_raw_os_error(32)) as fn() -> io::Error,
            || io::Error::from_raw_os_error(33),
            || io::Error::new(io::ErrorKind::WouldBlock, "transient exclusive lock"),
        ]
        .into_iter()
        .enumerate()
        {
            let suffix = "y".repeat(idx + 1);
            let app_name = format!("Needs Normalization {suffix}");
            let body = json!({
                "env": {},
                "apps": [{ "name": &app_name }]
            })
            .to_string();
            std::fs::write(&h.apps_path, &body).unwrap();
            let stamp = file_stamp(&h.apps_path);
            let stamp_before = *h.apps_stamp.lock().unwrap();
            assert_ne!(stamp_before, stamp);

            let err = h
                .reload_apps_checked_with(
                    |p| std::fs::read(p),
                    |_| -> io::Result<TestExclusiveHandle> { Err(make_err()) },
                )
                .unwrap_err();
            assert!(is_transient_sharing_error(&err), "{err:#}");
            assert_eq!(*h.apps_stamp.lock().unwrap(), stamp_before);
            assert!(!h.apps_reload_failed_for(stamp));

            // Exact same stamp on disk: immediate retry opens exclusively and persists UUID!
            assert_eq!(file_stamp(&h.apps_path), stamp);
            h.reload_apps_checked_with(|p| std::fs::read(p), TestExclusiveHandle::open)
                .unwrap();
            assert_eq!(h.apps.read().unwrap()[0].name, app_name);
            let persisted: Value =
                serde_json::from_slice(&std::fs::read(&h.apps_path).unwrap()).unwrap();
            assert!(
                persisted["apps"][0]["uuid"]
                    .as_str()
                    .is_some_and(|u| !u.is_empty())
            );
        }

        // 3. Transient sharing/lock errors on EXCLUSIVE READ and EXCLUSIVE REWRITE
        //    must not negative-cache and must retry immediately once unlocked.
        {
            let body =
                json!({ "env": {}, "apps": [{ "name": "Exclusive Read Retry App" }] }).to_string();
            std::fs::write(&h.apps_path, &body).unwrap();
            let stamp = file_stamp(&h.apps_path);
            let stamp_before = *h.apps_stamp.lock().unwrap();
            assert_ne!(stamp_before, stamp);
            let err = h
                .reload_apps_checked_with(
                    |p| std::fs::read(p),
                    |p| {
                        let mut handle = TestExclusiveHandle::open(p)?;
                        handle.fail_read_err = Some(io::Error::from_raw_os_error(33));
                        Ok(handle)
                    },
                )
                .unwrap_err();
            assert!(is_transient_sharing_error(&err), "{err:#}");
            assert_eq!(*h.apps_stamp.lock().unwrap(), stamp_before);
            assert!(!h.apps_reload_failed_for(stamp));
            assert_eq!(file_stamp(&h.apps_path), stamp);
            h.reload_apps_checked_with(|p| std::fs::read(p), TestExclusiveHandle::open)
                .unwrap();
            assert_eq!(h.apps.read().unwrap()[0].name, "Exclusive Read Retry App");
        }
        {
            let body = json!({ "env": {}, "apps": [{ "name": "Rewrite Retry App" }] }).to_string();
            std::fs::write(&h.apps_path, &body).unwrap();
            let stamp = file_stamp(&h.apps_path);
            let stamp_before = *h.apps_stamp.lock().unwrap();
            assert_ne!(stamp_before, stamp);
            let err = h
                .reload_apps_checked_with(
                    |p| std::fs::read(p),
                    |p| {
                        let mut handle = TestExclusiveHandle::open(p)?;
                        handle.fail_rewrite_err = Some(io::Error::from_raw_os_error(33));
                        Ok(handle)
                    },
                )
                .unwrap_err();
            assert!(is_transient_sharing_error(&err), "{err:#}");
            assert_eq!(*h.apps_stamp.lock().unwrap(), stamp_before);
            assert!(!h.apps_reload_failed_for(stamp));
            h.reload_apps_checked_with(|p| std::fs::read(p), TestExclusiveHandle::open)
                .unwrap();
            assert_eq!(h.apps.read().unwrap()[0].name, "Rewrite Retry App");
        }

        // 4. Genuine corrupt-JSON parse error MUST still negative-cache cleanly:
        //    second call with the exact same stamp returns Err from the cache
        //    without re-reading disk.
        std::fs::write(&h.apps_path, b"{ corrupt json").unwrap();
        let corrupt_stamp = file_stamp(&h.apps_path);
        assert!(
            h.reload_apps_checked_with(|p| std::fs::read(p), TestExclusiveHandle::open)
                .is_err()
        );
        assert_eq!(*h.apps_stamp.lock().unwrap(), corrupt_stamp);
        assert!(h.apps_reload_failed_for(corrupt_stamp));
        assert!(
            h.reload_apps_checked_with(
                |_| panic!("negative-cached corrupt apps.json must not be re-read"),
                |_| -> io::Result<TestExclusiveHandle> { unreachable!() },
            )
            .is_err()
        );

        // 5. Genuine permanent ACL `PermissionDenied` MUST still negative-cache cleanly.
        std::fs::write(
            &h.apps_path,
            br#"{"env":{},"apps":[{"name":"AclBlocked","uuid":"acl-1"}]}"#,
        )
        .unwrap();
        let acl_stamp = file_stamp(&h.apps_path);
        assert_ne!(acl_stamp, corrupt_stamp);
        let acl_err = h
            .reload_apps_checked_with(
                |_| {
                    Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "acl denied",
                    ))
                },
                |_| -> io::Result<TestExclusiveHandle> { unreachable!() },
            )
            .unwrap_err();
        assert!(!is_transient_sharing_error(&acl_err));
        assert_eq!(*h.apps_stamp.lock().unwrap(), acl_stamp);
        assert!(h.apps_reload_failed_for(acl_stamp));
        assert!(
            h.reload_apps_checked_with(
                |_| panic!("negative-cached ACL-denied apps.json must not be re-read"),
                |_| -> io::Result<TestExclusiveHandle> { unreachable!() },
            )
            .is_err()
        );
    }
}
