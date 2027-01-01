#![deny(missing_docs)]

//! # wayclip-daemon
//! This crate provides linux, and (soon) windows binaries which allow to continously record and
//! clip your gameplay.

/// This module contains methods, structs and logic that can be used across both platforms, linux
/// and windows
pub mod common;

//#[cfg(all(feature = "linux", feature = "windows"))]
//compile_error!("Windows & Linux mutually exclusive");

/// Module containing linux-only logic, heavily using D-Bus, xdg-portals, pipewire and more
#[cfg(feature = "linux")]
pub mod linux;

/// An in-development module containing windows-accessible logic, which will resemble similar
/// structure to the linux counterpart.
#[cfg(feature = "windows")]
pub(crate) mod windows;
