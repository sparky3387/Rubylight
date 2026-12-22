//! `GET /stream/doctor` and `POST /stream/doctor/apply` (`docs/native-api.md`,
//! "Stream Doctor"): which host stage lost the caller's stream time over the
//! last 30 seconds, and the session-only remedies the host applies and undoes
//! for it. Reading needs View or Launch; a remedy needs Launch and the stream's
//! ownership. The rules live in `butterpollo_session::native::doctor`; this
//! gathers what the host already measures, on request only.
use super::{Failure, Reply, caller, json, read_body, require, require_view_or_launch};
use axum::{
    Extension,
    extract::{Request, State},
    http::StatusCode,
};
use butterpollo_session::{
    native::{
        LAUNCH,
        doctor::{self, Facts, Refusal},
    },
    session::Role,
    state::Client,
};
use butterpollo_stream::{
    nvhttp,
    state::{Session, Shared},
    tls::Connection,
};
use rubylight_native_api::{
    doctor::{
        DoctorAction, DoctorApplyRequest, DoctorSnapshot, EncoderFacts, RemedyId, WINDOW_SECONDS,
    },
    error::ErrorCode,
};
use std::{
    sync::{Arc, PoisonError, atomic::Ordering},
    time::{Duration, Instant},
};

/// `GET /stream/doctor`.
pub async fn read(State(h): State<Shared>, Extension(c): Extension<Connection>) -> Reply {
    let client = caller(&h, &c)?;
    require_view_or_launch(&client)?;
    let snapshot = tokio::task::spawn_blocking(move || {
        let own = own_stream(&h, &client);
        snapshot(&h, client.allows(LAUNCH), own.as_deref())
    })
    .await
    .map_err(|error| Failure::internal("read the stream doctor", error))?;
    Ok(json(StatusCode::OK, &snapshot))
}

/// `POST /stream/doctor/apply`: applies or undoes one remedy, then answers
/// with the snapshot after it.
pub async fn apply(
    State(h): State<Shared>,
    Extension(c): Extension<Connection>,
    request: Request,
) -> Reply {
    let client = caller(&h, &c)?;
    require(&client, LAUNCH, "Launch applications")?;
    let request: DoctorApplyRequest =
        serde_json::from_slice(&read_body(request).await?).map_err(|error| {
            Failure::new(
                ErrorCode::InvalidRequest,
                format!("The body is not a Stream Doctor request: {error}."),
            )
        })?;
    let snapshot = tokio::task::spawn_blocking(move || {
        // Recheck live pairing and Launch permission right before applying a remedy.
        let client = caller(&h, &c)?;
        require(&client, LAUNCH, "Launch applications")?;
        run(&h, &client, &request)
    })
    .await
    .map_err(|error| Failure::internal("apply the stream doctor's remedy", error))??;
    Ok(json(StatusCode::OK, &snapshot))
}

fn refused(refusal: Refusal) -> Failure {
    Failure::new(refusal.code(), refusal.message())
}

fn run(
    h: &Shared,
    client: &Client,
    request: &DoctorApplyRequest,
) -> Result<DoctorSnapshot, Failure> {
    let s = own_stream(h, client).ok_or_else(|| refused(Refusal::NoSession))?;
    let owner = owns(&s);
    let ceiling = ceiling_kbps(h, &s);
    let mut trials = s.doctor.lock().unwrap_or_else(PoisonError::into_inner);
    let undo = request.action == DoctorAction::Undo;
    match request.remedy {
        RemedyId::BitrateStepdown => {
            // The bitrate with the launch's FEC share inside it: the step keeps the share,
            // so the encoder's rate moves by the same fifth and an undo gives back the same.
            let (live, share) = s.client_bitrate();
            let (kbps, launch_share) = if undo {
                trials.begin_undo(
                    owner,
                    request.remedy,
                    request.trial_id.as_deref(),
                    live,
                    ceiling,
                )
            } else {
                trials
                    .check_apply(owner, request.remedy, live, ceiling)
                    .map(|target| (target, share))
            }
            .map_err(refused)?;
            if !s.set_client_bitrate_from(live, kbps, launch_share) {
                return Err(refused(Refusal::Moved));
            }
            nvhttp::client_bitrate_set(&s, kbps, kbps);
            if undo {
                trials.undone();
            } else {
                trials.applied(live, share, kbps);
            }
            tracing::info!(
                client = %client.name,
                undo,
                from_kbps = live,
                to_kbps = kbps,
                "stream doctor: bitrate step-down {}",
                if undo { "undone" } else { "applied" }
            );
        }
        RemedyId::WifiKeepAwake => {
            let live_ms = s.wifi_keepawake_ms();
            let target_ms = if undo {
                trials.begin_undo_keepawake(owner, request.trial_id.as_deref(), live_ms)
            } else {
                trials.check_apply_keepawake(owner, live_ms)
            }
            .map_err(refused)?;
            let applied_ms = s.set_wifi_keepawake_ms(target_ms);
            if undo {
                trials.undone_keepawake();
            } else {
                trials.applied_keepawake(live_ms, applied_ms);
            }
            tracing::info!(
                client = %client.name,
                undo,
                from_ms = live_ms,
                to_ms = applied_ms,
                "stream doctor: wifi keep-awake {}",
                if undo { "undone" } else { "applied" }
            );
        }
        RemedyId::Unknown => return Err(refused(Refusal::UnknownRemedy)),
    }
    drop(trials);
    Ok(snapshot(h, true, Some(&s)))
}

/// The most a client may set on `s` now: `max_bitrate` and its codec's
/// runtime cap (PyroWave's is higher than the others').
fn ceiling_kbps(h: &Shared, s: &Session) -> u32 {
    butterpollo_media_policy::stream_policy::runtime_bitrate_kbps_for(
        &h.config.read().unwrap_or_else(PoisonError::into_inner),
        s.config.codec,
        u32::MAX,
    )
}

/// The caller's live stream, a Stream before a monitor or input session.
fn own_stream(h: &Shared, client: &Client) -> Option<Arc<Session>> {
    let sessions = h.sessions.lock().unwrap_or_else(PoisonError::into_inner);
    let mut own: Vec<_> = sessions
        .active
        .values()
        .filter(|s| !s.stopping() && s.launch.client.uuid == client.uuid)
        .cloned()
        .collect();
    own.sort_by_key(|s| s.launch.role != Role::Stream);
    own.into_iter().next()
}

/// A guest watches or plays along in another device's game.
fn owns(s: &Session) -> bool {
    s.launch.guest().is_none()
}

/// The caller's snapshot; `may_change` is its Launch permission.
fn snapshot(h: &Shared, may_change: bool, s: Option<&Session>) -> DoctorSnapshot {
    let Some(s) = s else {
        let idle = Facts {
            session_active: false,
            owner: false,
            may_change,
            ceiling_kbps: 0,
            live_keepawake_ms: 0,
            encoder: None,
            stages: None,
        };
        return doctor::snapshot(idle, &Default::default());
    };
    let mode = s.stream_mode();
    let encoder = EncoderFacts {
        backend: s
            .encoder
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
        codec: butterpollo_media_policy::timing_record::codec_name(s.config.codec).into(),
        hdr: s.hdr_active(),
        width: mode.width,
        height: mode.height,
        fps: mode.fps_millihz.saturating_add(500) / 1000,
        live_bitrate_kbps: s.bitrate.load(Ordering::Acquire),
        fec_percent: u32::try_from(s.fec_percent()).unwrap_or(u32::MAX),
    };
    let window = Duration::from_secs(WINDOW_SECONDS.into());
    let report = s
        .stats
        .stutter_recent(mode.period(), window, Instant::now());
    let rates = s.console_pipeline_rates();
    let facts = Facts {
        session_active: true,
        owner: owns(s),
        may_change,
        ceiling_kbps: ceiling_kbps(h, s),
        live_keepawake_ms: s.wifi_keepawake_ms(),
        encoder: Some(encoder),
        stages: doctor::stages(&report, rates.as_ref()),
    };
    doctor::snapshot(
        facts,
        &s.doctor.lock().unwrap_or_else(PoisonError::into_inner),
    )
}
