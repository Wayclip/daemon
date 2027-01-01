use std::collections::HashMap;
use std::env;
use std::sync::LazyLock;

use strum::IntoEnumIterator;
use strum_macros::{Display, EnumIter};

/// This enum holds all the variables that are used internally by the daemon (not by its libs)
#[derive(Display, PartialEq, Eq, Hash, EnumIter, Clone, Copy)]
#[allow(missing_docs)]
pub enum Vars {
    // for desktop.rs
    #[strum(to_string = "XDG_CURRENT_DESKTOP")]
    XdgCurrentDesktop,
    // for memory management
    #[strum(to_string = "__EGL_VENDOR_LIBRARY_FILENAMES")]
    VendorLibraryFilenames,
    // just so we can serialize later
    #[strum(to_string = "GLOBAL_HOTKEY_APP_ID")]
    GlobalHotkeyAppId,
    #[strum(to_string = "GST_GL_PLATFORM")]
    GstGlPlatform,
    #[strum(to_string = "GST_GL_WINDOW")]
    GstGlWindow,
}

/// A LazyLock which will pull the variables and make them accessible for all modules
pub static VARIABLES: LazyLock<HashMap<Vars, Option<String>>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    Vars::iter().for_each(|v| {
        map.insert(v, env::var(v.to_string()).ok());
    });
    map
});
