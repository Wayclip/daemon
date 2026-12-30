use std::{collections::HashMap, env, sync::LazyLock};

use strum::IntoEnumIterator;
use strum_macros::{Display, EnumIter};

#[derive(Display, PartialEq, Eq, Hash, EnumIter, Clone, Copy)]
pub enum Vars {
    /// for desktop.rs
    #[strum(to_string = "XDG_CURRENT_DESKTOP")]
    XdgCurrentDesktop,
    // for memory management
    #[strum(to_string = "__EGL_VENDOR_LIBRARY_FILENAMES")]
    VendorLibraryFilenames,
}

pub static VARIABLES: LazyLock<HashMap<Vars, Option<String>>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    Vars::iter().for_each(|v| {
        map.insert(v, env::var(v.to_string()).ok());
    });
    map
});
