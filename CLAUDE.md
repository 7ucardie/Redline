# Redline

What every process on your Mac is and what it is doing: Rust (edition 2024), egui/eframe, the same stack
and packaging as [RustDU](https://github.com/7ucardie/RustDU). The app is macOS only; the core without the
window (`sys`, `sampler`, `net`, `identity`, `sample`) also builds on Linux, for `redline-cli` on servers (Lookout runs it over ssh).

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
`build_rows`, `under`, `parse_start`, `request_start`, for recordings `tree_scope`, `diff_fds`,
`Tracker::frame`, `csv_field`, `default_file_name`, for `redline-cli` `cli::parse`, `target`, `select`,
`list_text`, `process_text`, and on Linux `parse_stat`, `parse_status`, `parse_io`, `parse_cmdline`,
`parse_link`, `parse_inet`, `parse_unix`, `parse_cpu`, `parse_meminfo`.

## Rules

- Code by [ponytail](https://github.com/DietrichGebert/ponytail): the smallest change that fully solves the task.
  In this order: leave it out, reuse what is here, std or macOS itself, a crate already in Cargo.toml, and only
  then new code. No new dependency for a few lines, no option or abstraction nobody asked for; deleting beats
  adding. Never cut checks on input from outside, errors that would lose data, security, accessibility or tests.
- Redline only reads. The one call that acts on another process is `sys::signal`, behind the Quit and
  Force Quit dialog, which checks the start time first so a recycled pid is never signalled. The only
  files it writes are the recordings and exports the user asks for.
- `redline-cli` (src/cli.rs) is the sampler on the command line, on macOS and Linux. It only reads, has no
  action that signals a process, and shows command lines only with `--args`.
- The window never waits on the kernel, a subprocess or the disk: sampling runs on the sampler thread,
  `codesign` and `sample` on their own threads, and a recording is written, read and exported on
  threads of its own. Nothing touches the database on the UI thread. The save and open dialogs are
  the system's and hold the window while they are open, as in RustDU; as a module, Patina shows them.
- The recording format (src/recording.rs, the table in README.md) is versioned by `PRAGMA
  user_version`: a change to the schema bumps `SCHEMA_VERSION`. A reader refuses a newer file and never
  migrates one in place. Command lines are only stored when the user ticks Include command lines.
- A process in a recording may be gone and its pid another program: in playback nothing reads or
  signals a live process, and the inspector follows a process by its row in the file, not its pid.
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
  `take_links`, `menus` and `menu_action`, and `open_recording` are what the Patina suite builds
  against: change them together with
  [Patina](https://github.com/7ucardie/Patina). Embedded, a link goes to the host as a `Link`;
  standalone it launches the other app.
- src/module.rs is the Patina suite's module protocol (revision 2), copied verbatim from Patina: never
  edit it here alone; change it in Patina and copy it into every module. `redline --patina-module`
  serves `App` through it (`serve_module` in src/gui.rs); served, Redline takes its look from Patina and
  never sets visuals. It is macOS only, like the window. File panels go through `module::ask` and come back
  through `module::answer`: rfd in Redline's own window, Patina's panel as a module. tests/module.rs
  runs the binary as a module: hello, a first frame, a panel, Quit. Revision 2 adds the links to Contain:
  Contain… (`Link::ContainProcess`) is in `process_items` only where it arrives, embedded and
  `module::revision(ctx).is_none_or(|r| r >= 2)`; Contain acts only after asking in its own dialog.
- The right-click menu of a row and the item menu in the menu bar (Process) are built from the same
  list, `process_items`, and act through `process_action`; the inspector's buttons are items of that
  list too. A new action for a process is a line there, never a button or menu entry of its own.
- src/suite.rs is the Patina suite as an app on its own shows it, the same file in every app: change
  it in all of them at once. Its window and entry are only in the standalone window, never embedded.
- Comment only the why. Update README.md when a column, tab, action, menu or script changes.
