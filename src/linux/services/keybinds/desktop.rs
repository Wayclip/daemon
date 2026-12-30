use crate::linux::ipc::commands::{IpcCommand, IpcCommandKind};
use crate::linux::session::env::{VARIABLES, Vars};
use std::str::FromStr;
use std::thread::JoinHandle;
use std::{process::Command, time::Duration};
use tokio::{runtime::Handle, sync::mpsc, sync::oneshot};
use tokio_util::sync::CancellationToken;
use wayclip_core::models::error::WayclipError;
use wayclip_core::models::input::keyboard::WayclipKeyCombo;
use wayclip_global_hotkey::GlobalHotKeyEvent;
use wayclip_global_hotkey::HotKeyState;
use wayclip_global_hotkey::{GlobalHotKeyManager, hotkey::HotKey};

// TODO: Or perhaps we keep the Unknown so it doesnt fail?
// TODO: Perhaps move this to some different place?
#[derive(Clone, Debug, PartialEq, Eq)]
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
    pub fn get_concat(&self) -> &'static str {
        match self {
            Self::Hyprland => " + ",
            _ => "+",
        }
    }

    pub fn get_call(&self) -> String {
        IpcCommandKind::SaveClip.get_dbus_call(self)
    }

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

    pub fn from_env() -> Result<Self, WayclipError> {
        // this err is needed here in a complicated way to pass down the erro from `from_str` and
        // outwards
        let mut err = None;
        VARIABLES
            .get(&Vars::XdgCurrentDesktop)
            .and_then(Option::as_deref)
            .unwrap_or_default()
            .to_lowercase()
            .split(':')
            .find_map(|d| Self::from_str(d).map_err(|e| err = Some(e)).ok())
            .ok_or_else(|| err.unwrap())
    }
}

pub struct DesktopManager {
    pub desktop: DesktopEnvironmentType,
    pub trigger_combo: WayclipKeyCombo,
    hotkey_manager: Option<GlobalHotKeyManager>,
    registered_hotkey: Option<HotKey>,
    listener: Option<JoinHandle<()>>,
    cancel_token: CancellationToken,
    listener_token: Option<CancellationToken>,
}

impl DesktopManager {
    pub fn new(
        trigger_combo: WayclipKeyCombo,
        cancel_token: CancellationToken,
    ) -> Result<Self, WayclipError> {
        Ok(Self {
            desktop: DesktopEnvironmentType::from_env()?,
            trigger_combo,
            hotkey_manager: None,
            registered_hotkey: None,
            listener: None,
            cancel_token,
            listener_token: None,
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
        // safety cleanup old ones
        self.remove_global_hotkey()?;

        let manager = GlobalHotKeyManager::new()?;
        let hotkey = HotKey::new(
            Some(self.trigger_combo.key_modifiers.clone().into()),
            self.trigger_combo.key_code.clone().into(),
        );

        manager
            .register(hotkey)
            .map_err(|e| WayclipError::Error(format!("Failed to register hotkey: {e:?}").into()))?;

        // basically the two tokens are linked(ish)
        let cancel_token = self.cancel_token.child_token();
        self.listener_token = Some(cancel_token.clone());

        self.hotkey_manager = Some(manager);
        self.registered_hotkey = Some(hotkey);

        let command_sender = command_sender.clone();
        let hotkey_id = hotkey.id();

        let listener = std::thread::Builder::new()
            .name("wayclip-hotkey-listener".into())
            .spawn(move || {
                let timeout = Duration::from_millis(1000);

                while !cancel_token.is_cancelled() {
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

        log::debug!("Registered a shortcut");
        self.listener = Some(listener);

        Ok(())
    }

    fn remove_global_hotkey(&mut self) -> Result<(), WayclipError> {
        if let (Some(manager), Some(hotkey)) =
            (self.hotkey_manager.take(), self.registered_hotkey.take())
            && let Err(e) = manager.unregister(hotkey)
        {
            log::error!("Failed to unregister hotkey: {e:?}");
        }

        if let Some(token) = self.listener_token.take() {
            token.cancel();
        }

        if let Some(listener) = self.listener.take() {
            listener.join().ok();
        }

        Ok(())
    }

    // --- The public methods which will use correct way to create the bind ---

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

    pub fn remove_auto_bind(&mut self) -> Result<(), WayclipError> {
        match self.desktop.unbind_command(&self.trigger_combo) {
            Some(c) => Self::run_command(c),
            // TODO: But global might not work for all envs?
            None => self.remove_global_hotkey(),
        }
    }
}
