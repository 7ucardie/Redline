# Redline

What every process on your Mac is and what it is doing: Rust (edition 2024), egui/eframe, the same stack
and packaging as [RustDU](https://github.com/7ucardie/RustDU). macOS only.

## Checks

Run all three before saying a change works, and quote their result:

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

The tests read this machine's real processes (their own pid, launchd), so they only run on macOS. Keep
parsing in plain functions with a fixture test: `parse_ps`, `parse_procargs`, `parse_delta`,
`parse_codesign`, `sample::parse`, `build_rows`, `under`, `parse_start`, and for recordings
`tree_scope`, `diff_fds`, `Tracker::frame`, `csv_field`, `default_file_name`.

## Rules

- Redline only reads. The one call that acts on another process is `sys::signal`, behind the Quit and
  Force Quit dialog, which checks the start time first so a recycled pid is never signalled. The only
  files it writes are the recordings and exports the user asks for.
- The window never waits on the kernel, a subprocess or the disk: sampling runs on the sampler thread,
  `codesign` and `sample` on their own threads, and a recording is written, read and exported on
  threads of its own. Nothing touches the database on the UI thread. The save and open dialogs are
  the system's and hold the window while they are open, as in RustDU.
- The recording format (src/recording.rs, the table in README.md) is versioned by `PRAGMA
  user_version`: a change to the schema bumps `SCHEMA_VERSION`. A reader refuses a newer file and never
  migrates one in place. Command lines are only stored when the user ticks Include command lines.
- A process in a recording may be gone and its pid another program: in playback nothing reads or
  signals a live process, and the inspector follows a process by its row in the file, not its pid.
- Layouts not in the libc crate are read by offset in src/sys.rs; the offsets come from
  `<sys/proc_info.h>` and a test checks them against the kernel's answer.
- The environment of a process is never read or shown: it often holds secrets.
- Redline is a library with a thin binary. `App::embedded`, `logic`, `ui`, `show_folder` and
  `take_links`, `menus` and `menu_action`, and `open_recording` are what the Patina suite builds
  against: change them together with
  [Patina](https://github.com/7ucardie/Patina). Embedded, a link goes to the host as a `Link`;
  standalone it launches the other app.
- Comment only the why. Update README.md when a column, tab, action, menu or script changes.
