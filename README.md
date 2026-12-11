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

There is no release yet: [build it yourself](#build-and-run), or make `Redline.app` with
[the packaging script](#package-and-sign) and move it to Applications.

## What it shows

**Processes**: a sortable table of everything running, refreshed every 1, 2, 5 or 10 seconds. Pause
freezes it so you can read it.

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

**Actions**, in the inspector, on right-click and in the Process menu: Reveal in Finder, Copy Path, Copy
Command Line, Copy PID, Sample, Quit… and Force Quit…, the last two behind a confirmation. With
[RustDU](https://github.com/7ucardie/RustDU) installed, Inspect in RustDU opens the app itself or its
working folder there.

**Menus** are in the macOS menu bar: View (all or my processes, group by app, pause, update interval,
find) and Process (the actions above, for the selected process).

Click selects, ↑ and ↓ move the selection, double-click folds and unfolds a group, Esc clears the search
and then the selection. `redline 1234` starts with the inspector on that pid, `redline chrome` with that
search.

**A folder** (`redline ~/code/app`): only the processes that use it, each with the reason: it runs from
there, it is its working folder, it has a file in it open, or it is named on its command line. The folder
shows as a chip next to the search field; click it to list everything again.

**In the Patina suite**: Redline is also a library, and one of the three sections of
[Patina](https://github.com/7ucardie/Patina). There, Inspect in RustDU opens in the RustDU section,
Inspect in Hangar opens the project a process is working in, and RustDU and Hangar open Redline on the
processes using a folder. Redline stops sampling while its section is off screen.

**Other users' processes** (root and system daemons) show CPU and memory only, read from `ps`. macOS shows
their files, sockets, threads, disk use and stacks to root alone: run `sudo redline` to see everything.

`kernel_task` is not listed: neither libproc nor `ps` describes pid 0.

Network traffic comes from Apple's `nettop`, the front end to what Activity Monitor uses; macOS has no
public API for it. The environment of a process is never read or shown: it often holds secrets.

Open files are a snapshot. A live feed of file activity needs root or an entitlement from Apple.

## Linux

The Linux build is the headless core for the coming remote mode, in which Redline on a Mac shows the
processes of another machine over SSH. It has no window and no agent command yet: `redline` on Linux
prints that and exits. What is there is the sampler and everything it reads, from `/proc` alone:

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
- Disk use, open files, sockets, threads, path and working folder only for your own processes, unless
  Redline runs as root. Other users' processes still show name, user, start time, CPU, memory and command
  line, which `/proc` lets anyone read. Root in a container without `CAP_SYS_PTRACE` is refused like
  anyone else.
- Thread names are cut to 15 bytes by the kernel, and so is the name of a process whose path cannot be read.
- The peer of a Unix socket, and netlink, packet and raw sockets, are not resolved.
- No app is responsible for a process: grouping follows the parent.

## Build and run

```sh
cargo run --release              # all processes
cargo run --release -- chrome    # start with a search
cargo run --release -- 1234      # start with the inspector on that pid
cargo run --release -- ~/code    # start with the processes using that folder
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

## Layout

```
src/main.rs        the program: `redline::run` with an optional pid, folder or search
src/lib.rs         the library: `App`, `Link` and `run`, for the Patina suite
src/menu.rs        the menus as data, and the macOS menu bar built from them
src/sys.rs         macOS: libproc, sysctl and Mach: processes, usage, open files, sockets, threads, host totals
src/sys_linux.rs   Linux: the same functions, read from /proc
src/sys_common.rs  what both answer with, and the POSIX calls they share
src/sampler.rs     background thread: reads every process at an interval, turns counters into rates
src/net.rs         per-process network traffic from nettop; none on Linux
src/identity.rs    what a process is: description, app bundle, code signature
src/identity_linux.rs  descriptions of kernel threads and common Linux daemons
src/sample.rs      runs Apple's sample and boils the report down; an error on Linux
src/gui.rs         window: toolbar and meters, process table, inspector, dialogs
assets/            icon
packaging/         macOS .app script
```
