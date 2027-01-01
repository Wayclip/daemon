use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use wayclip_core::models::error::WayclipError;
use wayclip_core::settings::UserSettings;

use crate::linux::ipc::commands::IpcCommand;
use crate::linux::services::keybinds::controller::ControllerManager;
use crate::linux::services::keybinds::desktop::DesktopManager;

/// This module handles controller input and hotkeys using gilrs crate
pub mod controller;
/// This module handles hotkeys done via a keyboard
pub mod desktop;

const RETRY_DELAY: Duration = Duration::from_secs(3);

/// The manager of all keybinds
/// It holds the current desktop manger for keyboard shortcutsand a controller manager for, well,
/// controllers
pub struct KeybindsService {
    desktop_task: Option<tokio::task::JoinHandle<()>>,
    controller: ControllerManager,
    cancel_token: CancellationToken,
}

impl KeybindsService {
    /// Initialise all the managers and pass on the cancellation token
    pub fn new(cancel_token: CancellationToken) -> Self {
        Self {
            desktop_task: None,
            controller: ControllerManager::new(),
            cancel_token: cancel_token.child_token(),
        }
    }

    /// A global method which will try to setup both keyboard and controller keybinds
    pub fn setup_keybinds(
        &mut self,
        user_settings: &UserSettings,
        command_sender: &mpsc::Sender<IpcCommand>,
    ) -> Result<(), WayclipError> {
        // if controller keybind exists, try to start the controller manager
        // TODO: perhaps consider NOT creating a controller manager at all?
        if let Some(combo) = user_settings.shortcuts.save_clip_controller.clone()
            && let Err(e) = self.controller.start(combo, command_sender.clone())
        {
            log::error!("Controller keybind failed: {e}");
        }

        let trigger = user_settings.shortcuts.save_clip.clone();
        let sender = command_sender.clone();
        let cancel_token = self.cancel_token.clone();
        let handle = Handle::current();
        self.desktop_task = Some(tokio::spawn(async move {
            let mut desktop = loop {
                let trigger = trigger.clone();
                let sender = sender.clone();
                let handle = handle.clone();
                let token = cancel_token.clone();

                let result = tokio::task::spawn_blocking(move || {
                    let mut desktop = DesktopManager::new(trigger, token)?;
                    desktop.create_auto_bind(&sender, handle)?;
                    Ok::<DesktopManager, WayclipError>(desktop)
                })
                .await;

                match result {
                    Ok(Ok(desktop)) => {
                        log::info!(
                            "Desktop keybind registered successfully, {:?}, {}",
                            desktop.desktop,
                            desktop.trigger_combo.build_trigger("+")
                        );
                        break desktop;
                    }
                    Ok(Err(e)) => log::error!("Desktop keybind registration failed: {e}"),
                    Err(e) => log::error!("Desktop keybind registration task failed: {e}"),
                }

                tokio::select! {
                    _ = cancel_token.cancelled() => return,
                    _ = tokio::time::sleep(RETRY_DELAY) => {}
                }
            };
            cancel_token.cancelled().await;
            tokio::task::spawn_blocking(move || desktop.remove_auto_bind())
                .await
                .ok();
        }));

        Ok(())
    }

    /// A method to stop all keybinds. This will unregister any desktop shortcuts and stop the gilrs
    /// thread too.
    pub async fn stop(&mut self) -> Result<(), WayclipError> {
        self.controller.stop();
        self.cancel_token.cancel();
        if let Some(task) = self.desktop_task.take() {
            task.await.ok();
        }
        Ok(())
    }
}
