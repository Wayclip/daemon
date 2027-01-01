use std::io::IsTerminal;
use std::process::exit;
use std::time::Duration;

use sd_notify::NotifyState;
use tokio::signal::unix::{self, SignalKind};
use tokio::sync::mpsc;
use tokio::time::interval;
use tokio_util::sync::CancellationToken;
use wayclip_core::models::daemon::DaemonStatus;
use wayclip_core::models::daemon::notifications::{NotificationEvent, NotificationManager};
use wayclip_core::models::error::WayclipError;
use wayclip_core::settings::UserSettings;

use crate::common::gst::bus::CoreEvent;
use crate::common::misc::session::CurrentSession;
use crate::linux::engine::DaemonEngine;
use crate::linux::engine::gstreamer::save::{SaveDone, SavePipelineFactory};
use crate::linux::ipc::DaemonIpc;
use crate::linux::ipc::commands::IpcCommand;
use crate::linux::memory::memlog;
use crate::linux::recovery::{Problem, Recovery};
use crate::linux::services::DaemonServices;

const STALL_LIMIT: Duration = Duration::from_secs(10);
const STARTUP_STALL_LIMIT: Duration = Duration::from_secs(2);
const STARTUP_WINDOW: Duration = Duration::from_secs(30);

/// Engine module contains methods and structs which hold the logic for pulling and processing
/// frames themselves
pub mod engine;
/// Env module pulls all the env variables at startup, and holds them in a hashmap to be later
/// pulled.
pub mod env;
/// IPC module stores logic required for inter-process communication. Has types for commands,
/// senders, and more
pub mod ipc;
/// Memory module holds various MiMalloc tricks we do to preserve RAM usage, as well as debug logs
pub mod memory;
/// A recovery module, responsible for scheduling and running recoveries
pub mod recovery;
/// Services modules. 'Additional' modules and integrations into the daemon that are not critical
pub mod services;

/// The DaemonCore will act as the central orchistrator for the whole of daemon
pub struct DaemonCore {
    /// Status will be updated as the process goes through its life cycle
    status: DaemonStatus,
    /// The engine is the main driver in the daemon, handing connections, recording & frame storing
    engine: DaemonEngine,
    /// Services will contain all the additional servies and methods that are run in between
    /// capturing frames, like sending discord status, or detecting game
    services: DaemonServices,
    /// IPC module responsible for communications
    ipc: DaemonIpc,
    /// Current Session stores dat about the current recording session, like the user, clip count &
    /// more
    current_session: CurrentSession,
    /// We have a token to stop the process
    cancel_token: CancellationToken,
    /// We setup a new channel (in addition to the IPC channel -- although consider merging?) to
    /// monitor events and actions needed to take (errors/recovery)
    event_channel: (mpsc::Sender<CoreEvent>, mpsc::Receiver<CoreEvent>),
    /// We also setup another channel to communicate with Saves so that they can run in BG and they
    /// dont block main pipeline
    save_channel: (mpsc::Sender<SaveDone>, mpsc::Receiver<SaveDone>),
    /// Recovery state machine, see recovery.rs
    recovery: Recovery,
}

impl DaemonCore {
    /// Method to initialise a new DaemonCore instance. Does not start it, only acts as a blueprint
    pub fn new() -> Result<Self, WayclipError> {
        // Since the daemon will be standalone, this will be the 'entrypoint', meaning we will have
        // to pull fresh settings, set locale & more
        let user_settings = UserSettings::load()?;
        wayclip_core::set_locale(&user_settings.output.language.to_string());

        let cancel_token = CancellationToken::new();

        let event_channel = mpsc::channel(1);
        let save_channel = mpsc::channel(4);

        Ok(Self {
            status: DaemonStatus::Inactive,
            engine: DaemonEngine::new(user_settings.recording.video.get_max_duration())?,
            services: DaemonServices::new(&user_settings, cancel_token.clone())?,
            ipc: DaemonIpc::new()?,
            current_session: CurrentSession::new(user_settings, None),
            cancel_token,
            event_channel,
            save_channel,
            recovery: Recovery::default(),
        })
    }

    /// After creating our DaemonCore, we can start the whole system, putting it into a running
    /// state, where we will recording, accept IPC calls, and wait for further termination input.
    /// This will be a wrapper arouund setup() so we can change state if something fails inside
    pub async fn start(&mut self) -> Result<(), WayclipError> {
        tokio::spawn(memory::run_trim());
        // Put ourselves into the activating status & send notification to user that daemon is
        // starting
        self.update_status(DaemonStatus::Activating)?;
        // Notification Manager does not need to be held persistently
        NotificationManager::send_event(
            NotificationEvent::DaemonStart,
            &self.current_session.user_settings.notification,
            String::default(),
        )?;

        // We create a cancellation token & attempt to setup our daemon
        if let Err(e) = self.setup().await {
            log::error!("error during setup: {}. shutting down...", e);
            self.stop().await?;
            exit(1);
        }

        self.update_status(DaemonStatus::Active)?;

        memlog::spawn(
            self.engine.ring(),
            self.engine.get_health(),
            self.current_session.user_settings.recording.video.fps.0 as f64,
        );

        // After succesful start, we start our infinite event loop
        self.event_loop(self.cancel_token.clone()).await
    }

    async fn shutdown(&mut self, exit_code: i32) -> ! {
        if let Err(e) = self.stop().await {
            log::error!("error during shutdown: {e}");
        }
        exit(exit_code)
    }

    /// Stop is our new graceful shutdown procedure, which handles properly stopping
    pub async fn stop(&mut self) -> Result<(), WayclipError> {
        // Mark as deactivating
        self.update_status(DaemonStatus::Deactivating)?;

        // stop the recording engine, close session and portal
        let engine_res = self.engine.stop().await;

        // remove the auto-bind
        let services_res = self.services.stop_services().await;

        // For debug in ring buffer
        if std::io::stderr().is_terminal() {
            eprint!("\r\x1b[2K");
        }

        // send notification after done & mark as fully inactive
        NotificationManager::send_event(
            NotificationEvent::DaemonStop,
            &self.current_session.user_settings.notification,
            String::default(),
        )?;
        self.update_status(DaemonStatus::Inactive)?;

        engine_res.and(services_res)
    }

    async fn setup(&mut self) -> Result<(), WayclipError> {
        // Then, attempt to create a new connection so that processes can communicate with us
        self.ipc.connect().await?;

        self.services.start_services(
            &self.current_session.user_settings,
            &self.ipc.command_sender,
            &mut self.current_session.clone(),
        )?;

        self.engine
            .setup(
                &self.current_session.user_settings,
                self.event_channel.0.clone(),
            )
            .await?;

        Ok(())
    }

    /// Even loop will watch for SIGINT, SIGTERM, in addition to handling any IPC messages and
    /// calling update() on services
    async fn event_loop(&mut self, cancel_token: CancellationToken) -> Result<(), WayclipError> {
        let mut tick = interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut sigint = unix::signal(SignalKind::interrupt())?;
        let mut sigterm = unix::signal(SignalKind::terminate())?;

        loop {
            tokio::select! {
                // These 3 will shutdown daemon
                _ = cancel_token.cancelled() => {
                    log::info!("CancellationToken received, stopping...");
                    self.shutdown(0).await;
                },
                _ = sigint.recv() => {
                    log::info!("SIGINT received, stopping...");
                    self.shutdown(0).await;
                }
                _ = sigterm.recv() => {
                    log::info!("SIGTERM received, stopping...");
                    self.shutdown(0).await;
                }

                Some(event) = self.event_channel.1.recv() => {
                    log::error!("pipeline event: {:?}", event);
                    self.recovery.schedule(Problem::from_event(event));
                }

                Some(SaveDone { result, responder }) = self.save_channel.1.recv() => {
                    self.status = DaemonStatus::Active;
                    match &result {
                        Ok(name) => {
                            // TODO: Automatic Uploads
                            self.current_session.new_clip(name.to_owned(), None);
                            self.services.saving(self.current_session.clone()).ok();
                            NotificationManager::send_event(
                                NotificationEvent::SaveSuccess,
                                &self.current_session.user_settings.notification,
                                name.to_owned(),
                            ).ok();
                        }
                        Err(e) => {
                            NotificationManager::send_event(
                                NotificationEvent::SaveError,
                                &self.current_session.user_settings.notification,
                                e.to_string(),
                            ).ok();
                        }
                    }
                    responder.send(result).ok();
                }

                _ = tick.tick() => {
                    if let Err(e) = self.services.update(&mut self.current_session) {
                        log::error!("service update failed: {e}");
                    }
                    if self.status == DaemonStatus::Active {
                        if self.recovery.pending() {
                            self.run_pending_recovery().await;
                        } else if self.engine.get_health().has_failed() {
                            self.recovery.schedule(Problem::Failed);
                        } else if self.engine.is_stalled(self.stall_limit()) {
                            log::warn!("no video frames for {}s", self.stall_limit().as_secs());
                            self.recovery.schedule(Problem::Stalled);
                        }
                    }
                }

                Some(ipc_command) = self.ipc.recieve() => {
                    if let Err(e) = self.handle_ipc_command(ipc_command).await {
                        log::error!("ipc handler failed: {e}");
                    }
                }
            }
        }
    }

    /// Once an IPC message is recieved, we can handle it direcrtly here, so that we can call method
    /// ssuch as stop(), and more
    async fn handle_ipc_command(&mut self, ipc_command: IpcCommand) -> Result<(), WayclipError> {
        match ipc_command {
            IpcCommand::GetStatus { responder } => responder
                .send(self.status.clone())
                .map_err(|_| WayclipError::Validation("Could not send GetStatus OK".into()))?,
            IpcCommand::Shutdown { responder } => {
                let res = self.stop().await;
                if let Err(e) = &res {
                    log::error!("shutdown error: {e}");
                }
                responder.send(res).ok();
                tokio::time::sleep(Duration::from_millis(150)).await;
                exit(0);
            }
            IpcCommand::SaveClip {
                custom_name,
                responder,
            } => {
                if self.status == DaemonStatus::Saving {
                    responder
                        .send(Err(WayclipError::Validation("Already saving".into())))
                        .ok();
                    return Ok(());
                }
                self.update_status(DaemonStatus::Saving)?;
                let session = self.current_session.clone();
                let ring = self.engine.ring();
                let sender = self.save_channel.0.clone();
                tokio::spawn(async move {
                    let result = match tokio::spawn(async move {
                        SavePipelineFactory::save(&session, custom_name, ring).await
                    })
                    .await
                    {
                        Ok(r) => r,
                        Err(e) => Err(WayclipError::Validation(
                            format!("save task failed: {e}").into(),
                        )),
                    };
                    if let Err(mpsc::error::SendError(done)) =
                        sender.send(SaveDone { result, responder }).await
                    {
                        done.responder.send(done.result).ok();
                    }
                });
            }
        }

        Ok(())
    }

    fn stall_limit(&self) -> Duration {
        match self.engine.uptime() {
            // basically on initial startup, we will get a cold node and 99% of time its gonna die
            // -> so recover fast from that.
            // then once we are running, go back to our default stall time
            Some(up) if up < STARTUP_WINDOW => STARTUP_STALL_LIMIT,
            _ => STALL_LIMIT,
        }
    }

    fn update_status(&mut self, status: DaemonStatus) -> Result<(), WayclipError> {
        match status {
            DaemonStatus::Inactive => {
                self.status = DaemonStatus::Inactive;
                sd_notify::notify(&[NotifyState::Stopping])?;
            }
            DaemonStatus::Active => {
                self.status = DaemonStatus::Active;
                sd_notify::notify(&[NotifyState::Ready])?;
            }
            s => self.status = s,
        }

        Ok(())
    }
}
