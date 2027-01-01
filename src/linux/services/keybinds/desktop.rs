use std::process::Command;
use std::str::FromStr;
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use wayclip_core::models::error::WayclipError;
use wayclip_core::models::input::keyboard::WayclipKeyCombo;
use wayclip_global_hotkey::hotkey::HotKey;
use wayclip_global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::linux::env::VARIABLES;
use crate::linux::env::Vars::XdgCurrentDesktop;
use crate::linux::ipc::commands::{IpcCommand, IpcCommandKind};

// TODO: Or perhaps we keep the Unknown so it doesnt fail?
// TODO: Perhaps move this to some different place?
/// An enum which denotes what desktop env/distro user has
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum DesktopEnvironmentType {
    Hyprland,
    Gnome,
    Sway,
    Kde,
}

impl FromStr for DesktopEnvironmentType {
    type Err = WayclipError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.trim() {
            d if d.contains("hyprland") => Self::Hyprland,
            d if d.contains("gnome") => Self::Gnome,
            d if d.contains("sway") => Self::Sway,
            d if d.contains("kde") || d.contains("plasma") => Self::Kde,
            _ => return Err(WayclipError::Validation("Invalid desktop".into())),
        })
    }
}

impl DesktopEnvironmentType {
    fn get_concat(&self) -> &'static str {
        match self {
            Self::Hyprland => " + ",
            _ => "+",
        }
    }

    fn get_call(&self) -> String {
        IpcCommandKind::SaveClip.get_dbus_call(self)
    }

    /// If the dkesotp environment is either hyprland or sway, then this will create a Command which
    /// will bind the appropriate hotkey with correct concatenation symbol directly to the dbus call
    /// to save a clip. for other distros, this will return None
    pub fn bind_command(&self, combo: &WayclipKeyCombo) -> Option<Command> {
        let trigger = combo.build_trigger(self.get_concat());
        let call = self.get_call();

        match self {
            Self::Hyprland => {
                let mut cmd = Command::new("hyprctl");
                cmd.args([
                    "eval",
                    &format!("hl.bind(\"{}\", hl.dsp.exec_cmd(\"{}\"))", trigger, call),
                ]);
                Some(cmd)
            }
            Self::Sway => {
                let mut cmd = Command::new("swaymsg");
                cmd.args(["bindsym", &trigger, "exec", &call]);
                Some(cmd)
            }
            _ => None,
        }
    }

    /// Similar to bind, but this will remove that keybind using similar methods
    pub fn unbind_command(&self, combo: &WayclipKeyCombo) -> Option<Command> {
        let trigger = combo.build_trigger(self.get_concat());
        match self {
            Self::Hyprland => {
                let mut cmd = Command::new("hyprctl");
                cmd.args(["eval", &format!("hl.unbind(\"{}\")", trigger)]);
                Some(cmd)
            }
            DesktopEnvironmentType::Sway => {
                let mut cmd = Command::new("swaymsg");
                cmd.args(["unbindsym", &trigger]);
                Some(cmd)
            }
            _ => None,
        }
    }

    /// Uses the extracted variables to dissect the string and determine what type of
    /// DesktopEnvironmentType it is
    pub fn from_env() -> Result<Self, WayclipError> {
        // this err is needed here in a complicated way to pass down the erro from `from_str` and
        // outwards
        let mut err = None;
        VARIABLES
            .get(&XdgCurrentDesktop)
            .and_then(Option::as_deref)
            .unwrap_or_default()
            .to_lowercase()
            .split(':')
            .find_map(|d| Self::from_str(d).map_err(|e| err = Some(e)).ok())
            .ok_or_else(|| err.unwrap())
    }
}

/// Desktop manager does quite a few jobs including the detection and holding of desktop type,
/// registering a hotkey and more
pub struct DesktopManager {
    /// Desktop holds the environment type, exposed to log it in parent module
    pub desktop: DesktopEnvironmentType,
    /// Holds the combo to trigger the save action, exposed to log it in parent module
    pub trigger_combo: WayclipKeyCombo,
    cancel_token: CancellationToken,
    active_hotkey: Option<ActiveHotkey>,
}

struct ActiveHotkey {
    manager: GlobalHotKeyManager,
    hotkey: HotKey,
    cancel_token: CancellationToken,
    thread: Option<JoinHandle<()>>,
}

impl Drop for ActiveHotkey {
    fn drop(&mut self) {
        self.cancel_token.cancel();
        self.manager.unregister(self.hotkey).ok();
        if let Some(t) = self.thread.take() {
            t.join().ok();
        }
    }
}

impl DesktopManager {
    /// Initialises a new DesktopManager
    pub fn new(
        trigger_combo: WayclipKeyCombo,
        cancel_token: CancellationToken,
    ) -> Result<Self, WayclipError> {
        Ok(Self {
            desktop: DesktopEnvironmentType::from_env()?,
            trigger_combo,
            cancel_token,
            active_hotkey: None,
        })
    }

    fn run_command(mut cmd: Command) -> Result<(), WayclipError> {
        let program = cmd.get_program().to_string_lossy().into_owned();
        let output = cmd.output().map_err(|e| {
            WayclipError::Error(format!("Failed to execute '{program}': {e}").into())
        })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);

            let err_msg = match (stderr.trim(), stdout.trim()) {
                (err, _) if !err.is_empty() => err.to_string(),
                (_, out) if !out.is_empty() => out.to_string(),
                _ => format!("process failed with {}", output.status),
            };
            return Err(WayclipError::Error(
                format!("Command '{program}' failed: {err_msg}").into(),
            ));
        }

        Ok(())
    }

    // --- Global Hotkeys which use the library ---
    fn create_global_hotkey(
        &mut self,
        command_sender: &mpsc::Sender<IpcCommand>,
        handle: Handle,
    ) -> Result<(), WayclipError> {
        self.active_hotkey = None;

        let manager = GlobalHotKeyManager::new()?;
        let hotkey = HotKey::new(
            Some(self.trigger_combo.key_modifiers.clone().into()),
            self.trigger_combo.key_code.clone().into(),
        );

        manager
            .register(hotkey)
            .map_err(|e| WayclipError::Error(format!("Failed to register hotkey: {e:?}").into()))?;

        let cancel_token = self.cancel_token.child_token();
        let thread_token = cancel_token.clone();
        let command_sender = command_sender.clone();
        let hotkey_id = hotkey.id();

        let thread = std::thread::Builder::new()
            .name("wayclip-hotkey-listener".into())
            .spawn(move || {
                let timeout = Duration::from_millis(1000);
                while !thread_token.is_cancelled() {
                    let Ok(event) = GlobalHotKeyEvent::receiver().recv_timeout(timeout) else {
                        continue;
                    };

                    if event.id() != hotkey_id || event.state() != HotKeyState::Released {
                        continue;
                    }

                    let tx = command_sender.clone();
                    handle.spawn(async move {
                        let (sender, receiver) = oneshot::channel();
                        if tx
                            .send(IpcCommand::SaveClip {
                                custom_name: None,
                                responder: sender,
                            })
                            .await
                            .is_err()
                        {
                            log::warn!("Could not trigger clip via hotkey");
                            return;
                        }
                        match receiver.await {
                            Ok(Ok(name)) => log::info!("Clip saved successfully: {name}"),
                            Ok(Err(e)) => log::error!("Failed to save clip: {e:?}"),
                            Err(_) => log::warn!("Dropped reply channel"),
                        }
                    });
                }
            })?;

        self.active_hotkey = Some(ActiveHotkey {
            manager,
            hotkey,
            cancel_token,
            thread: Some(thread),
        });

        Ok(())
    }

    fn remove_global_hotkey(&mut self) -> Result<(), WayclipError> {
        // dropping the hotkey will manage channel and thread removal automatically
        self.active_hotkey = None;
        Ok(())
    }

    // --- The public methods which will use correct way to create the bind ---

    /// Method which automatically detects and creates the hotkey dependant on the distro
    pub fn create_auto_bind(
        &mut self,
        command_sender: &mpsc::Sender<IpcCommand>,
        handle: Handle,
    ) -> Result<(), WayclipError> {
        match self.desktop.bind_command(&self.trigger_combo) {
            Some(c) => Self::run_command(c),
            // TODO: But global might not work for all envs?
            None => self.create_global_hotkey(command_sender, handle),
        }
    }

    /// Method which automatically detects and unbinds the hotkey dependant on distro
    pub fn remove_auto_bind(&mut self) -> Result<(), WayclipError> {
        match self.desktop.unbind_command(&self.trigger_combo) {
            Some(c) => Self::run_command(c),
            // TODO: But global might not work for all envs?
            None => self.remove_global_hotkey(),
        }
    }
}
