//! Background games share the isolated Windows provider, never a user's
//! Work attachment. Only an adapter with private game media and controller
//! routing may own the launch. A workspace catalog alone is insufficient.

use crate::state::{Launch, Shared};
use butterpollo_session::{
    nucleus::mode,
    state::{Client, SECOND_SCREEN_SUFFIX},
    workstation::game::Game,
};

/// Installed by a verified game-capable provider only. Check is read-only,
/// including for Continue here. Start owns its transport and cleanup and
/// must recheck the paired device, approved game and private routes before
/// publishing. The ordinary monitor, audio and input paths are never used.
pub trait BackgroundGames: Send + Sync {
    fn check(&self, client: &Client, game: &Game) -> Result<(), &'static str>;
    fn start(
        &self,
        host: &Shared,
        launch: Launch,
        game: Game,
        size: (u32, u32),
        resume: bool,
    ) -> anyhow::Result<Launch>;
}

/// Private game transport provisioned with the isolated worker. The
/// transport keeps its lease until its last media and input task exits.
pub trait PrivateGames: Send + Sync {
    fn busy(&self) -> bool;
    fn approved(&self, client: &Client, game: &Game) -> bool;
    fn open(
        &self,
        host: &Shared,
        launch: Launch,
        game: Game,
        size: (u32, u32),
        resume: bool,
    ) -> anyhow::Result<Launch>;
}

pub(crate) fn checked(
    host: &Shared,
    launch: &Launch,
) -> Result<(std::sync::Arc<dyn BackgroundGames>, Game), &'static str> {
    let provider = host.background_games.get().ok_or(mode::UNAVAILABLE)?;
    if host.work_access.disconnect_pending() || host.launch_stopped() {
        return Err("Work is disconnecting. Try the background game again after it finishes.");
    }
    if launch.guest().is_some()
        || launch.is_guest_room()
        || launch.client.is_webrtc()
        || launch.client.uuid.ends_with(SECOND_SCREEN_SUFFIX)
    {
        return Err("Start an isolated background game from the paired device's main screen.");
    }
    let target = Game::select(mode::Mode::Workstation, &launch.client.uuid, launch.app_id)
        .ok_or("Choose a game in the library for background streaming.")?;
    provider.check(&launch.client, &target)?;
    Ok((provider, target))
}

/// Dedicated game routes are provisioned independently of Work grants.
pub(super) struct Registered(pub std::sync::Weak<crate::state::Host>);
impl BackgroundGames for Registered {
    fn check(&self, client: &Client, game: &Game) -> Result<(), &'static str> {
        let h = self.0.upgrade().ok_or(mode::UNAVAILABLE)?;
        let runtime = h.work_runtime.get().ok_or(mode::UNAVAILABLE)?;
        if !runtime.game_available()
            || h.work_access.disconnect_pending()
            || !h.paired.read().is_ok_and(|p| {
                p.clients.iter().any(|c| {
                    c.enabled
                        && c.uuid == client.uuid
                        && c.cert == client.cert
                        && c.perm == client.perm
                })
            })
        {
            return Err(mode::UNAVAILABLE);
        }
        runtime
            .resources
            .services
            .games()
            .ok_or(mode::UNAVAILABLE)?
            .approved(client, game)
            .then_some(())
            .ok_or(mode::UNAVAILABLE)
    }
    fn start(
        &self,
        h: &Shared,
        launch: Launch,
        game: Game,
        size: (u32, u32),
        resume: bool,
    ) -> anyhow::Result<Launch> {
        use butterpollo_session::session::{Role, Transport};
        let runtime = h
            .work_runtime
            .get()
            .ok_or_else(|| anyhow::anyhow!(mode::UNAVAILABLE))?;
        let _admission = runtime
            .admission
            .try_lock()
            .map_err(|_| anyhow::anyhow!(mode::UNAVAILABLE))?;
        let (_, fresh) = checked(h, &launch).map_err(anyhow::Error::msg)?;
        anyhow::ensure!(
            fresh.id() == game.id()
                && self.0.ptr_eq(&std::sync::Arc::downgrade(h))
                && launch.transport == Transport::GameStream
                && launch.role == Role::Stream
                && launch.background == Some(true)
                && launch.nucleus.is_none()
                && !launch.host_audio
                && !launch.mic_only()
                && size.0 > 0
                && size.1 > 0,
            mode::UNAVAILABLE
        );
        runtime
            .resources
            .services
            .games()
            .ok_or_else(|| anyhow::anyhow!(mode::UNAVAILABLE))?
            .open(h, launch, fresh, size, resume)
    }
}
