# Redline

What every process on your Mac is and what it is doing: Rust (edition 2024), egui/eframe, the same stack
and packaging as [RustDU](https://github.com/7ucardie/RustDU). The app is macOS only; the core without the
window (`sys`, `sampler`, `net`, `identity`, `sample`) also builds on Linux, for the coming remote mode.

## Checks

Run all three before saying a change works, and quote their result:

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

And the same on Linux, in a container, whenever a change touches the core or anything behind
`#[cfg(target_os)]`:

```sh
docker run --rm -v "$PWD":/src -v redline-linux-target:/target -v redline-linux-cargo:/usr/local/cargo/registry \
  -e CARGO_TARGET_DIR=/target -w /src rust:1 sh -c \
  'rustup component add clippy rustfmt >/dev/null 2>&1; cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked'
```

The tests read this machine's real processes (their own pid, launchd on macOS, `/proc` on Linux), so each
system has its own: `#[cfg(target_os = ...)]` on the test, and src/sampler_linux_tests.rs for the sampler.
The container runs as root, which may read every process; to see what another user gets, run the test
binary there with `setpriv --reuid 1000 --regid 1000 --clear-groups`. Keep parsing in plain functions with
a fixture test: `parse_ps`, `parse_procargs`, `parse_delta`, `parse_codesign`, `sample::parse`,
`build_rows`, `under`, and on Linux `parse_stat`, `parse_status`, `parse_io`, `parse_cmdline`,
`parse_link`, `parse_inet`, `parse_unix`, `parse_cpu`, `parse_meminfo`.

## Rules

- Redline only reads. The one call that acts on another process is `sys::signal`, behind the Quit and
  Force Quit dialog, which checks the start time first so a recycled pid is never signalled.
- The window never waits on the kernel or a subprocess: sampling runs on the sampler thread, `codesign`
  and `sample` on their own threads.
- Layouts not in the libc crate are read by offset in src/sys.rs; the offsets come from
  `<sys/proc_info.h>` and a test checks them against the kernel's answer.
- On Linux everything is read from `/proc` text in src/sys_linux.rs, with std and libc only: each file
  format has a parser over `&str` (bytes for `cmdline`) and a fixture of real `/proc` text in its test, and
  a test reads the same from this machine's own process. `stat` is split at the last `)`.
- A platform is chosen with `#[cfg(target_os = ...)]` on a module or a whole function, with the Linux side
  in its own file (`sys_linux.rs`, `identity_linux.rs`); what both share lives in `sys_common.rs` and is
  reached as `sys::name`. `sampler.rs` stays free of cfg outside its tests.
- The environment of a process is never read or shown: it often holds secrets. On Linux that means
  `/proc/<pid>/environ` is never opened.
- Redline is a library with a thin binary. `App::embedded`, `logic`, `ui`, `show_folder` and
  `take_links`, `menus` and `menu_action` are what the Patina suite builds against: change them together with
  [Patina](https://github.com/7ucardie/Patina). Embedded, a link goes to the host as a `Link`;
  standalone it launches the other app.
- Comment only the why. Update README.md when a column, tab, action or script changes.
