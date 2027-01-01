use std::path::Path;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::time::Duration;
use std::{fs, thread};

use wayclip_core::models::clips::games::{Game, GameRegistry};

/// This struct will hold info about what it got from proc/
#[derive(Clone, Debug)]
struct DetectedProc {
    /// Process ID
    pid: u32,
    /// Possible steam AppID
    appid: Option<u32>,
    /// Possible executable name
    exe: Option<String>,
    /// If user has a gpu.
    /// TODO: Consider just checking the config if user selected VAAPI/NVIDIA?
    has_gpu: bool,
}

/// This module is responsible for detecting currently active game
pub struct Discovery {
    /// A channel for the thread to communicate with us
    rx: Receiver<Option<Game>>,
    /// Possible current game
    current_game: Option<Game>,
}

impl Discovery {
    /// Create a new discovery manager, which creates a separate theread on which the loop runs on
    pub fn new(interval: Duration) -> Self {
        // first create the channel
        let (tx, rx) = sync_channel(1);

        // we will run our scanner/discovery on a separate thread
        thread::Builder::new()
            .name("wayclip-discovery".into())
            .spawn(move || Self::discovery_loop(tx, interval))
            .expect("failed to spawn game discovery thread");

        Self {
            rx,
            current_game: None,
        }
    }

    /// Check ffor any updates
    pub fn poll_changed(&mut self) -> Option<Option<Game>> {
        match self.rx.try_recv() {
            Ok(next_game) => {
                if next_game != self.current_game {
                    self.current_game = next_game.clone();
                    Some(next_game)
                } else {
                    None
                }
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        }
    }

    /// Method to acquire the current game that was detected
    pub fn current_game(&self) -> Option<&Game> {
        self.current_game.as_ref()
    }

    fn discovery_loop(tx: SyncSender<Option<Game>>, interval: Duration) {
        let mut active_pid: Option<u32> = None;
        loop {
            // If alr active game -> check if its still alive using pid
            if let Some(pid) = active_pid {
                if Path::new(&format!("/proc/{pid}")).exists() {
                    thread::sleep(interval);
                    continue;
                }
                // if it died:
                active_pid = None;
                tx.try_send(None).ok();
            }

            // If we didnt have existing -> proc scans
            let procs = Self::scan_procs();
            let registry = GameRegistry::global();
            let mut matched: Option<(u32, Game)> = None;

            for proc in procs.into_iter() {
                // check Steam AppID
                if let Some(appid) = proc.appid
                    && let Some(game) = registry.by_steam_appid(appid)
                {
                    matched = Some((proc.pid, game));
                    break;
                }

                // check executable name
                if let Some(ref exe) = proc.exe
                    && let Some(game) = registry.by_exe(exe)
                {
                    matched = Some((proc.pid, game));
                    // more likely to be a game if has gpu is true
                    if proc.has_gpu {
                        break;
                    }
                }
            }

            if let Some((pid, game)) = matched {
                active_pid = Some(pid);
                tx.try_send(Some(game)).ok();
            }

            thread::sleep(interval);
        }
    }

    fn scan_procs() -> Vec<DetectedProc> {
        let mut procs = Vec::new();
        let Ok(entries) = fs::read_dir("/proc") else {
            return procs;
        };

        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };

            let has_gpu = Self::check_gpu_fd(pid);
            let appid = Self::read_steam_appid(pid);

            // skip early if no gpu & steam
            if appid.is_none() && !has_gpu {
                continue;
            }

            let exe = Self::resolve_exe(pid);
            procs.push(DetectedProc {
                pid,
                appid,
                exe,
                has_gpu,
            });
        }

        procs.sort_by(|a, b| b.has_gpu.cmp(&a.has_gpu));
        procs
    }

    /// Extract SteamAppId / SteamGameId
    fn read_steam_appid(pid: u32) -> Option<u32> {
        let raw = fs::read(format!("/proc/{pid}/environ")).ok()?;
        for pair in raw.split(|&b| b == 0) {
            if let Some(rest) = pair
                .strip_prefix(b"SteamAppId=")
                .or_else(|| pair.strip_prefix(b"SteamGameId="))
                && let Ok(s) = std::str::from_utf8(rest)
                && let Ok(id) = s.trim().parse::<u32>()
                && id != 0
            {
                return Some(id);
            }
        }
        None
    }

    /// Extract exectuable name
    fn resolve_exe(pid: u32) -> Option<String> {
        if let Ok(target) = fs::read_link(format!("/proc/{pid}/exe")) {
            let name = target.file_name()?.to_string_lossy();
            if !name.starts_with("wine") && !name.contains("preloader") {
                return Some(name.into_owned());
            }
        }

        // wine stuff..
        let raw = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        raw.split(|&b| b == 0)
            .filter(|arg| !arg.is_empty())
            .find_map(|arg| {
                let str_val = std::str::from_utf8(arg).ok()?;
                if str_val.to_ascii_lowercase().ends_with(".exe") {
                    Path::new(str_val)
                        .file_name()
                        .map(|f| f.to_string_lossy().into_owned())
                } else {
                    None
                }
            })
    }

    fn check_gpu_fd(pid: u32) -> bool {
        let Ok(entries) = fs::read_dir(format!("/proc/{pid}/fd")) else {
            return false;
        };
        entries.flatten().any(|e| {
            fs::read_link(e.path())
                .map(|target| {
                    let s = target.to_string_lossy();
                    s.starts_with("/dev/dri/renderD") || s.starts_with("/dev/dri/card")
                })
                .unwrap_or(false)
        })
    }
}
