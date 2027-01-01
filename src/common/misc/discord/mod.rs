use std::sync::mpsc;

use discord_rich_presence::activity::{Activity, ActivityType, Assets, Button, Timestamps};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};

use crate::common::misc::discord::custom::CustomDiscordPresenceManager;
use crate::common::misc::session::{CurrentSession, LastClipInfo, UserSessionInfo};

pub mod custom;

const WAYCLIP_DISCORD_CLIENT_ID: &str = "1416659610416316466";

#[derive(Clone, Debug)]
enum PresenceCommand {
    RecordingEvent { current_session: CurrentSession },
    SavingEvent { current_session: CurrentSession },
}

#[derive(Clone)]
pub enum DiscordPresenceState {
    Custom(CustomDiscordPresenceManager),
    Default,
}

///  States:
///  (default)
///  1. Recording
///  2. Just saved clip
///
///  (custom)
///  3. Custom
///
///  Recording:
///  - Show how long
///  - Have counter & increment on save
///  - If logged in: Link user profile
///  - Button: Get Wayclip (promo button that user can disable)
///
///  Just saved a clip:
///  - Show length
///  - Get timestamp & display for ~3 min
///  - If uploaded: Link clip URL
///
///  Custom:
///  - State
///  - Details (with parsing)
///  - ActivityType
pub struct DiscordPresenceManager {
    tx: mpsc::Sender<PresenceCommand>,
}

impl DiscordPresenceManager {
    fn set_activity(
        client: &mut Option<DiscordIpcClient>,
        activity: Activity,
        logged_disconnected: &mut bool,
    ) {
        if client.is_none() {
            let mut c = DiscordIpcClient::new(WAYCLIP_DISCORD_CLIENT_ID);
            match c.connect() {
                Ok(()) => {
                    log::info!("Connected to Discord IPC");
                    *client = Some(c);
                    *logged_disconnected = false;
                }
                Err(e) => {
                    if !*logged_disconnected {
                        log::warn!(
                            "Discord client not active: {e}. Background listener waiting for Discord..."
                        );
                        *logged_disconnected = true;
                    }
                    return;
                }
            }
        }

        let set_activity_failed = if let Some(discord) = client.as_mut() {
            discord.set_activity(activity).is_err()
        } else {
            true
        };

        if set_activity_failed {
            log::warn!("Failed to set Discord activity");
            *client = None;
            *logged_disconnected = false;
        }
    }

    fn get_saved_buttons(
        last_clip_info: Option<LastClipInfo>,
        promo_enabled: bool,
    ) -> Vec<Button<'static>> {
        let mut buttons = Vec::new();

        if let Some(clip_info) = last_clip_info
            && let Some(url) = clip_info.url
        {
            buttons.push(Button::new(clip_info.name, url.to_string()));
        }

        if promo_enabled && buttons.len() < 2 {
            // TODO: Fix hardcoded URL
            buttons.push(Button::new("Get Wayclip", "https://wayclip.com"));
        }

        buttons
    }

    fn get_recording_buttons(
        user_session_info: Option<UserSessionInfo>,
        promo_enabled: bool,
    ) -> Vec<Button<'static>> {
        let mut buttons = Vec::new();

        if promo_enabled {
            buttons.push(
                // TODO: Fix hardcoded URL
                Button::new("Get Wayclip", "https://wayclip.com"),
            );
        }

        if let Some(user_session) = user_session_info {
            buttons.push(Button::new(
                format!("{}'s profile", user_session.username),
                user_session.url.to_string(),
            ));
        }

        buttons
    }

    pub fn new(state: DiscordPresenceState) -> Self {
        let (tx, rx) = mpsc::channel::<PresenceCommand>();

        let state_clone = state.clone();
        std::thread::Builder::new()
            .name("discord-presence".into())
            .spawn(move || {
                let mut client: Option<DiscordIpcClient> = None;
                let mut logged_disconnected = false;
                for command in rx {
                    let activity = match command {
                        PresenceCommand::RecordingEvent { current_session } => match state_clone {
                            DiscordPresenceState::Default => {
                                let mut activity = Activity::new().state("Recording Desktop");

                                if let Some(g) = current_session.game.clone() {
                                    let mut assets = Assets::new();
                                    if let Some(icon) = g.icon_url() {
                                        assets = assets
                                            .large_image(icon)
                                            .small_image("wayclip-logo")
                                            .large_text(g.name.clone())
                                            .small_text("Clipping with Wayclip")
                                    }
                                    activity = activity
                                        .assets(assets)
                                        .name(g.name)
                                        .state("Clipping with Wayclip");
                                }

                                activity = activity
                                    .activity_type(ActivityType::Playing)
                                    .buttons(Self::get_recording_buttons(
                                        current_session.user_session,
                                        current_session
                                            .user_settings
                                            .game_discovery
                                            .discord_rich_presence
                                            .enable_promo,
                                    ))
                                    .timestamps(
                                        Timestamps::new()
                                            .start(current_session.started_at.timestamp()),
                                    );
                                activity
                            }
                            DiscordPresenceState::Custom(ref custom_config) => {
                                custom_config.get_activity(&current_session)
                            }
                        },
                        // TODO: Make this in future have a link to the clip itself?
                        PresenceCommand::SavingEvent { current_session } => match state_clone {
                            DiscordPresenceState::Default => {
                                let mut activity = Activity::new()
                                    .state("Saved clip")
                                    .details("Just saved a new clip using Wayclip!");

                                if let Some(g) = current_session.game.clone() {
                                    let mut assets = Assets::new();
                                    if let Some(icon) = g.icon_url() {
                                        assets = assets
                                            .large_image(icon)
                                            .small_image("wayclip-logo")
                                            .large_text(g.name.clone())
                                            .small_text("Saved with Wayclip");
                                    }
                                    activity = activity
                                        .assets(assets)
                                        .name(g.name.clone())
                                        .state("Saved clip")
                                        .details(format!("Just saved a clip from {}!", g.name));
                                }

                                activity.activity_type(ActivityType::Playing).buttons(
                                    Self::get_saved_buttons(
                                        current_session.last_clip,
                                        current_session
                                            .user_settings
                                            .game_discovery
                                            .discord_rich_presence
                                            .enable_promo,
                                    ),
                                )
                            }
                            DiscordPresenceState::Custom(ref custom_config) => {
                                custom_config.get_activity(&current_session)
                            }
                        },
                    };
                    Self::set_activity(&mut client, activity, &mut logged_disconnected);
                }

                if let Some(mut c) = client.take() {
                    c.close().ok();
                }
            })
            .expect("spawn discord thread");

        Self { tx }
    }

    pub fn set_recording(&self, current_session: CurrentSession) {
        self.tx
            .send(PresenceCommand::RecordingEvent { current_session })
            .ok();
    }

    pub fn set_saving(&self, current_session: CurrentSession) {
        self.tx
            .send(PresenceCommand::SavingEvent { current_session })
            .ok();
    }
}
