#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arg = std::env::args().nth(1);
    // Patina starts Redline this way to draw it inside its own window.
    if arg.as_deref() == Some(redline::module::ARG) {
        return Ok(redline::serve_module()?);
    }
    // `redline 1234` opens on that process, `redline ~/code` on the processes using that
    // folder, `redline trace.redline` on that recording, `redline chrome` on that search.
    redline::run(arg)
}

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    eprintln!(
        "redline: this Linux build has no window; redline-cli lists and inspects the processes here, and the agent command that serves them to Redline on a Mac comes later."
    );
    std::process::ExitCode::from(2)
}
