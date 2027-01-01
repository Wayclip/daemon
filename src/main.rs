use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use mimalloc::MiMalloc;
use wayclip_daemon::linux::env::Vars;
use wayclip_daemon::linux::memory;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

const GLOBAL_HOTKEY_APP_ID: &'static str = "com.wayclip.daemon";
const GST_GL_PLATFORM: &'static str = "egl";
const GST_GL_WINDOW: &'static str = "surfaceless";

fn main() -> std::process::ExitCode {
    // fancy logging
    match std::io::stderr().is_terminal() && log::log_enabled!(log::Level::Debug) {
        true => env_logger::Builder::from_default_env()
            .filter_module("discord_rich_presence", log::LevelFilter::Off)
            .format(|buf, record| {
                let style = buf.default_level_style(record.level());
                write!(
                    buf,
                    "\r\x1b[2K[{} {style}{:5}{style:#} {}] {}\n\r",
                    buf.timestamp(),
                    record.level(),
                    record.target(),
                    record.args()
                )
            })
            .init(),
        false => env_logger::init(),
    }

    // memory voodoo and variable setting
    memory::init();
    unsafe {
        std::env::set_var(Vars::GlobalHotkeyAppId.to_string(), GLOBAL_HOTKEY_APP_ID);
        std::env::set_var(Vars::GstGlPlatform.to_string(), GST_GL_PLATFORM);
        std::env::set_var(Vars::GstGlWindow.to_string(), GST_GL_WINDOW);
    }

    // actual daemon launching
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            log::error!("could not create tokio runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let code = rt.block_on(async {
        let mut core = match wayclip_daemon::linux::DaemonCore::new() {
            Ok(c) => c,
            Err(e) => {
                log::error!("{e}");
                return ExitCode::FAILURE;
            }
        };
        match core.start().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                log::error!("{e}");
                ExitCode::FAILURE
            }
        }
    });
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    code
}
