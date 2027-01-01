use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::Utc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use wayclip_core::models::clips::games::GameRegistry;
use wayclip_core::models::error::WayclipError;
use wayclip_core::settings::UserSettings;

use crate::common::misc::discord::{DiscordPresenceManager, DiscordPresenceState};
use crate::common::misc::session::CurrentSession;
use crate::linux::ipc::commands::IpcCommand;
use crate::linux::services::discovery::Discovery;
use crate::linux::services::keybinds::KeybindsService;
use crate::linux::services::tray::TrayManager;

/// Discovery module responsible for detecting (discovering) current active game using steam and
/// proc
pub mod discovery;
/// Keybinds module manages hotkey mappings for keyboard and controller, which allows to bind
/// 'SaveClip' calls
pub mod keybinds;
/// Tray module responsible for intialising and updating system tray. P.S. May not work on all
/// machines
pub mod tray;

// TODO: Perhaps in future, we might have to also update other things on run-time. Then i will make a new
// module, for now keep it all here.
static UPDATER_STARTED: AtomicBool = AtomicBool::new(false);

/// The main structu which holds and regulary updates all the servies
pub struct DaemonServices {
    /// Discovery module itself, may be None since toggleable in settings.
    pub discovery: Option<Discovery>,
    discord: Option<(DiscordPresenceManager, Instant)>,
    keybinds: KeybindsService,
    tray: Option<TrayManager>,
}

impl DaemonServices {
    /// Initialises the services in accordance to user settings
    /// The modules themselves should *theoretically* not care about settings, so we check here if
    /// enabled or not.
    pub fn new(
        user_settings: &UserSettings,
        cancel_token: CancellationToken,
    ) -> Result<Self, WayclipError> {
        let discovery = match user_settings.game_discovery.enabled {
            true => Some(Discovery::new(Duration::from_secs(
                user_settings.game_discovery.poll_interval_s.max(1),
            ))),
            false => None,
        };

        let discord = match user_settings.game_discovery.discord_rich_presence.enabled {
            true => {
                let state = if let Some(custom) = user_settings
                    .game_discovery
                    .discord_rich_presence
                    .custom
                    .clone()
                {
                    DiscordPresenceState::Custom(custom.into())
                } else {
                    DiscordPresenceState::Default
                };

                Some((
                    DiscordPresenceManager::new(state),
                    Instant::now() - Duration::from_secs(60),
                ))
            }
            false => None,
        };

        let tray = match user_settings.tray.enabled {
            true => Some(TrayManager::new(
                user_settings.tray.clone(),
                cancel_token.clone(),
            )),
            false => None,
        };

        // keybinds has slightly more complex logic, so we dont check anything here
        let keybinds = KeybindsService::new(cancel_token);

        Ok(Self {
            discord,
            discovery,
            tray,
            keybinds,
        })
    }

    /// This method is called on a periodic basis to update all the services, e.g. poll game, change
    /// discord status and so on
    pub fn update(&mut self, current_session: &mut CurrentSession) -> Result<(), WayclipError> {
        let mut refresh = false;

        if let Some(ref mut disc) = self.discovery
            && let Some(new_game) = disc.poll_changed()
        {
            log::info!("Game changed to: {:?}", new_game.as_ref().map(|g| &g.name));
            // TODO: Consider this redundant method?
            current_session.tick(new_game, None);
            refresh = true;
        }

        let is_recently_saved = current_session
            .last_clip
            .as_ref()
            .is_some_and(|l| Utc::now().signed_duration_since(l.timestamp).num_seconds() < 15);

        let now = Instant::now();

        if self.discord.as_ref().map_or(false, |d| {
            // basically if we last updated discord more than 30 seconds, we do it again anyway
            // this basically allows us to make sure that if discord is enabled in options, but was
            // not present at launch, we can still detect it afterwards. also this allows us to
            // clear stale 'saving' states
            // TODO: Move the 30 seconds to settings/constant?
            now.duration_since(d.1) >= Duration::from_secs(30)
        }) {
            refresh = true
        };

        if refresh && let Some(ref mut d) = self.discord {
            match is_recently_saved {
                true => d.0.set_saving(current_session.clone()),
                false => d.0.set_recording(current_session.clone()),
            }
            // update when we last checked/updated discord
            d.1 = now;
        }

        Ok(())
    }

    /// Method provididng instant feedback when a save was made
    pub fn saving(&mut self, current_session: CurrentSession) -> Result<(), WayclipError> {
        if let Some(ref mut d) = self.discord {
            d.0.set_saving(current_session);
            d.1 = Instant::now();
        }
        Ok(())
    }

    /// Once all services are intialised, they have to be started individually
    pub fn start_services(
        &mut self,
        user_settings: &UserSettings,
        command_sender: &mpsc::Sender<IpcCommand>,
        current_session: &mut CurrentSession,
    ) -> Result<(), WayclipError> {
        // every 12h (not that user will for sure spend 12h)
        if !UPDATER_STARTED.swap(true, Ordering::Relaxed) {
            GameRegistry::spawn_periodic_updater(Duration::from_secs(12 * 60 * 60));
        }
        if let Some(ref mut t) = self.tray {
            t.start(command_sender);
        }
        if let Err(e) = self.keybinds.setup_keybinds(user_settings, command_sender) {
            // as to not error, and let other processes also do things, we just log the error
            log::error!("Keybinds error: {e:?}");
        }
        // active it once, so even if no game is playing, discord status shows up
        if let Some(ref d) = self.discord {
            d.0.set_recording(current_session.clone());
        }
        Ok(())
    }

    /// Some methods also need graceful shutdown, to cleanup after themselves
    pub async fn stop_services(&mut self) -> Result<(), WayclipError> {
        if let Some(ref mut t) = self.tray {
            t.stop().await;
        }
        self.keybinds.stop().await
    }
}
