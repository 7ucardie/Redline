#[cfg(not(target_os = "macos"))]
compile_error!("Redline reads macOS process APIs (libproc, Mach), so it only builds on macOS.");

mod gui;
mod identity;
mod net;
mod sample;
mod sampler;
mod sys;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // `redline 1234` opens on that process, `redline chrome` on that search.
    gui::run(std::env::args().nth(1))
}
