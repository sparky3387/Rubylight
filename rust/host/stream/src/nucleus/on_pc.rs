//! This PC behind the [`Pc`] and [`Instance`] seams: `butterpollo_win_io::nucleus`.
use super::*;

/// This PC.
#[cfg_attr(test, allow(dead_code, reason = "tests never reach the real PC"))]
pub struct OnPc;
impl Pc for OnPc {
    fn unavailable(&self) -> Option<String> {
        if !butterpollo_win_io::process::is_system() {
            return Some("Co-op sessions need the host to run as the Rubylight Windows service, which starts the co-op helper as the signed-in user".into());
        }
        butterpollo_media_policy::os_gate::missing(
            butterpollo_win_display::display::windows_build(),
            butterpollo_media_policy::os_gate::Feature::WgcWindow,
        )
    }
    fn installed(&self, configured: &str) -> Result<Option<PathBuf>> {
        install::installed(&butterpollo_session::paths::data_root(), configured)
    }
    fn instead(&self, configured: &str) -> Option<(Unusable, String)> {
        // Kept from `installed`'s check moments before.
        let found = install::found(&butterpollo_session::paths::data_root(), configured).ok()??;
        let notice = found.notice()?;
        Some((found.instead?, notice))
    }
    fn put_back(&self, folder: &Path) -> Result<()> {
        butterpollo_win_io::nucleus::layers::put_back_to_leave(folder)
    }
    fn open(&self, folder: &Path) -> Result<Box<dyn Window>> {
        Ok(Box::new(butterpollo_win_io::nucleus::session::open(
            folder,
        )?))
    }
    fn running(&self) -> Result<Option<u32>> {
        butterpollo_win_io::nucleus::session::running()
    }
    fn catalog(&self, folder: &Path) -> Result<Catalog> {
        files::catalog(folder, true)
    }
    fn free_pads(&self) -> Result<usize> {
        pads::free(&mut pads::System::open()?)
    }
    fn one_player(&self, app: &App) -> Result<Setup, Refusal> {
        // A Steam game's link: the .exe Steam starts for it.
        if !starts_exe(app)
            && let Some(appid) = serde_json::to_value(app)
                .ok()
                .and_then(|app| butterpollo_session::steam::game_of(&app))
        {
            let roots = butterpollo_win_io::steam::roots();
            let mut launch = None;
            self.as_game_user(&mut || {
                launch = Some(butterpollo_session::steam::game_executable(appid, &roots));
            })
            .map_err(|error| {
                Refusal::unavailable(format!(
                    "Rubylight could not check Steam app {appid} as the signed-in user: {error:#}"
                ))
            })?;
            let launch = launch
                .ok_or_else(|| {
                    Refusal::unavailable(format!(
                        "Rubylight could not check Steam app {appid} as the signed-in user"
                    ))
                })?
                .map_err(Refusal::not_found)?;
            return Ok(Setup {
                anti_cheat: launch.vac.then_some("Valve Anti-Cheat"),
                arguments: steam_arguments(&launch.arguments, command(app).unwrap_or_default()),
                ..Setup::new(
                    &launch.exe.to_string_lossy(),
                    &app.name,
                    Some((appid, &launch.install_dir.to_string_lossy())),
                )
            });
        }
        let exe = executable(app)
            .filter(|_| starts_exe(app))
            .filter(|exe| Path::new(exe).is_absolute())
            .ok_or_else(|| {
                Refusal::missing(&Missing::NoExecutable {
                    app: app.name.clone(),
                })
            })?;
        refuse_path(exe).map_err(|missing| Refusal::missing(&missing))?;
        let roots = butterpollo_win_io::steam::roots();
        let args = arguments(app);
        let mut is_file = false;
        let mut steam = None;
        self.as_game_user(&mut || {
            is_file = Path::new(exe).is_file();
            if is_file {
                // An .exe in a Steam library is its Steam app's, as a link would be.
                steam = Some(butterpollo_session::steam::library_app(
                    Path::new(exe),
                    &args,
                    &roots,
                ));
            }
        })
        .map_err(|error| {
            Refusal::unavailable(format!(
                "Rubylight could not check {} as the signed-in user: {error:#}",
                file_name(exe)
            ))
        })?;
        if !is_file {
            return Err(Refusal::not_found(not_on_this_pc(exe)));
        }
        let steam = steam
            .ok_or_else(|| {
                Refusal::unavailable(format!(
                    "Rubylight could not check {} as the signed-in user",
                    file_name(exe)
                ))
            })?
            .map_err(Refusal::not_found)?;
        Ok(match steam {
            Some(steam) => Setup {
                anti_cheat: steam.vac.then_some("Valve Anti-Cheat"),
                arguments: args,
                ..Setup::new(
                    exe,
                    &app.name,
                    Some((steam.appid, &steam.install_dir.to_string_lossy())),
                )
            },
            None => Setup {
                arguments: args,
                ..Setup::new(exe, &app.name, None)
            },
        })
    }
    fn as_game_user(&self, work: &mut dyn FnMut()) -> Result<()> {
        butterpollo_win_io::user_folder::as_user(work).map_err(|error| anyhow::anyhow!("{error}"))
    }
    fn account(&self) -> Result<Account> {
        butterpollo_win_io::process::user_account()
    }
    fn game_need(&self, exe: &str, folder: bool) -> Result<Need> {
        // The game's folder is usually the user's to change: its files are
        // read as them, never as the host.
        let user = user_copy::user()?;
        let sid = user_copy::sid(&user)?;
        let exe = Path::new(exe);
        let need = elevation::most([
            butterpollo_win_io::nucleus::elevation::game_need(exe, &sid, Some(&user))?,
            match exe.parent().filter(|_| folder) {
                Some(parent) => {
                    butterpollo_win_io::nucleus::elevation::folder_need(parent, Some(&user))?
                }
                None => Need::Nothing,
            },
        ]);
        Ok(need)
    }
    fn reads_direct_input(&self, exe: &str) -> Result<bool> {
        // Read as the user, as game_need reads the game's files.
        butterpollo_win_io::nucleus::elevation::reads_direct_input(
            Path::new(exe),
            Some(&user_copy::user()?),
        )
    }
    fn user_copy(&self, folder: &Path) -> Result<PathBuf> {
        let user = user_copy::user()?;
        let sid = user_copy::sid(&user)?;
        user_copy::ensure(
            &butterpollo_session::paths::data_root(),
            folder,
            &sid,
            &user,
        )
    }
    fn write_own(&self, folder: &Path, copy: Option<&Path>, setup: &Setup) -> Result<Handler> {
        if let Some(pid) = self.running()? {
            anyhow::bail!(butterpollo_win_io::nucleus::session::already_running(pid));
        }
        let own = match copy {
            None => files::write_own(folder, setup)?,
            Some(copy) => user_copy::write_own(folder, copy, setup, Some(&user_copy::user()?))?,
        };
        // Earlier builds added their games to a list Nucleus Co-op never
        // reads; they go from it once. The list is inert, so a failure is
        // only logged.
        match butterpollo_win_io::user_folder::roaming_app_data() {
            Ok(appdata) => {
                if let Err(error) = files::forget_appdata_games(&appdata) {
                    tracing::warn!(
                        error = format!("{error:#}"),
                        "Co-op helper: Rubylight's games left in the AppData list it does not read"
                    );
                }
            }
            Err(error) => tracing::warn!(
                %error,
                "Co-op helper: the AppData list it does not read was not checked for Rubylight's games"
            ),
        }
        Ok(own)
    }
    fn remove_own(&self, folder: &Path, copy: Option<&Path>, own: &Handler) -> Result<()> {
        if let Some(pid) = self.running()? {
            anyhow::bail!(butterpollo_win_io::nucleus::session::already_running(pid));
        }
        files::remove_own(folder, own)?;
        match copy {
            Some(copy) => user_copy::remove_game(copy, &own.guid, Some(&user_copy::user()?)),
            None => Ok(()),
        }
    }
    fn ready(
        &self,
        folder: &Path,
        run: Run,
        own: Option<&Setup>,
        stale: &[&Handler],
    ) -> Result<()> {
        butterpollo_win_io::nucleus::session::ready(folder, run)?;
        if own.is_some() || !stale.is_empty() {
            if let Some(setup) = own {
                files::check_own(folder, setup)?;
            }
            let guids: Vec<&str> = stale.iter().map(|h| h.guid.as_str()).collect();
            files::check_list(folder, own, &guids)?;
        }
        Ok(())
    }
    fn start(
        &self,
        start: &Start,
        policy: Policy,
        warnings: Arc<Warnings>,
    ) -> Result<Box<dyn Instance>> {
        let running = butterpollo_win_io::nucleus::session::start_on_pc(start, policy, warnings)?;
        Ok(Box::new(OnPcInstance(running)))
    }
}

/// A session on this PC.
#[cfg_attr(test, allow(dead_code, reason = "tests never reach the real PC"))]
struct OnPcInstance(Running);
impl Instance for OnPcInstance {
    fn with_session(&self, f: &mut dyn FnMut(&mut coop::Session)) {
        self.0.with_session(f);
    }
    fn end(&self) -> Option<End> {
        self.0.with_session(|s| ended(s).cloned())
    }
    fn capture_target(&self, slot: usize, display: &str) -> Result<String> {
        self.0.capture_target(slot, display)
    }
    fn resize(&self, slot: usize, size: (u32, u32)) -> Result<()> {
        self.0.resize(slot, size)
    }
    fn input(&self, device: &str, event: Input) -> Result<(), Dropped> {
        self.0.input(device, event)
    }
    fn feedback(&self) -> Vec<(usize, PadReport)> {
        self.0.feedback()
    }
    fn audio(&self, slot: usize) -> Result<AudioProcess> {
        self.0.audio(slot)
    }
    fn stop(&self) {
        self.0.stop();
    }
}
