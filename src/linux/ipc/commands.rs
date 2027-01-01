use strum_macros::EnumDiscriminants;
use tokio::sync::oneshot;
use wayclip_core::models::daemon::{
    DEFAULT_DBUS_INTERFACE as IFACE, DEFAULT_DBUS_SERVICE as SVC, DEFAULT_INTERFACE_PATH as PATH,
};
use wayclip_core::models::error::WayclipError;

use crate::linux::DaemonStatus;
use crate::linux::services::keybinds::desktop::DesktopEnvironmentType;

/// Instead of holding a direct reference of the Daemon, we will just manage IpcCommand
/// Additionally, we use Discriminants from strum to extract the command 'kind' itself, which allows
/// us to put use it elsewhere without arguments.
#[derive(EnumDiscriminants)]
#[strum_discriminants(name(IpcCommandKind))]
#[strum_discriminants(derive(Hash, strum_macros::Display))]
#[strum_discriminants(allow(missing_docs))]
#[allow(missing_docs)]
pub enum IpcCommand {
    GetStatus {
        responder: oneshot::Sender<DaemonStatus>,
    },
    SaveClip {
        custom_name: Option<String>,
        responder: oneshot::Sender<Result<String, WayclipError>>,
    },
    Shutdown {
        responder: oneshot::Sender<Result<(), WayclipError>>,
    },
}

impl IpcCommandKind {
    /// Gives back the required dbus call for the IpcCommandKind, requiring a desktop env
    pub fn get_dbus_call(&self, desktop: &DesktopEnvironmentType) -> String {
        match desktop {
            DesktopEnvironmentType::Kde | DesktopEnvironmentType::Gnome => format!(
                "gdbus call --session --dest {} --object-path {} --method {}.{}",
                SVC, PATH, IFACE, self
            ),
            _ => format!("busctl --user call {} {} {} {}", SVC, PATH, IFACE, self),
        }
    }
}
