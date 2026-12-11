fn main() -> Result<(), Box<dyn std::error::Error>> {
    // `redline 1234` opens on that process, `redline ~/code` on the processes using that
    // folder, `redline trace.redline` on that recording, `redline chrome` on that search.
    redline::run(std::env::args().nth(1))
}
