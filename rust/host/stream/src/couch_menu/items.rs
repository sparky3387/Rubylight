//! The couch menu's extension rows (`docs/couch-menu-design.md` section 4.3).
//!
//! [`ITEMS`] is the one registration point. Each host feature that can change at
//! runtime registers one [`Item`] whose `value` and `set` delegate directly to
//! that feature's own runtime getter and setter, keeping feature logic out of
//! the menu model. Labels live in the host catalogue (`couch_menu/items/<key>`).
use crate::locale as i18n;
use crate::session_actions::{self, Failure};
use crate::state::{Session, Shared};
use crate::stream::dvr;
use butterpollo_config::config::PrivacyCurtainMode;
use butterpollo_media_policy::audio_dsp::{
    self, Inactive, Key as AudioKey, Settings as AudioSettings,
};
use butterpollo_session::{
    audio_dsp_api,
    couch_menu_model::model::{Applies, Availability, Control, items as model_items},
    native::{self, LAUNCH},
    session::Role,
    session_state::Refusal,
    state::{Client, device_uuid},
};
use rubylight_native_api::{
    audio::AudioWrite,
    error::ErrorCode,
    radeon::{Change, Choice, Value},
};
use rubylight_protocol::stream_dvr::{Reason as DvrReason, State as DvrState};

/// One extension row.
pub(crate) trait Item: Sync {
    /// One of `couch_menu_model::model::items`; the label is the catalogue string
    /// at `items::label_path(key)`.
    fn key(&self) -> &'static str;
    /// `Hidden` when the feature does not apply to this session or caller.
    fn available(&self, h: &Shared, s: &Session, client: Option<&Client>) -> Availability;
    fn value(&self, h: &Shared, s: &Session, locale: &str) -> Control;
    /// Runs on the menu worker. The caller's Host control is checked first
    /// when [`Item::needs_host_control`] says so.
    fn set(&self, h: &Shared, s: &Session, client: &Client, value: Value) -> Result<(), Failure>;
    fn needs_host_control(&self) -> bool;
    fn applies(&self, h: &Shared, s: &Session) -> Applies;
}

struct AudioItem {
    key: AudioKey,
}

impl AudioItem {
    const fn new(key: AudioKey) -> Self {
        Self { key }
    }
}

/// The starting audio choice `s` resolves before live changes: the launch
/// parameter, the device's remembered live choice for the app, then the app,
/// device and host config (same precedence as `native_api/audio.rs`).
fn audio_base(h: &Shared, s: &Session) -> Result<AudioSettings, Failure> {
    let config = crate::stream::effective_config(h, &s.launch)
        .map_err(|error| Failure::internal("read the stream's audio settings", error))?;
    let remembered = h
        .audio_memory
        .recall(&s.launch.client.uuid, s.launch.app_id);
    Ok(audio_dsp::resolve(&config, &s.launch.options, remembered))
}

impl Item for AudioItem {
    fn key(&self) -> &'static str {
        match self.key {
            AudioKey::NightMode => model_items::AUDIO_NIGHT_MODE,
            AudioKey::HeadphoneSurround => model_items::AUDIO_HEADPHONE_SURROUND,
        }
    }

    fn available(&self, _h: &Shared, s: &Session, client: Option<&Client>) -> Availability {
        if s.stopping() || s.launch.role != Role::Stream {
            return Availability::Hidden;
        }
        let Some(client) = client else {
            return Availability::Hidden;
        };
        if session_actions::require_view_or_launch(client).is_err() {
            return Availability::Hidden;
        }
        if s.launch.client.uuid != client.uuid {
            return Availability::Hidden;
        }
        match s.audio.reason(self.key) {
            None | Some(Inactive::NextStream) => Availability::Ready,
            Some(reason) => Availability::Locked(reason.message(self.key).into()),
        }
    }

    fn value(&self, h: &Shared, s: &Session, _locale: &str) -> Control {
        let base = audio_base(h, s).unwrap_or_default();
        let audio = audio_dsp_api::state(Some(&s.audio), base);
        let id = audio_dsp_api::key_id(self.key);
        let on = audio
            .settings
            .iter()
            .find(|setting| setting.id == id)
            .and_then(|setting| match setting.value {
                Some(Value::Bool(on)) => Some(on),
                _ => None,
            })
            .unwrap_or_else(|| self.key.of(s.audio.settings(base)));
        Control::Toggle(on)
    }

    fn set(&self, h: &Shared, s: &Session, client: &Client, value: Value) -> Result<(), Failure> {
        session_actions::require_view_or_launch(client)?;
        if s.stopping() || s.launch.role != Role::Stream {
            return Err(Refusal::NoSession.into());
        }
        if s.launch.client.uuid != client.uuid {
            return Err(Refusal::NotOwner.into());
        }
        let base = audio_base(h, s)?;
        let write = AudioWrite {
            changes: vec![Change {
                id: audio_dsp_api::key_id(self.key).into(),
                value,
            }],
        };
        audio_dsp_api::apply(&s.audio, base, &write).map_err(|error| {
            let error = *error;
            let failure = Failure::new(error.code, error.message);
            match error.setting {
                Some(id) => failure.for_setting(&id),
                None => failure,
            }
        })?;
        tracing::info!(
            client = %client.name,
            setting = self.key(),
            "couch menu: audio setting changed for this stream"
        );
        Ok(())
    }

    fn needs_host_control(&self) -> bool {
        false
    }

    fn applies(&self, _h: &Shared, s: &Session) -> Applies {
        if s.audio.reason(self.key) == Some(Inactive::NextStream) {
            Applies::NextStream
        } else {
            Applies::Live
        }
    }
}

struct PrivacyCurtainItem;

/// Whether `uuid` (with `host_control`) may toggle the physical monitor curtain:
/// Host control, or the device playing the game (same rule as `native_api/privacy_curtain.rs`).
fn may_toggle_curtain(h: &Shared, uuid: &str, host_control: bool) -> bool {
    host_control
        || h.session_snapshot()
            .owner
            .as_deref()
            .is_some_and(|owner| device_uuid(owner) == device_uuid(uuid))
}

impl Item for PrivacyCurtainItem {
    fn key(&self) -> &'static str {
        model_items::PRIVACY_CURTAIN
    }

    fn available(&self, h: &Shared, s: &Session, client: Option<&Client>) -> Availability {
        if s.stopping() || s.launch.role != Role::Stream || s.launch.guest().is_some() {
            return Availability::Hidden;
        }
        let Some(client) = client else {
            return Availability::Hidden;
        };
        if session_actions::require(client, LAUNCH, "Launch applications").is_err() {
            return Availability::Hidden;
        }
        if !may_toggle_curtain(h, &client.uuid, native::host_control(client)) {
            return Availability::Hidden;
        }
        if !h.privacy_curtain.snapshot(true).can_toggle {
            return Availability::Hidden;
        }
        Availability::Ready
    }

    fn value(&self, h: &Shared, _s: &Session, locale: &str) -> Control {
        let snap = h.privacy_curtain.snapshot(true);
        let index = match snap.mode {
            PrivacyCurtainMode::Off => 0,
            PrivacyCurtainMode::Blank => 1,
            PrivacyCurtainMode::Poster => 2,
        };
        let label = |path: &str, fallback: &str| {
            i18n::catalogue(locale, path).unwrap_or_else(|| fallback.to_owned())
        };
        Control::Choice {
            index,
            options: vec![
                Choice {
                    value: "off".into(),
                    label: label("couch_menu/off", "Off"),
                },
                Choice {
                    value: "blank".into(),
                    label: label("couch_menu/curtain_blank", "Blank"),
                },
                Choice {
                    value: "poster".into(),
                    label: label("couch_menu/curtain_poster", "Poster"),
                },
            ],
        }
    }

    fn set(&self, h: &Shared, s: &Session, client: &Client, value: Value) -> Result<(), Failure> {
        session_actions::require(client, LAUNCH, "Launch applications")?;
        if s.stopping() || s.launch.role != Role::Stream {
            return Err(Refusal::NoSession.into());
        }
        if s.launch.guest().is_some()
            || !may_toggle_curtain(h, &client.uuid, native::host_control(client))
        {
            return Err(Failure::new(
                ErrorCode::NotSessionOwner,
                "Only the device playing the game, or a device with Host control, can toggle the privacy curtain.",
            ));
        }
        if !h.privacy_curtain.snapshot(true).can_toggle {
            return Err(Refusal::NoSession.into());
        }
        let mode = match value {
            Value::Choice(ref mode) => match mode.as_str() {
                "off" => PrivacyCurtainMode::Off,
                "blank" => PrivacyCurtainMode::Blank,
                "poster" => PrivacyCurtainMode::Poster,
                _ => {
                    return Err(Failure::new(
                        ErrorCode::InvalidValue,
                        "privacy_curtain must be off, blank, or poster.",
                    )
                    .for_setting(self.key()));
                }
            },
            _ => {
                return Err(Failure::new(
                    ErrorCode::InvalidValue,
                    "privacy_curtain must be off, blank, or poster.",
                )
                .for_setting(self.key()));
            }
        };
        h.privacy_curtain.set_mode(mode, &h.directory);
        tracing::info!(
            client = %client.name,
            mode = ?mode,
            "couch menu: privacy curtain mode changed"
        );
        Ok(())
    }

    fn needs_host_control(&self) -> bool {
        false
    }

    fn applies(&self, _h: &Shared, _s: &Session) -> Applies {
        Applies::Live
    }
}

struct SaveClipItem;

fn dvr_refused(reason: DvrReason) -> Failure {
    let failure = Failure::new(ErrorCode::DvrRefused, dvr::reason_text(reason));
    match reason {
        DvrReason::Disabled => failure.for_setting("dvr_enabled"),
        DvrReason::Busy | DvrReason::NoKeyframeYet => failure.retry_after(1000),
        _ => failure,
    }
}

impl Item for SaveClipItem {
    fn key(&self) -> &'static str {
        model_items::SAVE_CLIP
    }

    fn available(&self, h: &Shared, s: &Session, client: Option<&Client>) -> Availability {
        if s.stopping() || !s.launch.plain_stream() || s.launch.guest().is_some() {
            return Availability::Hidden;
        }
        let Some(client) = client else {
            return Availability::Hidden;
        };
        if session_actions::require(client, LAUNCH, "Launch applications").is_err() {
            return Availability::Hidden;
        }
        if !dvr::owned_by(h, &client.uuid) {
            return Availability::Hidden;
        }
        let Some(shared) = h.dvr.active_for(&s.launch.id) else {
            return Availability::Hidden;
        };
        if shared.stopping() || !s.dvr.is_armed() {
            return Availability::Hidden;
        }
        match shared.live().state {
            DvrState::Off | DvrState::Unsupported => Availability::Hidden,
            DvrState::Saving => Availability::Locked(dvr::reason_text(DvrReason::Busy).into()),
            DvrState::Armed | DvrState::Recording | DvrState::Error => Availability::Ready,
        }
    }

    fn value(&self, h: &Shared, s: &Session, _locale: &str) -> Control {
        let label = h
            .dvr
            .active_for(&s.launch.id)
            .map(|shared| shared.live().buffered_secs)
            .filter(|&secs| secs > 0)
            .map(|secs| format!("{secs} s"))
            .unwrap_or_default();
        Control::Action(label)
    }

    fn set(&self, h: &Shared, s: &Session, client: &Client, value: Value) -> Result<(), Failure> {
        session_actions::require(client, LAUNCH, "Launch applications")?;
        if s.launch.guest().is_some() {
            return Err(dvr_refused(DvrReason::PermissionDenied));
        }
        if s.stopping() || !s.launch.plain_stream() {
            return Err(dvr_refused(DvrReason::NotStreaming));
        }
        if !dvr::owned_by(h, &client.uuid) {
            return Err(dvr_refused(DvrReason::PermissionDenied));
        }
        let Some(shared) = h.dvr.active_for(&s.launch.id) else {
            return Err(dvr_refused(DvrReason::NotStreaming));
        };
        if shared.stopping() || !s.dvr.is_armed() {
            return Err(dvr_refused(DvrReason::NotStreaming));
        }
        if value != Value::Bool(true) {
            return Err(
                Failure::new(ErrorCode::InvalidValue, "save_clip takes true.")
                    .for_setting(self.key()),
            );
        }
        let clip = dvr::save_clip(h, None).map_err(dvr_refused)?;
        tracing::info!(
            client = %client.name,
            clip_id = %clip.id,
            duration_ms = clip.duration_ms,
            "couch menu: saved instant replay clip"
        );
        Ok(())
    }

    fn needs_host_control(&self) -> bool {
        false
    }

    fn applies(&self, _h: &Shared, _s: &Session) -> Applies {
        Applies::Live
    }
}

static NIGHT_MODE: AudioItem = AudioItem::new(AudioKey::NightMode);
static HEADPHONE_SURROUND: AudioItem = AudioItem::new(AudioKey::HeadphoneSurround);
static PRIVACY_CURTAIN: PrivacyCurtainItem = PrivacyCurtainItem;
static SAVE_CLIP: SaveClipItem = SaveClipItem;

/// The registered rows, in menu order. Each feature adds one line.
pub(crate) static ITEMS: &[&dyn Item] = &[
    &NIGHT_MODE,
    &HEADPHONE_SURROUND,
    &PRIVACY_CURTAIN,
    &SAVE_CLIP,
];

/// The registered row with `key`.
pub(crate) fn find<'a>(items: &[&'a dyn Item], key: &str) -> Option<&'a dyn Item> {
    items.iter().copied().find(|item| item.key() == key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_support::Fixture;
    use butterpollo_config::config::Config;
    use butterpollo_session::{
        couch_menu_model::model::items,
        native::{LAUNCH, VIEW},
        session::dvr_tap::TapUnit,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn couch_menu_registered_rows_are_model_items_once_each() {
        let keys: Vec<&str> = ITEMS.iter().map(|item| item.key()).collect();
        assert_eq!(
            keys,
            [
                items::AUDIO_NIGHT_MODE,
                items::AUDIO_HEADPHONE_SURROUND,
                items::PRIVACY_CURTAIN,
                items::SAVE_CLIP,
            ]
        );
        for (at, item) in ITEMS.iter().enumerate() {
            assert!(
                items::ALL.contains(&item.key()),
                "{} is no model item",
                item.key()
            );
            assert!(
                ITEMS[..at].iter().all(|other| other.key() != item.key()),
                "{} is registered twice",
                item.key()
            );
        }
    }

    #[test]
    fn couch_menu_audio_items_gate_permissions_roles_and_toggle_live() {
        let f = Fixture::new();
        let client = f.client(VIEW | LAUNCH);
        let stream = f.session(client.clone(), Role::Stream);

        // Ready for a live Stream session with View or Launch.
        assert_eq!(
            NIGHT_MODE.available(&f.host, &stream, Some(&client)),
            Availability::Ready
        );
        assert_eq!(
            HEADPHONE_SURROUND.available(&f.host, &stream, Some(&client)),
            Availability::Ready
        );
        assert_eq!(
            NIGHT_MODE.value(&f.host, &stream, "en"),
            Control::Toggle(false)
        );
        assert_eq!(
            HEADPHONE_SURROUND.value(&f.host, &stream, "en"),
            Control::Toggle(false)
        );
        assert_eq!(NIGHT_MODE.applies(&f.host, &stream), Applies::Live);
        assert_eq!(HEADPHONE_SURROUND.applies(&f.host, &stream), Applies::Live);

        // Live toggle writes through `audio_dsp_api::apply` onto `s.audio`.
        NIGHT_MODE
            .set(&f.host, &stream, &client, Value::Bool(true))
            .unwrap();
        HEADPHONE_SURROUND
            .set(&f.host, &stream, &client, Value::Bool(true))
            .unwrap();
        assert_eq!(
            NIGHT_MODE.value(&f.host, &stream, "en"),
            Control::Toggle(true)
        );
        assert_eq!(
            HEADPHONE_SURROUND.value(&f.host, &stream, "en"),
            Control::Toggle(true)
        );
        assert!(stream.audio.settings(AudioSettings::default()).night_mode);
        assert!(
            stream
                .audio
                .settings(AudioSettings::default())
                .headphone_surround
        );

        // Non-boolean value is rejected as invalid_value.
        let err = NIGHT_MODE
            .set(&f.host, &stream, &client, Value::Choice("on".into()))
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidValue);

        // Inactive reasons: NextStream stays Ready with Applies::NextStream; other reasons lock.
        stream
            .audio
            .set_reason(AudioKey::HeadphoneSurround, Some(Inactive::NextStream));
        assert_eq!(
            HEADPHONE_SURROUND.available(&f.host, &stream, Some(&client)),
            Availability::Ready
        );
        assert_eq!(
            HEADPHONE_SURROUND.applies(&f.host, &stream),
            Applies::NextStream
        );
        stream
            .audio
            .set_reason(AudioKey::HeadphoneSurround, Some(Inactive::GameOnlyAudio));
        assert_eq!(
            HEADPHONE_SURROUND.available(&f.host, &stream, Some(&client)),
            Availability::Locked(
                Inactive::GameOnlyAudio
                    .message(AudioKey::HeadphoneSurround)
                    .into()
            )
        );
        stream
            .audio
            .set_reason(AudioKey::NightMode, Some(Inactive::Muted));
        assert_eq!(
            NIGHT_MODE.available(&f.host, &stream, Some(&client)),
            Availability::Locked(Inactive::Muted.message(AudioKey::NightMode).into())
        );

        // Monitor-only, input-only, unauthorized, and wrong-owner sessions hide/refuse audio items.
        let no_perm = Client {
            perm: 0,
            ..client.clone()
        };
        assert_eq!(
            NIGHT_MODE.available(&f.host, &stream, Some(&no_perm)),
            Availability::Hidden
        );
        assert_eq!(
            NIGHT_MODE.available(&f.host, &stream, None),
            Availability::Hidden
        );
        assert_eq!(
            NIGHT_MODE
                .set(&f.host, &stream, &no_perm, Value::Bool(false))
                .unwrap_err()
                .code(),
            ErrorCode::PermissionRequired
        );
        let other = Client {
            uuid: "other-device".into(),
            ..client.clone()
        };
        assert_eq!(
            NIGHT_MODE.available(&f.host, &stream, Some(&other)),
            Availability::Hidden
        );
        assert_eq!(
            NIGHT_MODE
                .set(&f.host, &stream, &other, Value::Bool(false))
                .unwrap_err()
                .code(),
            ErrorCode::NotSessionOwner
        );

        for role in [Role::RemoteMonitor, Role::InputOnly] {
            let non_stream = f.session(client.clone(), role);
            assert_eq!(
                NIGHT_MODE.available(&f.host, &non_stream, Some(&client)),
                Availability::Hidden
            );
            assert_eq!(
                HEADPHONE_SURROUND.available(&f.host, &non_stream, Some(&client)),
                Availability::Hidden
            );
            assert_eq!(
                NIGHT_MODE
                    .set(&f.host, &non_stream, &client, Value::Bool(true))
                    .unwrap_err()
                    .code(),
                ErrorCode::NoSession
            );
        }
    }

    #[test]
    fn couch_menu_privacy_curtain_gates_owner_host_control_and_cycles_modes() {
        let f = Fixture::new();
        let owner = f.client(VIEW | LAUNCH);
        let stream = f.session(owner.clone(), Role::Stream);

        // Hidden until the stream registers a privacy-curtain lease.
        assert_eq!(
            PRIVACY_CURTAIN.available(&f.host, &stream, Some(&owner)),
            Availability::Hidden
        );

        let config = Config::parse("privacy_curtain_mode = off\n").unwrap();
        let _guard = f.host.privacy_curtain.begin_stream(
            stream.launch.id.clone(),
            &config,
            None,
            &f.host.directory,
        );

        // Session owner with LAUNCH sees it even without host_control.
        assert_eq!(
            PRIVACY_CURTAIN.available(&f.host, &stream, Some(&owner)),
            Availability::Ready
        );
        assert!(!PRIVACY_CURTAIN.needs_host_control());

        // Second screen of the same paired owner device is also eligible.
        let second_screen = owner.clone().second_screen();
        assert_eq!(
            PRIVACY_CURTAIN.available(&f.host, &stream, Some(&second_screen)),
            Availability::Ready
        );

        // View-only client (no LAUNCH) is hidden and refused.
        let view_only = Client {
            perm: VIEW,
            ..owner.clone()
        };
        assert_eq!(
            PRIVACY_CURTAIN.available(&f.host, &stream, Some(&view_only)),
            Availability::Hidden
        );
        assert_eq!(
            PRIVACY_CURTAIN
                .set(&f.host, &stream, &view_only, Value::Choice("blank".into()))
                .unwrap_err()
                .code(),
            ErrorCode::PermissionRequired
        );

        // Non-owner without host_control is hidden and refused; with host_control it is allowed.
        let mut other = Client {
            name: "Other".into(),
            uuid: "other-device".into(),
            perm: VIEW | LAUNCH,
            ..owner.clone()
        };
        assert_eq!(
            PRIVACY_CURTAIN.available(&f.host, &stream, Some(&other)),
            Availability::Hidden
        );
        assert_eq!(
            PRIVACY_CURTAIN
                .set(&f.host, &stream, &other, Value::Choice("blank".into()))
                .unwrap_err()
                .code(),
            ErrorCode::NotSessionOwner
        );
        other
            .extra
            .insert("host_control".into(), serde_json::json!(true));
        assert_eq!(
            PRIVACY_CURTAIN.available(&f.host, &stream, Some(&other)),
            Availability::Ready
        );

        // Monitor-only and input-only sessions hide the curtain item.
        for role in [Role::RemoteMonitor, Role::InputOnly] {
            let non_stream = f.session(owner.clone(), role);
            assert_eq!(
                PRIVACY_CURTAIN.available(&f.host, &non_stream, Some(&owner)),
                Availability::Hidden
            );
        }

        // Initial readback is Off (index 0) with localized choice labels.
        let Control::Choice { index, options } = PRIVACY_CURTAIN.value(&f.host, &stream, "de")
        else {
            panic!("expected choice control");
        };
        assert_eq!(index, 0);
        let labels: Vec<&str> = options.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["Aus", "Schwarz", "Poster"]);

        // Cycle Off -> Blank -> Poster -> Off and verify live readback at each step.
        for (wire, expected_idx, expected_mode) in [
            ("blank", 1, PrivacyCurtainMode::Blank),
            ("poster", 2, PrivacyCurtainMode::Poster),
            ("off", 0, PrivacyCurtainMode::Off),
        ] {
            PRIVACY_CURTAIN
                .set(&f.host, &stream, &owner, Value::Choice(wire.into()))
                .unwrap();
            assert_eq!(f.host.privacy_curtain.snapshot(true).mode, expected_mode);
            let Control::Choice { index, .. } = PRIVACY_CURTAIN.value(&f.host, &stream, "en")
            else {
                panic!("expected choice control");
            };
            assert_eq!(index, expected_idx, "mode {wire}");
        }

        // Unknown choice value is rejected.
        let err = PRIVACY_CURTAIN
            .set(&f.host, &stream, &owner, Value::Choice("blur".into()))
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidValue);
    }

    /// Minimal valid H.264 Annex-B IDR frame for end-to-end DVR clip save verification.
    fn h264_idr_bytes() -> Vec<u8> {
        const SPS: &[u8] = &[
            0x67, 0x64, 0x00, 0x0c, 0xac, 0xd9, 0x43, 0x44, 0x79, 0x65, 0xc0, 0x44, 0x00, 0x00,
            0x03, 0x00, 0x04, 0x00, 0x00, 0x03, 0x00, 0xf0, 0x3c, 0x50, 0xa6, 0x58,
        ];
        const PPS: &[u8] = &[0x68, 0xeb, 0xe3, 0xcb, 0x22, 0xc0];
        let mut out = Vec::new();
        for unit in [SPS, PPS, &[0x65, 0x88, 0x84, 0x21, 0x01][..]] {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(unit);
        }
        out
    }

    #[test]
    fn couch_menu_save_clip_requires_armed_dvr_and_saves_replay_clip() {
        let f = Fixture::new();
        let owner = f.client(VIEW | LAUNCH);
        let stream = f.session(owner.clone(), Role::Stream);

        // Hidden before DVR is armed.
        assert_eq!(
            SAVE_CLIP.available(&f.host, &stream, Some(&owner)),
            Availability::Hidden
        );
        assert_eq!(
            SAVE_CLIP
                .set(&f.host, &stream, &owner, Value::Bool(true))
                .unwrap_err()
                .code(),
            ErrorCode::DvrRefused
        );

        // Arm DVR for this stream.
        let dvr_cfg = Config::parse("dvr_enabled = true\ndvr_ring_seconds = 30\n").unwrap();
        *f.host.config.write().unwrap() = dvr_cfg.clone();
        let shared = dvr::start(&f.host, &stream, &dvr_cfg).expect("dvr armed");

        // Ready for owner with LAUNCH on the armed stream.
        assert_eq!(
            SAVE_CLIP.available(&f.host, &stream, Some(&owner)),
            Availability::Ready
        );
        assert_eq!(
            SAVE_CLIP.value(&f.host, &stream, "en"),
            Control::Action(String::new())
        );

        // Hidden for another stream (e.g. second screen or monitor) that does not hold the buffer.
        let second = f.session(owner.clone().second_screen(), Role::Stream);
        assert_eq!(
            SAVE_CLIP.available(&f.host, &second, Some(&owner.clone().second_screen())),
            Availability::Hidden
        );
        let monitor = f.session(owner.clone(), Role::RemoteMonitor);
        assert_eq!(
            SAVE_CLIP.available(&f.host, &monitor, Some(&owner)),
            Availability::Hidden
        );

        // Hidden and refused for View-only caller without LAUNCH or non-owner caller.
        let view_only = Client {
            perm: VIEW,
            ..owner.clone()
        };
        assert_eq!(
            SAVE_CLIP.available(&f.host, &stream, Some(&view_only)),
            Availability::Hidden
        );
        assert_eq!(
            SAVE_CLIP
                .set(&f.host, &stream, &view_only, Value::Bool(true))
                .unwrap_err()
                .code(),
            ErrorCode::PermissionRequired
        );
        let other = Client {
            uuid: "other-device".into(),
            ..owner.clone()
        };
        assert_eq!(
            SAVE_CLIP.available(&f.host, &stream, Some(&other)),
            Availability::Hidden
        );
        assert_eq!(
            SAVE_CLIP
                .set(&f.host, &stream, &other, Value::Bool(true))
                .unwrap_err()
                .code(),
            ErrorCode::DvrRefused
        );

        // Non-true value is refused.
        assert_eq!(
            SAVE_CLIP
                .set(&f.host, &stream, &owner, Value::Bool(false))
                .unwrap_err()
                .code(),
            ErrorCode::InvalidValue
        );

        // While worker reports Saving, row is Locked with Busy reason; buffered_secs shows on value.
        shared.set_live(|live| {
            live.state = DvrState::Saving;
            live.buffered_secs = 12;
        });
        assert_eq!(
            SAVE_CLIP.available(&f.host, &stream, Some(&owner)),
            Availability::Locked(dvr::reason_text(DvrReason::Busy).into())
        );
        assert_eq!(
            SAVE_CLIP.value(&f.host, &stream, "en"),
            Control::Action("12 s".into())
        );
        shared.set_live(|live| live.state = DvrState::Armed);

        // Push a valid H.264 IDR + P frame into the tap and save a real clip through SaveClipItem.
        let t0 = Instant::now();
        assert!(
            stream
                .dvr
                .video(h264_idr_bytes(), TapUnit::Whole, true, t0, false)
                .is_none()
        );
        assert!(
            stream
                .dvr
                .video(
                    vec![0, 0, 0, 1, 0x41, 0x9a, 0x22],
                    TapUnit::Whole,
                    false,
                    t0 + Duration::from_millis(33),
                    false,
                )
                .is_none()
        );
        // Wait briefly for the worker to ingest the keyframe into its ring buffer.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saved = Err(Failure::new(ErrorCode::DvrRefused, "not tried"));
        while Instant::now() < deadline {
            saved = SAVE_CLIP.set(&f.host, &stream, &owner, Value::Bool(true));
            if saved.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        saved.expect("save_clip should succeed once keyframe is ingested");

        let clips = crate::dvr_store::list(&dvr::effective_clips_dir(&f.host));
        assert_eq!(clips.len(), 1, "one replay clip written to disk");

        dvr::end(&f.host, &stream);
        assert_eq!(
            SAVE_CLIP.available(&f.host, &stream, Some(&owner)),
            Availability::Hidden
        );
    }
}
