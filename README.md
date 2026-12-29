<p align="center"><img src="assets/redline.png" width="160" alt="Redline logo"></p>

<h1 align="center">Redline</h1>

<p align="center">
  <a href="https://github.com/7ucardie/Redline/actions/workflows/ci.yml">
    <img alt="CI" src="https://img.shields.io/github/actions/workflow/status/7ucardie/Redline/ci.yml?branch=main&label=CI&style=for-the-badge">
  </a>
  <a href="LICENSE">
    <img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-009688.svg?style=for-the-badge">
  </a>
  <a href="https://github.com/7ucardie/Redline/issues">
    <img alt="GitHub Issues" src="https://img.shields.io/github/issues/7ucardie/Redline?color=F44336&style=for-the-badge">
  </a>
  <a href="https://github.com/7ucardie/Redline/stargazers">
    <img alt="GitHub Stars" src="https://img.shields.io/github/stars/7ucardie/Redline?color=FFEB3B&style=for-the-badge">
  </a>
  <a href="https://github.com/7ucardie/Redline/network">
    <img alt="GitHub Forks" src="https://img.shields.io/github/forks/7ucardie/Redline?color=2196F3&style=for-the-badge">
  </a>
</p>
<p align="center">
  <img alt="Rust edition 2024" src="https://img.shields.io/badge/Rust-edition%202024-DEA584.svg?logo=rust&logoColor=white&style=for-the-badge">
  <img alt="egui 0.38" src="https://img.shields.io/badge/egui-0.38-FF5722.svg?style=for-the-badge">
  <img alt="macOS arm64 and x64" src="https://img.shields.io/badge/macOS-arm64%20%7C%20x64-000000.svg?logo=apple&logoColor=white&style=for-the-badge">
</p>

See what every process on your Mac is and what it is doing. A process table with CPU, memory, disk and
network per process, and an inspector that says in plain words what the selected process is, who started
it, what it holds open and where its threads spend their time. Rust and egui, for macOS.

## Install

On a Mac, the app needs macOS 26 or newer.

Download `redline-<version>-darwin-arm64.tar.gz` (Apple silicon) or `-darwin-amd64.tar.gz` (Intel) from
the [latest release](https://github.com/7ucardie/Redline/releases/latest), unpack it and move `Redline.app`
to Applications. `SHA256SUMS` in the release lists the checksum of each file. The app is signed with a Developer ID and notarized by Apple, so macOS opens it
without asking.

Or [build it yourself](#build-and-run). A tag `vX.Y.Z` that matches the version in Cargo.toml makes a
release: the Release workflow builds both archives and publishes them.

## What it shows

**Processes**: a sortable table of everything running, refreshed every 1, 2, 5 or 10 seconds. Pause
freezes it so you can read it; a recording being made goes on.

| Column | Meaning |
| --- | --- |
| Process | Name, with the executable's path on hover; `+12` when a folded group holds 12 more processes |
| PID | Process id |
| CPU % | Percent of one core over the last interval, so 400 is four cores flat out; the bar is full at one core |
| Memory | Physical footprint, the number Activity Monitor shows |
| Threads | Number of threads |
| Disk read, Disk write | Bytes per second |
| Net in, Net out | Bytes per second, measured over two seconds |
| User | Owner of the process |

**Group by app**: helpers and child processes are nested under the app responsible for them: a browser's
renderers, the services macOS starts on an app's behalf, and everything running in a terminal. A folded
group shows the total of everything inside it and is ordered by that total; unfold it to see each process
with its own numbers. **All processes** and **Mine** choose whose processes are listed.

**Search** (⌘F): name, PID, path, arguments, user or thread name. Every word must match; a process found
through one of its threads says which. When nothing matches as typed, names that contain the letters in
order are shown instead (`gchr` finds Google Chrome). Search results are a flat list.

**System meters** (top right): CPU over all cores with its recent history, memory used of the total, and
network traffic down and up.

**Inspector** (right) for the selected process:

| Tab | Shows |
| --- | --- |
| Overview | What the process is, in a sentence. CPU history, memory, threads, disk and network now. Who started it (the chain of parents, each a link) and on whose behalf. Start time, path, command line, working folder. Who signed it: Apple, the App Store, a named developer, ad hoc or nobody, with identifier and team |
| Files | Every file it has open, the file name first, with a filter. Also how many pipes, kqueues and the like |
| Network | Its sockets: TCP, UDP and Unix, local and remote address, and whether it is connected or listening |
| Threads | Each thread's name, CPU and state, the busiest first |
| Sample | A two-second stack sample, summarised: how much of the time its threads were working or waiting, the functions the time went to, and per thread the call chain it was mostly in. Open full report shows what Apple's `sample` wrote |

**Actions** for a process: Sample; Reveal in Finder, Copy Path, Copy Command Line, Copy PID; Inspect
in RustDU, Inspect in Hangar and Open in AgentsView; Contain…; Quit Process… and Force Quit Process…, the last two behind a
confirmation. The Process menu offers them for the selected process, and right-clicking a row selects it
and opens the same menu: the same items in the same order and groups, an action that does not apply
shown disabled. The inspector shows those about where the process lives, the apps it can be sent to and
quitting it as buttons.
Inspect in RustDU, offered when [RustDU](https://github.com/7ucardie/RustDU) is installed, opens the app
itself or its working folder there; Inspect in Hangar is offered inside Patina. Contain…: in Patina,
sends the process to Contain, which asks before it acts; not shown on its own, nor in a Patina too old
for it. Open in AgentsView: offered where [AgentsView](https://github.com/wesm/agentsview) has run
(`~/.agentsview` exists), for a process that is an AI coding agent (Claude Code, Codex, opencode, Gemini
CLI). It opens AgentsView's page, where the agent's transcript says what it was asked and which commands it
ran. AgentsView has to be running: the page's address is the one in its own `~/.agentsview/daemon.*.json`,
else its default, `http://127.0.0.1:8080`. That address is all Redline reads from it. Redline itself still only reads. A process in a recording may be gone: only the three copies
apply to it.

**Menus** are in the macOS menu bar: File (Record…, Stop Recording, Open Recording…, Close Recording,
Export as CSV…, Export as JSON Lines…), View (all or my processes, group by app, pause, update interval,
find) and Process (the actions above, for the selected process).

Click selects, right-click selects and opens the Process menu for that row, ↑ and ↓ move the selection,
double-click folds and unfolds a group, Esc clears the search and then the selection. `redline 1234`
starts with the inspector on that pid, `redline chrome` with that search, `redline trace.redline` with
that recording.

**A folder** (`redline ~/code/app`): only the processes that use it, each with the reason: it runs from
there, it is its working folder, it has a file in it open, or it is named on its command line. The folder
shows as a chip next to the search field; click it to list everything again.

**Recordings**: like a packet capture, for processes. **Record…** (toolbar and File menu) saves what
happens over a stretch of time in one `.redline` file, which Redline plays back later, on this Mac or
another.

- What: everything, the selected process and its children (children started later are included), or
  the processes using the folder being looked into.
- For: 1, 5 or 15 minutes, an hour, or until you stop. A recording of a process also ends when the
  process and all its children have exited.
- Every sample holds the host's CPU, memory and network, and CPU, memory, threads, disk and network of
  each recorded process. Processes that start and exit are events. For a process and its children, so
  are the files and sockets they open and close, found by comparing what is open from one sample to the
  next: what opens and closes between two samples is not seen.
- Command lines are left out unless you tick **Include command lines**: they often carry tokens, and a
  recording is made to be shared. The environment is never recorded.
- While recording, the toolbar shows a red dot, the time and Stop, the status bar the number of samples
  and the size of the file. Pause only freezes the table. The file is suggested in
  `~/Documents/Redline`, named after what is recorded and when. Recording everything takes about 50 KB
  per sample on a Mac with 900 processes, so an hour at one sample every two seconds is about 90 MB.

**Open Recording…** shows a recording in place of the live processes; Close in the banner goes back.
The timeline across the top is the CPU over the whole recording, of the recorded processes or of the
whole Mac when everything was recorded. Click or drag it to move the cursor, or step one sample with ←
and → after clicking it. The table shows the processes at the cursor, and sorts, searches and groups as
it does live. The inspector shows the selected process over the whole recording: when it started and
exited, its CPU, memory, disk and network with the cursor marked, and its events with a filter; click
an event to move the cursor to it. Files, Network, Threads, Sample, Quit and Force Quit are not offered
for a recorded process: it may be gone, and its pid another program by now.

**Export** (File menu, or the banner) writes the recording being played back as CSV, one row per
sample and process, or as JSON Lines, one object per sample with its `processes` and then one per
event. In the CSV a field that starts with `=`, `+`, `-` or `@` gets a `'` in front so that a
spreadsheet does not run it as a formula.

**In the Patina suite**: Redline is also a library, and one of the three sections of
[Patina](https://github.com/7ucardie/Patina). There, Inspect in RustDU opens in the RustDU section,
Inspect in Hangar opens the project a process is working in, and RustDU and Hangar open Redline on the
processes using a folder. Redline stops sampling while its section is off screen, unless it is
recording.

**As a Patina module**: `redline --patina-module` runs Redline without a window of its own, for Patina
to show inside its window. Patina sends it the mouse, the keyboard and its theme over stdin; Redline
answers with what it drew, its menus (File, View, Process) and its links over stdout (the protocol is
src/module.rs, the same file in Patina and every module). The sampler runs in Redline's own process and
pauses while its section is off screen, unless it is recording. The save and open panels of Record…,
Open Recording… and Export are shown by Patina on its window; Patina 0.2.0 cannot show them, and there
Redline says "Update Patina to choose files here" instead. Redline quits when Patina tells it to or goes
away. Patina runs a build of your own when its settings name it: `module = /path/to/Redline.app`.

**Other users' processes** (root and system daemons) show CPU and memory only, read from `ps`. macOS shows
their files, sockets, threads, disk use and stacks to root alone: run `sudo redline` to see everything.

`kernel_task` is not listed: neither libproc nor `ps` describes pid 0.

Network traffic comes from Apple's `nettop`, the front end to what Activity Monitor uses; macOS has no
public API for it. The environment of a process is never read or shown: it often holds secrets.

Open files are a snapshot. A live feed of file activity needs root or an entitlement from Apple.

## The recording format

A `.redline` file is one SQLite database, so `sqlite3` reads it too. `PRAGMA user_version` is the
version of the format, now 1: Redline refuses a file with a higher one and never changes a file it
opens. Times are seconds since the Unix epoch, rates are per second, and a value Redline could not read
(most of what another user's process does) is NULL.

| Table | Columns | Holds |
| --- | --- | --- |
| `meta` | `key`, `value` | `format` (`redline-recording`), `redline_version`, `started`, `ended`, `interval_ms`, `scope` (`all`, `process` or `folder`), `target` (pid and name of the recorded process, or the folder), `target_start`, `host_mem_total`, `host_cores`, `with_command_lines` (`0` or `1`) |
| `process` | `id`, `pid`, `start`, `ppid`, `owner`, `uid`, `user`, `name`, `path`, `args` | One row per process seen, told apart by pid and start time. `owner` is the pid of the app macOS holds responsible. `args` is NULL unless command lines were included |
| `sample` | `id`, `t`, `cpu`, `mem_used`, `net_in`, `net_out` | One row per sample: the host's CPU in percent of all cores, memory in bytes, network in bytes per second |
| `usage` | `sample_id`, `process_id`, `cpu`, `mem`, `threads`, `disk_read`, `disk_write`, `net_in`, `net_out` | One row per sample and recorded process: CPU in percent of one core, memory in bytes, disk and network in bytes per second |
| `event` | `t`, `process_id`, `kind`, `detail` | `start` and `exit`, and for a recorded process and its children `file_open`, `file_close`, `socket_open` and `socket_close`, with the path or `tcp 10.0.0.2:51234 → 140.82.121.4:443` as detail |

Indexes: `sample(t)`, `usage(process_id, sample_id)`, `event(process_id, t)` and `event(t)`.

```sh
# The ten processes that used the most CPU, on average
sqlite3 trace.redline "SELECT p.name, round(avg(u.cpu), 1) FROM usage u
  JOIN process p ON p.id = u.process_id GROUP BY p.id ORDER BY 2 DESC LIMIT 10"
# Every connection that was made, with the time
sqlite3 trace.redline "SELECT datetime(e.t, 'unixepoch', 'localtime'), p.name, e.detail FROM event e
  JOIN process p ON p.id = e.process_id WHERE e.kind = 'socket_open' ORDER BY e.t"
```

Every sample is written in one transaction and `ended` is kept up with it, so a recording cut short by
a crash or a full disk opens up to its last whole sample.

## Command line

`redline-cli` is the sampler without the window, on macOS and Linux: for a terminal, an SSH session or a
script. It takes two samples about half a second apart, so CPU, disk and network are measured rates, prints
a table, or JSON with `--json`, and only reads. Its argument means what it means for `redline`:

```sh
redline-cli                       # the busiest processes
redline-cli 1234                  # that process: path, parent, open files, sockets, threads
redline-cli ~/code                # the processes that run from, work in or hold a file open there
redline-cli chrome                # the processes whose name or path contains "chrome"
redline-cli --sort memory -n 10 --json | jq '.processes[].name'
```

| Option | Does |
| --- | --- |
| `-n`, `--top N` | How many rows (default 20, `0` for all) |
| `--sort KEY` | `cpu` (default), `memory`, `disk`, `network`, `threads`, `pid` or `name` |
| `--args` | Show command lines; off by default, because they often hold tokens and passwords |
| `--no-addresses` | Only the ports of a process's sockets, not the addresses |
| `--json` | JSON instead of a table; bytes and bytes per second, start times in Unix seconds |

Like the app it never signals a process and never reads one's environment, and another user's processes
show CPU and memory only unless it runs as root. Exit status: 0 done, 1 no such process, 2 a wrong option.

## Linux

The Linux build is the headless core: [Lookout](https://github.com/7ucardie/Lookout) on a Mac shows the
processes of another machine by running `redline-cli` there over SSH. It has no window and no agent command yet: `redline` on Linux
prints that and exits, and `redline-cli` (above) lists and inspects the processes. What is there is the sampler and everything it reads, from `/proc` alone:

| What | Read from |
| --- | --- |
| Name, parent, user, start time | `/proc/<pid>/stat` and `status`; the start is ticks after the boot time in `/proc/stat` |
| CPU time, threads | `/proc/<pid>/stat`, in clock ticks of 10 ms |
| Memory | `RssAnon + RssShmem` of `/proc/<pid>/status`: what the process itself holds, without the mapped files it shares with others |
| Disk read and write | `read_bytes` and `write_bytes` of `/proc/<pid>/io` |
| Path, working folder, command line | the `exe` and `cwd` links and `cmdline` |
| Open files and sockets | the links in `/proc/<pid>/fd`; a socket is looked up by inode in `/proc/<pid>/net/tcp`, `tcp6`, `udp`, `udp6` and `unix` |
| Threads | `/proc/<pid>/task/*/stat`; CPU per thread is measured between two readings |
| System CPU and memory | `/proc/stat`; `MemTotal - MemAvailable` of `/proc/meminfo` |

The limits:

- No network traffic per process: Linux does not count it without privileges.
- No stack sampling: that takes perf or gdb.
- No signatures: every program reads as unknown.

Each release also has `redline-cli` for Linux, x86-64 and arm64: `redline-cli-<version>-linux-amd64.tar.gz` and `-arm64.tar.gz`, listed in `SHA256SUMS`. Or build it with `cargo install --git https://github.com/7ucardie/Redline --bin redline-cli`.
- Disk use, open files, sockets, threads, path and working folder only for your own processes, unless
  Redline runs as root. Other users' processes still show name, user, start time, CPU, memory and command
  line, which `/proc` lets anyone read. Root in a container without `CAP_SYS_PTRACE` is refused like
  anyone else.
- Thread names are cut to 15 bytes by the kernel, and so is the name of a process whose path cannot be read.
- The peer of a Unix socket, and netlink, packet and raw sockets, are not resolved.
- No app is responsible for a process: grouping follows the parent.

**Flows:** [docs/FLOWS.md](docs/FLOWS.md) walks through the common questions step by step, alone and together with the other apps in Patina.

## Build and run

```sh
cargo run --release                    # all processes
cargo run --release -- chrome          # start with a search
cargo run --release -- 1234            # start with the inspector on that pid
cargo run --release -- ~/code          # start with the processes using that folder
cargo run --release -- trace.redline   # play a recording back
cargo run --release -- --patina-module # as a Patina module: Patina starts it so
```

Checks, as CI runs them on macOS:

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

The Linux build runs the same three in a container, or on a Linux machine as they are:

```sh
docker run --rm -v "$PWD":/src -v redline-linux-target:/target -v redline-linux-cargo:/usr/local/cargo/registry \
  -e CARGO_TARGET_DIR=/target -w /src rust:1 sh -c \
  'rustup component add clippy rustfmt >/dev/null 2>&1; cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked'
```

The tests read the machine's real processes, so each system runs its own: those of macOS expect launchd,
those of Linux a `/proc`. Successful CI runs also store an
ad-hoc signed Apple Silicon app under the workflow run's Artifacts. That build is not notarized.

## Package and sign

`packaging/macos-app.sh` wraps the binary in `Redline.app` with the icon and signs it ad hoc, or with
`SIGN_IDENTITY` set, with your Developer ID and the hardened runtime:

```sh
cargo build --release
sh packaging/macos-app.sh target/release/redline 0.1.0 out
SIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" sh packaging/macos-app.sh target/release/redline 0.1.0 out
```

## Part of the Patina suite

Redline works on its own, and is one of the apps of the [Patina suite](https://7ucardie.github.io/Patina/):
Redline (processes), RustDU (disk), Hangar (AI coding projects), Ignition (startup items), Spare
(backups), Relay (network), Scout (what stands out), Lookout (other computers and clusters) and
Contain (acting, after asking). [Patina](https://github.com/7ucardie/Patina) runs them in one window,
with one menu bar and links from one app to another. In Redline on its own, the Redline menu › The Patina Suite… lists the
others, opens the ones you have installed and links to the download of the rest; inside Patina it is
not shown. The list is src/suite.rs, the same file in every app.

## Bills of materials

Every CI run stores what the build is made of under its Artifacts (`bom`): an SBOM and a CBOM (the
cryptography the crates and the system programs bring), CycloneDX 1.7, and the SBOM again in 1.6 for
tools that read no newer. They come from Patina's action, `.github/actions/bom`, pinned to a commit;
see [Patina's README](https://github.com/7ucardie/Patina#bills-of-materials). Releases attach them as `redline-<version>.sbom.cdx.json` and so on, listed in `SHA256SUMS`.

## Layout

```
src/main.rs        the program: `redline::run` with an optional pid, recording, folder or search, or a Patina module
src/lib.rs         the library: `App`, `Link`, `run` and `serve_module`, for the Patina suite
src/cli.rs         `redline-cli` (src/bin/redline-cli.rs): options, the list and one process, as tables and JSON
src/module.rs      the Patina module protocol, copied verbatim from Patina; macOS only
src/menu.rs        the menus as data, and the macOS menu bar built from them
src/sys.rs         macOS: libproc, sysctl and Mach: processes, usage, open files, sockets, threads, host totals
src/sys_linux.rs   Linux: the same functions, read from /proc
src/sys_common.rs  what both answer with, and the POSIX calls they share
src/sampler.rs     background thread: reads every process at an interval, turns counters into rates
src/net.rs         per-process network traffic from nettop; none on Linux
src/identity.rs    what a process is: description, app bundle, code signature
src/sample.rs      runs Apple's sample and boils the report down; an error on Linux
src/recording.rs   recordings: the file format, the writer and reader threads, CSV and JSON Lines
src/identity_linux.rs  descriptions of kernel threads and common Linux daemons
src/gui.rs         window: toolbar and meters, process table, inspector, dialogs
src/gui/playback.rs  a recording played back: banner, timeline, inspector over the whole recording
assets/            icon
packaging/         macOS .app script
```

A release can also be started from GitHub's Actions tab, on a phone too: Release › Run workflow, with the tag (it must match the version in Cargo.toml). Publishing `patina-redline` to crates.io comes after, by hand, once the release has been tried: Publish › Run workflow publishes the commit of the release whose version is in Cargo.toml, and refuses when that release is not published yet. It needs the repository secret `CARGO_REGISTRY_TOKEN`.

**Where a download comes from.** Every file of a release, `SHA256SUMS` included, has a build attestation from GitHub: proof that this repository's Release workflow made it from the tagged commit. Check one with `gh attestation verify <file> -R 7ucardie/Redline`. It does not replace Apple's signature: the release signs the app with a Developer ID and has Apple notarize it, with the six signing secrets named at the top of .github/workflows/release.yml; a release made without them would be signed ad hoc, and macOS would ask once before opening it.

## From crates.io

Published as `patina-redline` when a release is made:

```sh
cargo install patina-redline
```

It installs `redline` and `redline-cli`; the library is still called `redline` in Rust code.
