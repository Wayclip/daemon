## `wayclip-daemon`

[![Crates.io](https://img.shields.io/crates/v/wayclip-daemon.svg)](https://crates.io/crates/wayclip-daemon)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)

The crate `wayclip-daemon` provides important processes and pipelines for intialising, managing and debugging the Wayclip daemon.
Wayclip daemon provides the functionality to record and process data.

> **Note:** `wayclip-daemon` is designed as a background service and is controlled via `wayclip-cli`. However, it can still be used as a standalone binary for recording your screen.

## Libraries Required

| Package Name                 | Required? | Minimum Version | Notes                                                                         |
| ---------------------------- | --------- | --------------- | ----------------------------------------------------------------------------- |
| `gstreamer-1.0`              | Yes       | `>= 1.24`       | Required by `gstreamer` crates (`gstreamer-video` `v1_24` feature)            |
| `gstreamer-plugins-base-1.0` | Yes       | `>= 1.24`       | Provides `appsrc`, `videoconvert`, `videoscale`, `glupload`, `glcolorconvert` |
| `gstreamer-plugins-good`     | Yes       | `>= 1.24`       | Provides muxers like `matroskamux`, `mp4mux` & `qtmux`                        |
| `gstreamer-plugins-bad`      | Yes       | `>= 1.24`       | Provides `h264parse`, `vah264enc`, `nvh264enc`, `cudaupload`, etc.            |
| `gstreamer-plugins-ugly`     | Yes       | `>= 1.24`       | Provides software encoder `x264enc`                                           |
| `libpipewire-0.3`            | Yes       | `>= 0.3.0`      | Required by `pipewire`; also needs the `pipewiresrc` plugin                   |
| `libudev`                    | Yes       | `>= 199`        | Required by `gilrs`                                                           |
| `alsa-lib`                   | Yes       | `>= 1.0.27`     | Required by `rodio`                                                           |

| Runtime Dependency                      | Required?   | Notes                                                                |
| --------------------------------------- | ----------- | -------------------------------------------------------------------- |
| `xdg-desktop-portal` (backend specific) | Yes         | Required by `ashpd`'s `Screencast` portal                            |
| D-Bus                                   | Yes         | Required by `zbus`                                                   |
| `pipewire`                              | Yes         | Required by `pipewire` & checked using `$XDG_RUNTIME_DIR/pipewire-0` |
| `systemd`                               | Optional    | Required by `DaemonClient`, controls via `org.freedesktop.systemd1`  |
| `hyprctl` / `swaymsg`                   | Conditional | Only for Hyprland/Sway key-binding                                   |
| Discord client                          | Conditional | Only if `discord_rich_presence` is enabled in settings               |

The runtime-required `gstreamer` packages can be checked via the `wayclip-cli` by running `wayclip daemon doctor`

## Platforms supported

| Platform                  | Status    | Notes                                                            |
| ------------------------- | --------- | ---------------------------------------------------------------- |
| Linux (Wayland/Hyprland)  | Supported | Key-Binding done via `hyprctl`. Requires Hyprland v0.55+ for lua |
| Linux (Wayland/Sway)      | Supported | Key-Binding done via `swaymsg`                                   |
| Linux (Wayland/GNOME/KDE) | Supported | Key-Binding done via `wayclip-global-hotkey`                     |
| Linux (Wayland/Other)     | Supported | Key-Binding not supported                                        |
| Linux (X11/Other)         | Supported | Key-Binding not tested                                           |
| Windows                   | Planned   | Not available                                                    |
| MacOS                     | Unknown   | Not available                                                    |

## Feature flags

| Feature Flag | Description                                                                           | Default |
| ------------ | ------------------------------------------------------------------------------------- | ------- |
| `linux`      | Enables the `linux` module, enabling use of packages like `zbus`, `pipewire` and more | Yes     |
| `windows`    | Not currently available                                                               | No      |

> _Note: `linux` and `windows` feature flags are mutually exclusive._

## Configuration Options

| Field           | Values                     | Default  | Description                                                                 |
| --------------- | -------------------------- | -------- | --------------------------------------------------------------------------- |
| `capture_mode`  | `DMABuf` \| `SysMemory`    | `DMABuf` | `DMABuf` keeps frames in GPU mem. `SysMemory` copies to RAM.                |
| `upload_method` | `Direct` \| `Cuda` \| `Gl` | `"Gl"`   | How frames are uploaded to GPU. Only `Gl` supported for `NVIDIA` + `DMABuf` |

## License

This project is licensed under the [MIT License](LICENSE.md).
