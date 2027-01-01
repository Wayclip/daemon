mod driver_pages;
/// This module provides the methods and structs required for debug logs of memory and more
pub mod memlog;

use std::fs;
use std::time::Duration;

use wayclip_core::settings::UserSettings;
use wayclip_core::settings::recording::CodecType;

use crate::linux::env::{VARIABLES, Vars};

const TRIM_INTERVAL: Duration = Duration::from_secs(30);
const PR_SET_THP_DISABLE: i32 = 41;
const EGL_VENDOR_DIRS: [&str; 2] = ["/usr/share/glvnd/egl_vendor.d", "/etc/glvnd/egl_vendor.d"];

const MI_OPTION_PURGE_DELAY: libmimalloc_sys::mi_option_t = 15;
const MI_OPTION_ARENA_PURGE_MULT: libmimalloc_sys::mi_option_t = 24;

/// Initialises MiMalloc options and weird things
pub fn init() {
    unsafe {
        libc::prctl(PR_SET_THP_DISABLE, 1, 0, 0, 0);
        libmimalloc_sys::mi_option_set(MI_OPTION_PURGE_DELAY, 0);
        libmimalloc_sys::mi_option_set(MI_OPTION_ARENA_PURGE_MULT, 1);
    }

    if !allocator_is_mimalloc() {
        log::warn!(
            "MiMalloc is linked but is NOT the global allocator. Memory trimming cannot return MiMalloc memory back the OS"
        );
    }

    restrict_egl_vendors_for_nvidia();
}

fn allocator_is_mimalloc() -> bool {
    let probe = Vec::<u8>::with_capacity(64);
    unsafe { libmimalloc_sys::mi_any_heap_contains(probe.as_ptr().cast()) }
}

fn restrict_egl_vendors_for_nvidia() {
    let Ok(settings) = UserSettings::load() else {
        return;
    };
    if settings.recording.video.codec.get_backend() != &CodecType::NVIDIA {
        return;
    }
    if VARIABLES
        .get(&Vars::VendorLibraryFilenames)
        .is_some_and(|v| v.is_some())
    {
        return;
    }

    let vendor = EGL_VENDOR_DIRS
        .iter()
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flat_map(|entries| entries.flatten())
        .map(|entry| entry.path())
        .find(|path| {
            let is_json = path.extension().is_some_and(|ext| ext == "json");
            let is_nvidia = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains("nvidia"));
            is_json && is_nvidia
        });

    let Some(path) = vendor else {
        return;
    };

    unsafe {
        std::env::set_var(Vars::VendorLibraryFilenames.to_string(), path);
    }
}

/// Releases unused heap memory back to the OS
pub fn trim() {
    unsafe {
        libmimalloc_sys::mi_collect(true);
        libc::malloc_trim(0);
    }
}

/// Periodically trims memory in a background loop
pub async fn run_trim() {
    trim_in_background(false).await;
    loop {
        tokio::time::sleep(TRIM_INTERVAL).await;
        trim_in_background(true).await;
    }
}

/// Offloads memory and driver-page trimming to a blocking thread.
async fn trim_in_background(with_driver_pages: bool) {
    if let Err(e) = tokio::task::spawn_blocking(move || {
        if with_driver_pages {
            driver_pages::trim();
        }
        trim();
    })
    .await
    {
        log::warn!("memory trim task failed: {e}");
    }
}
