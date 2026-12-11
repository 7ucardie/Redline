//! Redline: what every process on a Mac is and what it is doing. A library so that the
//! Patina suite can show it as one of its sections; `redline` the program is `run`.

#[cfg(not(target_os = "macos"))]
compile_error!("Redline reads macOS process APIs (libproc, Mach), so it only builds on macOS.");

mod gui;
mod identity;
pub mod menu;
mod net;
mod recording;
mod sample;
mod sampler;
mod sys;

pub use gui::{App, Link, run};
pub use menu::{Menu, MenuItem};
pub use sys::Pid;
