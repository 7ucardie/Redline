//! Per-process network traffic, read from Apple's `nettop`. macOS has no public API for
//! this; nettop is the supported front end to the private one Activity Monitor uses.

use crate::sys::Pid;
use std::collections::HashMap;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
#[cfg(target_os = "macos")]
use std::time::Duration;

/// Seconds each nettop run measures over.
const WINDOW: u32 = 2;

/// Bytes per second in and out.
pub type Rates = HashMap<Pid, (f32, f32)>;

#[derive(Default)]
struct State {
    rates: Rates,
    ok: bool,
    /// Nobody is looking: no nettop is run.
    paused: bool,
}

#[derive(Clone)]
pub struct Net(Arc<Mutex<State>>);

impl Net {
    /// The latest rates, or None while nettop has not answered or cannot run.
    pub fn rates(&self) -> Option<Rates> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.ok.then(|| state.rates.clone())
    }

    /// Stop or resume measuring. The numbers of before a pause are dropped: they would be
    /// shown as current.
    pub fn pause(&self, paused: bool) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.paused != paused {
            state.paused = paused;
            state.rates.clear();
        }
    }
}

/// Linux counts traffic per interface and per socket, not per process, unless a program
/// with privileges (eBPF, netlink sock_diag as root) does the sums. Nothing is started and
/// `rates` stays None, as on a Mac where nettop cannot run.
#[cfg(target_os = "linux")]
pub fn start() -> Net {
    Net(Arc::default())
}

#[cfg(target_os = "macos")]
pub fn start() -> Net {
    let net = Net(Arc::default());
    let shared = net.0.clone();
    std::thread::spawn(move || {
        loop {
            if shared.lock().unwrap_or_else(|e| e.into_inner()).paused {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            let rates = measure();
            let failed = rates.is_none();
            {
                let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
                state.ok = !failed;
                // A run that was under way when the pause began measured nothing to show.
                state.rates = rates.filter(|_| !state.paused).unwrap_or_default();
            }
            if failed {
                std::thread::sleep(Duration::from_secs(10));
            }
        }
    });
    net
}

/// One nettop run: it prints totals, waits `WINDOW` seconds, prints the difference and exits.
/// Run to completion each time because nettop only flushes a pipe when its buffer fills,
/// which would deliver a long-lived stream many seconds late.
#[cfg(target_os = "macos")]
fn measure() -> Option<Rates> {
    let mut nettop = Command::new("/usr/bin/nettop");
    nettop
        .args([
            "-P",
            "-x",
            "-d",
            "-L",
            "2",
            "-J",
            "bytes_in,bytes_out",
            "-s",
        ])
        .arg(WINDOW.to_string());
    let out = with_open_stdin(&mut nettop)?;
    if !out.status.success() {
        return None;
    }
    let bytes = parse_delta(&String::from_utf8_lossy(&out.stdout))?;
    Some(
        bytes
            .into_iter()
            .map(|(pid, (i, o))| (pid, (i as f32 / WINDOW as f32, o as f32 / WINDOW as f32)))
            .collect(),
    )
}

/// Runs `command` to the end with its output captured and a stdin that stays open until it exits.
/// nettop reads stdin while it logs: from /dev/null or a closed pipe it reads end-of-file in a
/// tight loop and burns more than a whole core for as long as it runs.
#[cfg(target_os = "macos")]
fn with_open_stdin(command: &mut Command) -> Option<std::process::Output> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdin = child.stdin.take();
    let out = child.wait_with_output().ok();
    drop(stdin);
    out
}

/// The second block of `nettop -x -d -L 2` output: bytes in and out per pid during the window.
/// Each block starts with a ",bytes_in,bytes_out," header and has "name.pid,in,out," rows.
fn parse_delta(out: &str) -> Option<HashMap<Pid, (u64, u64)>> {
    let mut block = 0;
    let mut bytes: HashMap<Pid, (u64, u64)> = HashMap::new();
    for line in out.lines() {
        if line.starts_with(',') {
            block += 1;
            continue;
        }
        if block != 2 {
            continue;
        }
        // From the right: a process name may itself contain commas and dots.
        let mut fields = line.trim_end_matches(',').rsplitn(3, ',');
        let (Some(o), Some(i), Some(name)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        let (Ok(o), Ok(i)) = (o.parse::<u64>(), i.parse::<u64>()) else {
            continue;
        };
        let Some(pid) = name.rsplit_once('.').and_then(|(_, p)| p.parse().ok()) else {
            continue;
        };
        let e = bytes.entry(pid).or_default();
        e.0 += i;
        e.1 += o;
    }
    (block >= 2).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn the_program_sees_its_stdin_open_until_it_exits() {
        // cat waits on an open stdin and ends at once on a closed one. sh gives a background job
        // /dev/null for stdin, so cat gets the real one through fd 3.
        let script = "exec 3<&0; cat <&3 >/dev/null & sleep 0.3; \
                      kill -0 $! 2>/dev/null && echo open; kill $! 2>/dev/null";
        let out = with_open_stdin(Command::new("/bin/sh").args(["-c", script])).unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "open");
    }

    #[test]
    fn only_the_delta_block_counts() {
        let out = ",bytes_in,bytes_out,\nmDNSResponder.703,312065674,45305616,\napsd.576,6323,14932,\n,bytes_in,bytes_out,\nmDNSResponder.703,441,223,\nio.tailscale.ip.34217,714,1115,\nMy, App.9,10,20,\nbroken line\n";
        let bytes = parse_delta(out).unwrap();
        assert_eq!(bytes.len(), 3);
        assert_eq!(bytes[&703], (441, 223));
        assert_eq!(bytes[&34217], (714, 1115));
        assert_eq!(bytes[&9], (10, 20));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_has_no_traffic_per_process() {
        let net = start();
        assert!(net.rates().is_none());
        net.pause(true);
        net.pause(false);
        assert!(net.rates().is_none());
    }

    #[test]
    fn a_single_block_is_not_a_measurement() {
        assert!(parse_delta(",bytes_in,bytes_out,\napsd.576,6323,14932,\n").is_none());
        assert!(parse_delta("").is_none());
    }
}
