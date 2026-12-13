//! Redline: what every process on a Mac is and what it is doing. A library so that the
//! Patina suite can show it as one of its sections; `redline` the program is `run`.

// On Linux only the core and the command line are built; the rest of the core waits for the
// agent command.
#![cfg_attr(target_os = "linux", allow(dead_code))]

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
compile_error!(
    "Redline reads the kernel's process APIs: libproc and Mach on macOS, /proc on Linux."
);

/// `redline-cli`: the sampler on the command line, on macOS and Linux.
pub mod cli;
#[cfg(target_os = "macos")]
mod gui;
mod identity;
#[cfg(target_os = "macos")]
pub mod menu;
/// The Patina suite's module protocol, the same file in Patina and in every module.
#[cfg(target_os = "macos")]
pub mod module;
mod net;
mod recording;
mod sample;
mod sampler;
/// The rest of the Patina suite, as the window on its own shows it; the same file in every app.
#[cfg(target_os = "macos")]
pub mod suite;
#[cfg(target_os = "macos")]
mod sys;
#[cfg(target_os = "linux")]
#[path = "sys_linux.rs"]
mod sys;
mod sys_common;

#[cfg(target_os = "macos")]
pub use gui::{App, Link, run, serve_module};
#[cfg(target_os = "macos")]
pub use menu::{Menu, MenuItem};
pub use sys::Pid;
