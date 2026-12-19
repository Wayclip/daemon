use crate::{
    common::gst::guard::CaptureHealth,
    common::video::ring::RingBuffer,
    linux::memory::{
        memlog::{Counters, Sample},
        nvidia::Nvidia,
    },
};
use parking_lot::Mutex;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use wayclip_core::{
    models::error::WayclipError,
    settings::{UserSettings, recording::CodecType},
};

pub mod allocator_env;
pub mod memlog;
pub mod nvidia;

const M_LOG_INTERVAL: Duration = Duration::from_secs(60);
const PR_SET_THP_DISABLE: i32 = 41;

unsafe extern "C" {
    fn mi_check_owned(p: *const std::ffi::c_void) -> bool;
}

pub fn allocator_is_mimalloc() -> bool {
    let probe: Vec<u8> = Vec::with_capacity(64);
    unsafe { mi_check_owned(probe.as_ptr() as *const std::ffi::c_void) }
}

pub struct MemoryManager;

impl MemoryManager {
    pub fn tune_allocator() {
        unsafe {
            libc::prctl(PR_SET_THP_DISABLE, 1, 0, 0, 0);
        }
        allocator_env::AllocatorEnv::ensure();
        if !allocator_is_mimalloc() {
            log::error!(
                "mimalloc is linked but is NOT the global allocator. MemoryManager::trim is a no-op and trimmed memory will never be returned to the OS"
            );
        }
    }

    /// When the NVIDIA backend is selected, restrict the EGL dispatcher to the
    /// NVIDIA vendor library. GLVND otherwise loads every vendor in
    /// `/usr/share/glvnd/egl_vendor.d`, pulling in Mesa's gallium/LLVM stack
    /// (~100 MB RSS on this system) even though it is never used.
    pub fn restrict_egl_vendors_for_nvidia() {
        let Ok(settings) = UserSettings::load() else {
            return;
        };
        if !matches!(
            settings.recording.video.codec.get_backend(),
            CodecType::NVIDIA
        ) {
            return;
        }
        if std::env::var_os("__EGL_VENDOR_LIBRARY_FILENAMES").is_some() {
            return;
        }

        let mut vendor = None;
        for dir in ["/usr/share/glvnd/egl_vendor.d", "/etc/glvnd/egl_vendor.d"] {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let is_nvidia = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.contains("nvidia"));
                let is_json = path.extension().is_some_and(|ext| ext == "json");
                if is_nvidia && is_json {
                    vendor = Some(path);
                    break;
                }
            }
            if vendor.is_some() {
                break;
            }
        }

        if let Some(path) = vendor {
            unsafe {
                std::env::set_var("__EGL_VENDOR_LIBRARY_FILENAMES", path);
            }
        }
    }

    pub fn trim() {
        unsafe {
            libmimalloc_sys::mi_collect(true);
        }
    }

    /// Release resident pages of NVIDIA's shader/JIT compiler libraries. They
    /// are used while the GL pipeline is brought up and otherwise stay mapped
    /// as tens of megabytes of cold code. Only read-only executable mappings
    /// are dropped; if a page is needed again it faults back in from the file.
    fn trim_driver_code_pages() {
        let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else {
            return;
        };
        for line in maps.lines() {
            let mut fields = line.split_whitespace();
            let (Some(range), Some(perms)) = (fields.next(), fields.next()) else {
                continue;
            };
            let Some(path) = fields.nth(3) else {
                continue;
            };
            if !perms.starts_with("r-x")
                || !(path.contains("libnvidia-gpucomp.so") || path.contains("libnvrtc.so"))
            {
                continue;
            }
            let Some((start, end)) = range.split_once('-') else {
                continue;
            };
            let (Ok(start), Ok(end)) = (
                u64::from_str_radix(start, 16),
                u64::from_str_radix(end, 16),
            ) else {
                continue;
            };
            if end > start {
                unsafe {
                    libc::madvise(
                        start as *mut libc::c_void,
                        (end - start) as usize,
                        libc::MADV_DONTNEED,
                    );
                }
            }
        }
    }

    pub async fn run_trim() {
        let mut t = tokio::time::interval(Duration::from_secs(30));
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut first_tick = true;
        loop {
            t.tick().await;
            let release_driver_code = !first_tick;
            first_tick = false;
            if let Err(e) = tokio::task::spawn_blocking(move || {
                if release_driver_code {
                    Self::trim_driver_code_pages();
                }
                Self::trim();
            })
            .await
            {
                log::warn!("memory trim task failed: {e}");
            }
        }
    }

    pub fn memlog_enabled() -> bool {
        log::log_enabled!(log::Level::Debug)
    }

    pub async fn run_memlog(
        started: Instant,
        ring: Arc<Mutex<RingBuffer>>,
        health: Arc<CaptureHealth>,
        target_fps: f64,
    ) {
        if !Self::memlog_enabled() {
            return;
        }

        let mut ticker = tokio::time::interval(M_LOG_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut prev = Counters::default();
        let mut low_streak: u32 = 0;

        loop {
            ticker.tick().await;
            let sample = Sample::capture(
                started,
                &ring,
                &mut prev,
                target_fps,
                health.total_dropped(),
            );
            log::debug!("{}", sample);

            if sample.video_flowing {
                low_streak = 0;
            } else {
                low_streak += 1;
                if low_streak == 2 {
                    log::warn!(
                        "capture chain has been under target for 2 intervals: {:.2} fps, target {:.0}, ring holds {} frames, {} buffers dropped total",
                        sample.video_fps,
                        target_fps,
                        sample.video_frames,
                        sample.dropped,
                    );
                }
            }
        }
    }

    /// Will only exec if NVIDIA selected. Will apply profile + restart daemon w flag
    pub fn reserve_video_memory() -> Result<(), WayclipError> {
        let settings = UserSettings::load()?;
        match *settings.recording.video.codec.get_backend() {
            CodecType::NVIDIA => {
                let changed = Nvidia::ensure_vram_profile()?;
                Nvidia::reexec(changed)
            }
            _ => return Ok(()),
        }
    }
}
