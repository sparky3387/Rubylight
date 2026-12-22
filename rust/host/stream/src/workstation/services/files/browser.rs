//! Per-visit integrations for the ordered Work data channel. Each operation
//! checks the live issuer, approval, worker and policy before releasing data.
use super::*;
use anyhow::Result;
use butterpollo_session::{
    clipboard_image::{Image, decode_png, encode_png},
    workstation::{native::CallerGrant, transfer::TransferSource},
};
use butterpollo_win_io::audio::Opus;
use serde_json::json;
use sha2::{Digest, Sha256};

const CHUNK: u64 = 16 * 1024;
const MAX_FILE: u64 = 64 << 20;
const MAX_TRANSFERS: usize = 4;
const MAX_STAGED: u64 = 128 << 20;
const CLIPBOARD_POLL: Duration = Duration::from_millis(500);
pub type Response = (Value, Vec<u8>);

#[derive(Clone)]
pub struct BrowserAccess {
    provider: Weak<WindowsServices>,
    member: Attachment,
    visit: u64,
    valid: Arc<dyn Fn() -> bool + Send + Sync>,
}
impl BrowserAccess {
    pub(in crate::workstation::services) fn new(
        provider: &Arc<WindowsServices>,
        member: &Attachment,
        visit: u64,
        valid: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            provider: Arc::downgrade(provider),
            member: member.clone(),
            visit,
            valid,
        }
    }
    fn check(&self) -> Result<(Arc<WindowsServices>, ProviderSession, wire::CallerStatus)> {
        let p = self.provider.upgrade().context("provider stopped")?;
        ensure!((self.valid)() && p.browser_control(&self.member, self.visit));
        let h = p.host.upgrade().context("host stopped")?;
        let grant = credential(&h, &self.member).context("grant expired")?;
        let session = p
            .controller_session(&self.member)
            .ok()
            .context("stale controller")?;
        Ok((p, session, CallerGrant::control(&grant).as_status()))
    }
    pub fn playback(&self) -> bool {
        self.check().is_ok_and(|(p, _, rights)| {
            p.playback
                && rights
                    .peripherals
                    .contains(&wire::PeripheralClass::Playback)
        })
    }
    pub fn open(&self) -> Result<BrowserChannel> {
        let (p, session, _) = self.check()?;
        let policy_revision = p.provisioned().context("missing policy")?.0;
        let encoder = if self.playback() {
            let encoder = Opus::new(&crate::stream::audio_encoder::ffmpeg_directory()?, 2, false)?;
            ensure!(
                p.playback_route
                    .compare_exchange(0, self.visit, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            );
            p.listening.store(true, Ordering::Release);
            Some(encoder)
        } else {
            None
        };
        Ok(BrowserChannel {
            policy_revision,
            access: self.clone(),
            session,
            encoder,
            cursors: Cursors::default(),
            offers: Offers::default(),
            next_poll: Instant::now(),
            uploads: HashMap::new(),
            downloads: HashMap::new(),
        })
    }
}
struct Upload {
    revision: u64,
    file: File,
    output: Destination,
    chunk: u64,
    size: u64,
    offset: u64,
    hash: Sha256,
}
struct Download {
    revision: u64,
    source: PinnedSource,
    offset: u64,
    hash: Sha256,
}
struct Candidate {
    file: File,
    name: String,
    share: ShareId,
    size: u64,
}
impl Candidate {
    fn open(root: &SharedFolderConfig, path: &str, expected: &ExpectedUser) -> Result<Self> {
        let file = open_source(root, path, expected)?;
        let size = file.metadata()?.len();
        ensure!(size <= MAX_FILE);
        Ok(Self {
            file,
            size,
            name: path.rsplit('/').next().context("missing name")?.into(),
            share: root.share_id()?,
        })
    }
}
struct Offer {
    token: String,
    file: Candidate,
    sent: bool,
    started: Instant,
}
#[derive(Default)]
struct Offers {
    revision: Option<clipboard::Revision>,
    items: Vec<Offer>,
}
impl Offers {
    fn push(&mut self, file: Candidate) -> Result<()> {
        ensure!(self.items.len() < MAX_TRANSFERS);
        self.items.push(Offer {
            token: uuid::Uuid::new_v4().simple().to_string(),
            file,
            sent: false,
            started: Instant::now(),
        });
        Ok(())
    }
    fn emit(&mut self, allowed: bool) -> Option<Value> {
        if !allowed {
            self.items.clear();
            return None;
        }
        self.items.retain(|o| o.started.elapsed() < RESERVATION_TTL);
        let offer = self.items.iter_mut().find(|o| !o.sent)?;
        offer.sent = true;
        Some(
            json!({"type":"file_offer","transfer_id":offer.token,"total_bytes":offer.file.size,
            "files":[{"name":offer.file.name,"size":offer.file.size}]}),
        )
    }
    fn respond(&mut self, token: &str, accept: bool, allowed: bool) -> Result<Option<Candidate>> {
        if !allowed {
            self.items.clear();
            bail!("file offer revoked")
        }
        let index = self
            .items
            .iter()
            .position(|o| o.sent && o.token == token)
            .context("unknown offer")?;
        let offer = self.items.remove(index);
        ensure!(offer.started.elapsed() < RESERVATION_TTL);
        Ok(accept.then_some(offer.file))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UploadTarget {
    Share,
    Clipboard,
}

fn upload_target(msg: &Value, rights: &wire::CallerStatus, path: &str) -> Result<UploadTarget> {
    if msg.get("share_id").is_some_and(|v| !v.is_null()) {
        Ok(UploadTarget::Share)
    } else {
        ensure!(rights.clipboard_write && path.is_empty());
        Ok(UploadTarget::Clipboard)
    }
}

fn upload_available(count: usize, reserved: u64, size: u64) -> bool {
    count < MAX_TRANSFERS && size <= MAX_FILE && reserved <= MAX_STAGED - size
}

fn start_download(
    downloads: &mut HashMap<String, Download>,
    revision: u64,
    token: &str,
    file: Candidate,
    allowed: &dyn Fn() -> bool,
) -> Result<Value> {
    ensure!(allowed() && downloads.len() < MAX_TRANSFERS && !downloads.contains_key(token));
    let source = pin(file.file, file.share, id(), id())?;
    ensure!(source.size() == file.size && file.size <= MAX_FILE && allowed());
    let reply = json!({"type":"file_download_start","transfer_id":token,"name":file.name,
        "size":source.size(),"sha256":hex::encode(source.digest().as_bytes()),"chunk_size":CHUNK});
    downloads.insert(
        token.into(),
        Download {
            revision,
            source,
            offset: 0,
            hash: Sha256::new(),
        },
    );
    Ok(reply)
}

pub struct BrowserChannel {
    policy_revision: u64,
    access: BrowserAccess,
    session: ProviderSession,
    encoder: Option<Opus>,
    cursors: Cursors<(u64, u64, String, usize)>,
    offers: Offers,
    next_poll: Instant,
    uploads: HashMap<String, Upload>,
    downloads: HashMap<String, Download>,
}
impl Drop for BrowserChannel {
    fn drop(&mut self) {
        if self.encoder.is_some()
            && let Some(p) = self.access.provider.upgrade()
            && p.playback_route
                .compare_exchange(self.access.visit, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            p.listening.store(false, Ordering::Release);
            let _ = p.worker.call_playback(
                &self.session,
                Operation::StopPlayback(self.access.visit),
                &|| true,
            );
        }
    }
}

fn number(msg: &Value, key: &str) -> Result<u64> {
    msg[key].as_u64().context("invalid Work number")
}
fn transfer(msg: &Value) -> Result<&str> {
    let id = msg["transfer_id"].as_str().context("missing transfer ID")?;
    ensure!(!id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control));
    Ok(id)
}
fn listing(
    folder: &SharedFolderConfig,
    path: &str,
    start: usize,
    expected_user: &ExpectedUser,
    allowed: &dyn Fn() -> bool,
) -> Result<(Value, Option<usize>)> {
    let (entries, next) = directory_page(
        folder,
        path,
        start,
        (512, 2048),
        expected_user,
        allowed,
        |item| {
            let kind = if item.is_dir { "directory" } else { "file" };
            Some(json!({
                "name": item.name,
                "kind": kind,
                "path": item.relative,
                "size": item.size,
                "modified_at_ms": item.modified_unix_ms,
            }))
        },
    )?;
    Ok((
        json!({"type":"files_list","share_id":folder.id,"path":path,"entries":entries}),
        next,
    ))
}
impl BrowserChannel {
    /// A reconfiguration retires private staging, download handles,
    /// directory continuations and anything queued for the old policy.
    pub fn refresh_policy(&mut self) -> Result<bool> {
        let (p, s, _) = self.access.check()?;
        ensure!(s == self.session);
        let revision = p
            .policy
            .lock()
            .map_err(|_| anyhow::anyhow!("policy unavailable"))?
            .0;
        if revision == self.policy_revision {
            return Ok(false);
        }
        self.offers = Offers::default();
        self.cursors.clear();
        self.downloads.clear();
        self.uploads.clear();
        self.policy_revision = revision;
        Ok(true)
    }
    pub fn audio(&mut self) -> Result<Option<Vec<u8>>> {
        let Some(encoder) = &mut self.encoder else {
            return Ok(None);
        };
        let (p, s, rights) = self.access.check()?;
        ensure!(
            s == self.session
                && p.playback
                && rights
                    .peripherals
                    .contains(&wire::PeripheralClass::Playback)
        );
        if !p.listening.load(Ordering::Acquire) {
            return Ok(None);
        }
        let allowed = || {
            self.access.playback()
                && p.playback_route.load(Ordering::Acquire) == self.access.visit
                && p.listening.load(Ordering::Acquire)
        };
        let began = Instant::now();
        let op = Operation::Playback {
            route: self.access.visit,
            limit: 1,
        };
        let Answer::Audio(mut packets) = p
            .rpc_playback(&s, op, &allowed)
            .ok()
            .context("playback retired")?
        else {
            bail!("playback refused")
        };
        let Some(mut packet) = packets.pop() else {
            return Ok(None);
        };
        ensure!(packets.is_empty() && packet.samples.len() == 480 && allowed());
        let captured = began
            .checked_sub(Duration::from_micros(packet.age_us.into()))
            .context("invalid playback age")?;
        if captured.elapsed() >= rubylight_wire::work_audio::BLOCK_EXPIRY {
            packet.samples.fill(0);
            return Ok(None);
        }
        let mut samples = [0.0f32; 480];
        for (dst, &n) in samples.iter_mut().zip(packet.samples.iter()) {
            *dst = f32::from(n) / 32768.;
        }
        packet.samples.fill(0);
        let encoded = encoder.encode(&samples);
        samples.fill(0.);
        let encoded = encoded?;
        ensure!(allowed());
        Ok((captured.elapsed() < rubylight_wire::work_audio::BLOCK_EXPIRY).then_some(encoded))
    }
    pub fn request(&mut self, msg: &Value, bytes: &[u8]) -> Result<Option<Response>> {
        let (p, s, rights) = self.access.check()?;
        ensure!(s == self.session && p.worker.observe(&s)?.session.target == s.identity);
        let (revision, policy) = p.provisioned().context("policy unavailable")?;
        ensure!(revision == self.policy_revision);
        let allowed = || {
            self.access
                .check()
                .is_ok_and(|(_, session, _)| session == s)
                && p.policy.lock().is_ok_and(|policy| policy.0 == revision)
        };
        let kind = msg["type"].as_str().context("missing message type")?;
        let generation = self.access.member.generation;
        let root = || -> Result<&SharedFolderConfig> {
            let share = number(msg, "share_id")?;
            policy
                .shared_folders
                .iter()
                .find(|f| f.id == share)
                .context("unknown share")
        };
        let path = msg["path"].as_str().unwrap_or("");
        let mut data = vec![];
        let answer = match kind {
            "work-switch-presentation" | "switch_presentation" => {
                let h = p.host.upgrade().context("host stopped")?;
                let mut message = msg.clone();
                message["type"] = json!("work-switch-presentation");
                h.work_runtime
                    .get()
                    .context("runtime unavailable")?
                    .browser(
                        &h,
                        crate::workstation::runtime::BrowserCommand::Message {
                            visit: self.access.visit,
                            message,
                        },
                    )
                    .map_err(|_| anyhow::anyhow!("presentation refused"))?
            }
            "clipboard_read" | "clipboard_read_image" => {
                ensure!(rights.clipboard_read);
                let format = if kind == "clipboard_read" {
                    clipboard::Format::Text
                } else {
                    clipboard::Format::Image
                };
                let (rev, _) = p
                    .clipboard_revision(&s)
                    .ok()
                    .context("clipboard unavailable")?;
                let mut item = p
                    .copy(&s, rev, format, &allowed)
                    .ok()
                    .and_then(|v| v.ok())
                    .context("clipboard changed")?;
                match &mut item {
                    clipboard::Item::Text(text) => json!({"type":"clipboard_text","text":text}),
                    clipboard::Item::Image {
                        width,
                        height,
                        rgba,
                    } => {
                        let mut image = Image {
                            width: *width,
                            height: *height,
                            rgba: std::mem::take(rgba),
                        };
                        let result = encode_png(&image);
                        *rgba = std::mem::take(&mut image.rgba);
                        data = result?;
                        ensure!(data.len() <= 8 << 20);
                        json!({"type":"clipboard_image","mime":"image/png","byte_length":data.len()})
                    }
                    _ => bail!("invalid format"),
                }
            }
            "clipboard_write" | "clipboard_write_image" => {
                ensure!(rights.clipboard_write);
                let rev = p.revision(&s).ok().context("clipboard unavailable")?;
                let item = if kind == "clipboard_write" {
                    clipboard::Item::Text(msg["text"].as_str().context("missing text")?.into())
                } else {
                    ensure!(number(msg, "byte_length")? == bytes.len() as u64);
                    let Image {
                        width,
                        height,
                        rgba,
                    } = match msg["mime"].as_str() {
                        Some("image/png") => {
                            ensure!(bytes.len() <= 8 << 20 && bytes.len() >= 24);
                            let w = u32::from_be_bytes(bytes[16..20].try_into()?);
                            let h = u32::from_be_bytes(bytes[20..24].try_into()?);
                            ensure!(u64::from(w) * u64::from(h) <= 8 << 20);
                            decode_png(bytes)?
                        }
                        Some("image/rgba") => {
                            ensure!(bytes.len() <= 32 << 20);
                            Image {
                                width: number(msg, "width")?.try_into()?,
                                height: number(msg, "height")?.try_into()?,
                                rgba: bytes.to_vec(),
                            }
                        }
                        _ => bail!("unsupported image"),
                    };
                    clipboard::Item::Image {
                        width,
                        height,
                        rgba,
                    }
                };
                ensure!(
                    item.validate().is_ok()
                        && p.paste(&s, rev, item, &allowed).is_ok_and(|v| v.is_ok())
                );
                json!({"type":"clipboard_written"})
            }
            "files_list_shares" => {
                ensure!(
                    (rights.files_read || rights.files_write)
                        && number(msg, "generation")? == generation
                );
                let folders=policy.shared_folders.iter().map(|f|json!({"id":f.id,"name":f.name,"read_only":f.read_only || !rights.files_write})).collect::<Vec<_>>();
                json!({"type":"files_shares","shared_folders":folders,"policy_revision":revision})
            }
            "files_list" => {
                ensure!(rights.files_read && number(msg, "generation")? == generation);
                let folder = root()?;
                let start = match msg.get("cursor") {
                    None | Some(Value::Null) => 0,
                    Some(token) => {
                        let (r, id, parent, index) = self
                            .cursors
                            .remove(token.as_str().context("missing cursor")?)
                            .context("unknown cursor")?;
                        ensure!(r == revision && id == folder.id && parent == path);
                        index
                    }
                };
                let expected_user = p
                    .expected_user(&s)
                    .map_err(|_| anyhow::anyhow!("user identity unavailable"))?;
                let (mut result, next) = listing(folder, path, start, &expected_user, &allowed)?;
                if let Some(index) = next {
                    let token = uuid::Uuid::new_v4().simple().to_string();
                    result["next_cursor"] = json!(token);
                    self.cursors
                        .insert(token, (revision, folder.id, path.into(), index));
                }
                result
            }
            "file_transfer_start" => {
                ensure!(rights.files_write && number(msg, "generation")? == generation);
                let token = transfer(msg)?;
                ensure!(!self.uploads.contains_key(token));
                let name = msg["name"].as_str().context("missing name")?;
                let size = number(msg, "size")?;
                let chunk = number(msg, "chunk_size")?;
                ensure!(
                    upload_available(
                        self.uploads.len(),
                        self.uploads.values().map(|u| u.size).sum(),
                        size
                    ) && (1024..=CHUNK).contains(&chunk)
                        && size.div_ceil(chunk) == number(msg, "total_chunks")?
                );
                let expected_user = p
                    .expected_user(&s)
                    .map_err(|_| anyhow::anyhow!("user identity unavailable"))?;
                let output = match upload_target(msg, &rights, path)? {
                    UploadTarget::Share => Destination::new(root()?, path, name, &expected_user)?,
                    UploadTarget::Clipboard => Destination::clipboard(name, &expected_user)?,
                };
                let h = p.host.upgrade().context("host stopped")?;
                let file = staging(&h)?;
                self.uploads.insert(
                    token.into(),
                    Upload {
                        revision,
                        file,
                        output,
                        chunk,
                        size,
                        offset: 0,
                        hash: Sha256::new(),
                    },
                );
                return Ok(None);
            }
            "file_transfer_chunk" => {
                ensure!(rights.files_write);
                let entry = self
                    .uploads
                    .get_mut(transfer(msg)?)
                    .context("missing upload")?;
                ensure!(
                    entry.revision == revision
                        && entry.offset < entry.size
                        && entry.offset == number(msg, "offset")?
                        && number(msg, "seq")? == entry.offset / entry.chunk
                        && number(msg, "total_chunks")? == entry.size.div_ceil(entry.chunk)
                        && number(msg, "byte_length")? == bytes.len() as u64
                        && bytes.len() as u64 == entry.chunk.min(entry.size - entry.offset)
                );
                ensure!(allowed());
                entry.file.write_all(bytes)?;
                entry.hash.update(bytes);
                entry.offset += bytes.len() as u64;
                return Ok(None);
            }
            "file_transfer_end" => {
                ensure!(rights.files_write);
                let token = transfer(msg)?;
                let entry = self.uploads.remove(token).context("missing upload")?;
                let digest = hex::encode(entry.hash.finalize());
                ensure!(
                    entry.revision == revision
                        && entry.offset == entry.size
                        && number(msg, "total_bytes")? == entry.size
                        && number(msg, "total_chunks")? == entry.size.div_ceil(entry.chunk)
                        && msg["sha256"] == digest
                );
                let staged = entry.output.stage(entry.file, &allowed)?;
                ensure!(allowed());
                staged.finish()?;
                json!({"type":"file_transfer_complete","transfer_id":token,"sha256":digest,"total_bytes":entry.size})
            }
            "file_download_request" => {
                ensure!(rights.files_read && number(msg, "generation")? == generation);
                let token = transfer(msg)?;
                ensure!(
                    self.downloads.len() < MAX_TRANSFERS && !self.downloads.contains_key(token)
                );
                let expected_user = p
                    .expected_user(&s)
                    .map_err(|_| anyhow::anyhow!("user identity unavailable"))?;
                let file = Candidate::open(root()?, path, &expected_user)?;
                start_download(&mut self.downloads, revision, token, file, &allowed)?
            }
            "file_offer_accept" | "file_offer_decline" => {
                ensure!(number(msg, "generation")? == generation);
                let token = transfer(msg)?;
                let accept = kind == "file_offer_accept";
                let current = rights.files_read
                    && rights.clipboard_read
                    && allowed()
                    && self.offers.revision
                        == Some(p.revision(&s).ok().context("clipboard unavailable")?);
                let Some(file) = self.offers.respond(token, accept, current)? else {
                    return Ok(None);
                };
                start_download(&mut self.downloads, revision, token, file, &allowed)?
            }
            "file_transfer_cancel" | "file_download_cancel" => {
                let token = transfer(msg)?;
                self.uploads.remove(token);
                self.downloads.remove(token);
                return Ok(None);
            }
            _ => bail!("unsupported Work control"),
        };
        ensure!(allowed());
        Ok(Some((answer, data)))
    }

    // One transfer ID per file so consent and stream verification are
    // unambiguous. Never offer clipboard contents predating this controller.
    fn poll_offers(&mut self) -> Result<Option<Response>> {
        if Instant::now() < self.next_poll {
            return Ok(None);
        }
        self.next_poll = Instant::now() + CLIPBOARD_POLL;
        let (p, s, rights) = self.access.check()?;
        ensure!(self.session == s);
        if !rights.files_read || !rights.clipboard_read {
            self.offers = Offers::default();
            return Ok(None);
        }
        let Ok((revision, format)) = p.clipboard_revision(&s) else {
            // A busy clipboard must not disconnect the video session. Discard
            // stale offers and establish a fresh baseline on the next poll.
            self.offers = Offers::default();
            return Ok(None);
        };
        let previous = self.offers.revision.replace(revision);
        if previous != Some(revision) {
            self.offers.items.clear();
        }
        let allowed = || {
            self.access
                .check()
                .is_ok_and(|(_, session, r)| session == s && r.files_read && r.clipboard_read)
                && p.policy
                    .lock()
                    .is_ok_and(|policy| policy.0 == self.policy_revision)
        };
        if previous.is_some_and(|old| old < revision) && format == Some(clipboard::Format::Files) {
            let (version, policy) = p.provisioned().context("missing policy")?;
            ensure!(
                version == self.policy_revision
                    && p.worker.observe(&s)?.session.target == s.identity
            );
            let op = Operation::Read(revision.get().try_into()?, clipboard::Format::Files.into());
            let Ok(Answer::Data(data)) = p.rpc(&s, op, &allowed) else {
                return Ok(None);
            };
            let paths = data.into_paths()?;
            if paths.len() > MAX_TRANSFERS {
                return Ok(None);
            }
            let mut offers = Offers {
                revision: Some(revision),
                ..Default::default()
            };
            let expected_user = p
                .expected_user(&s)
                .map_err(|_| anyhow::anyhow!("user identity unavailable"))?;
            for path in paths {
                ensure!(allowed());
                let Ok((root, relative)) = clipboard_path(&policy, &path) else {
                    return Ok(None);
                };
                let Ok(file) = Candidate::open(root, &relative, &expected_user) else {
                    return Ok(None);
                };
                offers.push(file)?;
            }
            if p.revision(&s).ok() != Some(revision) {
                return Ok(None);
            }
            self.offers = offers;
        }
        Ok(self.offers.emit(allowed()).map(|msg| (msg, vec![])))
    }

    pub fn next_download(&mut self) -> Result<Option<Response>> {
        let Some(token) = self.downloads.keys().next().cloned() else {
            return self.poll_offers();
        };
        let (p, s, rights) = self.access.check()?;
        ensure!(
            rights.files_read
                && s == self.session
                && p.worker.observe(&s)?.session.target == s.identity
        );
        let allowed =
            || (self.access.valid)() && p.policy.lock().is_ok_and(|v| v.0 == self.policy_revision);
        ensure!(allowed());
        let reply = download_record(&mut self.downloads, &token, self.policy_revision)?;
        ensure!(allowed());
        Ok(Some(reply))
    }
}

fn download_record(
    downloads: &mut HashMap<String, Download>,
    token: &str,
    revision: u64,
) -> Result<Response> {
    let entry = downloads.get_mut(token).context("missing download")?;
    ensure!(entry.revision == revision);
    let source = &mut entry.source;
    let offset = entry.offset;
    if offset == source.size() {
        let entry = downloads.remove(token).context("expired download")?;
        let digest = hex::encode(entry.hash.finalize());
        ensure!(digest == hex::encode(entry.source.digest().as_bytes()));
        return Ok((
            json!({"type":"file_download_end","transfer_id":token,"total_bytes":offset,"total_chunks":offset.div_ceil(CHUNK),"sha256":digest}),
            vec![],
        ));
    }
    let mut data = vec![0; CHUNK.min(source.size() - offset) as usize];
    source
        .open_at(source.share(), source.source(), source.version(), offset)
        .map_err(|_| anyhow::anyhow!("file changed"))?
        .read_exact(&mut data)?;
    entry.hash.update(&data);
    entry.offset += data.len() as u64;
    Ok((
        json!({"type":"file_download_chunk","transfer_id":token,"offset":offset,"seq":offset/CHUNK,"byte_length":data.len()}),
        data,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn candidate() -> Candidate {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .custom_flags(0x04000000)
            .open(path)
            .unwrap();
        file.write_all(b"abc").unwrap();
        Candidate {
            file,
            name: "abc.txt".into(),
            share: ShareId::new(1).unwrap(),
            size: 3,
        }
    }
    #[test]
    fn file_offer_emit_accept_and_verified_download() {
        let mut offers = Offers::default();
        offers.push(candidate()).unwrap();
        let msg = offers.emit(true).unwrap();
        assert_eq!(msg["type"], "file_offer");
        assert_eq!(msg["files"][0], json!({"name":"abc.txt","size":3}));
        assert!(offers.emit(true).is_none());
        let token = transfer(&msg).unwrap();
        let file = offers.respond(token, true, true).unwrap().unwrap();
        assert!(offers.respond(token, true, true).is_err());
        let mut downloads = HashMap::new();
        let start = start_download(&mut downloads, 1, token, file, &|| true).unwrap();
        assert_eq!(start["type"], "file_download_start");
        assert_eq!(start["transfer_id"], token);
        assert_eq!(start["sha256"], hex::encode(Sha256::digest(b"abc")));
        assert_eq!(downloads.len(), 1);
        assert!(download_record(&mut downloads, token, 2).is_err());
        let (chunk, bytes) = download_record(&mut downloads, token, 1).unwrap();
        assert_eq!(chunk["type"], "file_download_chunk");
        assert_eq!(bytes, b"abc");
        let (end, _) = download_record(&mut downloads, token, 1).unwrap();
        assert_eq!(end["type"], "file_download_end");
        assert_eq!(end["sha256"], start["sha256"]);
        assert!(downloads.is_empty());
    }
    #[test]
    fn file_offer_decline_and_revocation_retire_handles() {
        let mut offers = Offers::default();
        offers.push(candidate()).unwrap();
        let msg = offers.emit(true).unwrap();
        assert!(
            offers
                .respond(transfer(&msg).unwrap(), false, true)
                .unwrap()
                .is_none()
        );
        assert!(offers.items.is_empty());
        offers.push(candidate()).unwrap();
        let msg = offers.emit(true).unwrap();
        assert!(
            offers
                .respond(transfer(&msg).unwrap(), true, false)
                .is_err()
        );
        assert!(offers.items.is_empty());
        offers.push(candidate()).unwrap();
        assert!(offers.emit(false).is_none());
        assert!(offers.items.is_empty());
        let mut downloads = HashMap::new();
        assert!(start_download(&mut downloads, 1, "expired", candidate(), &|| false).is_err());
        assert!(downloads.is_empty());
    }
    #[test]
    fn limits_include_outstanding_reservations() {
        assert!(upload_available(1, MAX_FILE, MAX_FILE));
        assert!(!upload_available(2, MAX_STAGED, 1));
        assert!(!upload_available(MAX_TRANSFERS, 0, 0));
        let mut offers = Offers::default();
        for _ in 0..MAX_TRANSFERS {
            offers.push(candidate()).unwrap();
        }
        assert!(offers.push(candidate()).is_err());
    }
    #[test]
    fn file_transfer_start_enforces_clipboard_write_and_handles_null_share_id() {
        let mut rights = wire::CallerStatus {
            role: wire::WorkRole::Control,
            wan: false,
            control: true,
            terminal: false,
            clipboard_read: false,
            clipboard_write: false,
            files_read: true,
            files_write: true,
            notifications: false,
            approval_required: false,
            peripherals: Vec::new(),
        };
        // Explicit non-null share_id targets a share and does not require clipboard_write.
        assert_eq!(
            upload_target(&json!({"share_id": 7}), &rights, "docs").unwrap(),
            UploadTarget::Share
        );
        // Non-null invalid share_id still routes to share validation, never clipboard.
        assert_eq!(
            upload_target(&json!({"share_id": "bad"}), &rights, "").unwrap(),
            UploadTarget::Share
        );
        // Omitted or null share_id targets clipboard and must fail closed without clipboard_write.
        assert!(upload_target(&json!({}), &rights, "").is_err());
        assert!(upload_target(&json!({"share_id": null}), &rights, "").is_err());

        rights.clipboard_write = true;
        assert_eq!(
            upload_target(&json!({}), &rights, "").unwrap(),
            UploadTarget::Clipboard
        );
        assert_eq!(
            upload_target(&json!({"share_id": null}), &rights, "").unwrap(),
            UploadTarget::Clipboard
        );
        // Clipboard uploads still forbid non-empty share paths.
        assert!(upload_target(&json!({"share_id": null}), &rights, "sub").is_err());
    }
}
