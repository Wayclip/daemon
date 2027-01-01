use std::collections::HashSet;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use gilrs::{EventType, Gilrs};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use wayclip_core::models::error::WayclipError;
use wayclip_core::models::input::controller::WayclipControllerCombo;

use crate::linux::ipc::commands::IpcCommand;

/// This struct holds the data required to handle controller hotkeys
#[derive(Default)]
pub struct ControllerManager {
    cancel_token: Option<CancellationToken>,
    thread: Option<JoinHandle<()>>,
}

impl ControllerManager {
    /// This method creates an empty controller manager
    pub fn new() -> Self {
        Self::default()
    }

    /// Start the controller manager, creating a thread which polls the controllers input
    pub fn start(
        &mut self,
        trigger_combo: WayclipControllerCombo,
        command_sender: mpsc::Sender<IpcCommand>,
    ) -> Result<(), WayclipError> {
        // stop all previous ones
        self.stop();

        let mut gilrs = Gilrs::new()?;
        let cancel_token = CancellationToken::new();
        let loop_token = cancel_token.clone();
        let handle = Handle::current();

        // create a thread instead
        let thread = thread::Builder::new()
            .name("wayclip-controller-listener".into())
            .spawn(move || {
                let mut held: HashSet<gilrs::Button> = HashSet::new();
                let mut combo_already_triggered = false;

                while !loop_token.is_cancelled() {
                    if let Some(event) =
                    // TODO: move to constant / config?
                        gilrs.next_event_blocking(Some(Duration::from_millis(100)))
                    {
                        match event.event {
                            EventType::ButtonPressed(button, _) => {
                                held.insert(button);

                                if trigger_combo.is_satisfied(&held) && !combo_already_triggered {
                                    log::debug!("Controller combo triggered");
                                    combo_already_triggered = true;

                                    let tx = command_sender.clone();
                                    handle.spawn(async move {
                                        let (sender, receiver) = oneshot::channel();
                                        if let Err(e) = tx
                                            .send(IpcCommand::SaveClip {
                                                custom_name: None,
                                                responder: sender,
                                            })
                                            .await
                                        {
                                            log::error!(
                                                "Could not trigger clip: {e}"
                                            );
                                            return;
                                        }

                                        match receiver.await {
                                            Ok(Ok(clip_name)) => {
                                                log::info!(
                                                    "Clip saved successfully via controller: {clip_name}"
                                                );
                                            }
                                            Ok(Err(e)) => log::error!("Failed to save clip: {e:?}"),
                                            Err(_) => {
                                                log::warn!("Reply channel dropped")
                                            }
                                        }
                                    });
                                }
                            }
                            EventType::ButtonReleased(button, _) => {
                                held.remove(&button);

                                if !trigger_combo.is_satisfied(&held) {
                                    combo_already_triggered = false;
                                }
                            }
                            EventType::Disconnected => {
                                held.clear();
                                combo_already_triggered = false;
                            }
                            _ => {}
                        }
                    }
                }
            })
            .map_err(|e| WayclipError::Error(format!("Failed to spawn controller thread: {e}").into()))?;

        self.cancel_token = Some(cancel_token);
        self.thread = Some(thread);

        Ok(())
    }

    /// safe method to shutdown the listener
    pub fn stop(&mut self) {
        if let Some(token) = self.cancel_token.take() {
            token.cancel();
        }
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

impl Drop for ControllerManager {
    fn drop(&mut self) {
        self.stop();
    }
}
