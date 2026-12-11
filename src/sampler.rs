//! The background thread that reads every process at an interval and turns counters into
//! rates. The window never waits on the kernel: it only receives finished snapshots.

use crate::net::{self, Net};
use crate::recording::{Recorder, Target};
use crate::sys::{self, Pid};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

pub struct Proc {
    pub pid: Pid,
    pub ppid: Pid,
    /// The app macOS holds responsible for this process when that is known, otherwise the
    /// parent.
    pub owner: Pid,
    pub uid: u32,
    pub user: Arc<str>,
    pub name: String,
    /// Empty when unknown.
    pub path: Arc<str>,
    pub args: Arc<[String]>,
    /// Seconds since the epoch; 0 when unknown.
    pub start: i64,
    /// Percent of one core over the last interval. None on the first sample.
    pub cpu: Option<f32>,
    pub mem: Option<u64>,
    pub threads: Option<u32>,
    /// Bytes per second.
    pub disk_read: Option<f32>,
    pub disk_write: Option<f32>,
    pub net_in: Option<f32>,
    pub net_out: Option<f32>,
    /// Another user's process: CPU and memory come from ps, the rest stays unknown.
    pub limited: bool,
    /// Only filled while a search is active.
    pub thread_names: Arc<[String]>,
    /// While a folder is being looked into: how this process uses it, None when it does not.
    pub in_folder: Option<String>,
}

pub struct Host {
    /// Percent of all cores together.
    pub cpu: Option<f32>,
    pub cores: usize,
    pub mem_used: u64,
    pub mem_total: u64,
    /// None while network traffic cannot be read.
    pub net: Option<(f32, f32)>,
}

pub struct Snapshot {
    pub procs: Vec<Proc>,
    pub host: Host,
}

/// What one process holds open right now.
pub struct Detail {
    pub pid: Pid,
    /// False for another user's process, which only root may look into.
    pub readable: bool,
    pub cwd: Option<String>,
    pub files: Vec<String>,
    pub sockets: Vec<sys::Socket>,
    /// Pipes, kqueues and the like: kind and how many.
    pub other: Vec<(&'static str, usize)>,
    pub threads: Vec<sys::Thread>,
}

pub enum Msg {
    Snapshot(Snapshot),
    Detail(Detail),
}

pub enum Ctl {
    /// The process to send a `Detail` for with every snapshot, and once right away.
    Select(Option<Pid>),
    Interval(Duration),
    ThreadNames(bool),
    /// The folder to report the use of in `Proc::in_folder`, as an absolute resolved path.
    Folder(Option<String>),
    /// Stops the snapshots, but not a recording: that is fed until it ends.
    Paused(bool),
    /// The recording to feed with every sample from now on. None ends the one under way.
    Record(Option<Box<Recorder>>),
}

/// `wake` is called after every message so the window repaints.
pub fn spawn(wake: impl Fn() + Send + 'static) -> (Sender<Ctl>, Receiver<Msg>) {
    let (ctl_tx, ctl_rx) = mpsc::channel();
    let (msg_tx, msg_rx) = mpsc::channel();
    std::thread::spawn(move || Sampler::new().run(ctl_rx, msg_tx, wake));
    (ctl_tx, msg_rx)
}

/// What stays the same for the life of a process, so it is read once.
struct Fixed {
    start: i64,
    name: String,
    path: Arc<str>,
    args: Arc<[String]>,
    owner: Option<Pid>,
}

struct Counters {
    start: i64,
    cpu_ns: u64,
    disk_read: u64,
    disk_write: u64,
}

struct Sampler {
    fixed: HashMap<Pid, Fixed>,
    counters: HashMap<Pid, Counters>,
    users: HashMap<u32, Arc<str>>,
    last: Option<Instant>,
    ticks: Option<[u32; 4]>,
    scratch: Vec<u8>,
    net: Net,
    thread_names: bool,
    folder: Option<String>,
}

impl Sampler {
    fn new() -> Self {
        Sampler {
            fixed: HashMap::new(),
            counters: HashMap::new(),
            users: HashMap::new(),
            last: None,
            ticks: None,
            scratch: vec![0; sys::arg_max()],
            net: net::start(),
            thread_names: false,
            folder: None,
        }
    }

    fn run(mut self, ctl: Receiver<Ctl>, tx: Sender<Msg>, wake: impl Fn()) {
        let mut interval = Duration::from_secs(2);
        let mut selected: Option<Pid> = None;
        let mut paused = false;
        let mut recording: Option<Box<Recorder>> = None;
        // Soon enough that the wait is not noticed, and not so soon that the rates of the
        // sample are measured over next to nothing.
        let soon = || Instant::now() + Duration::from_millis(300);
        // A rate needs two samples: take the second one soon so the table fills quickly.
        let mut wait = Duration::from_millis(600);
        loop {
            if !paused || recording.is_some() {
                let snap = self.sample();
                if let Some(rec) = &mut recording
                    && !self.feed(rec, &snap)
                {
                    recording = None;
                    self.net.pause(paused);
                }
                // A paused table stays as it is while the recording goes on.
                if !paused {
                    if tx.send(Msg::Snapshot(snap)).is_err() {
                        return;
                    }
                    if let Some(pid) = selected {
                        let _ = tx.send(Msg::Detail(detail(pid)));
                    }
                    wake();
                }
            }
            let mut deadline = Instant::now() + wait;
            wait = interval;
            // The last sample of a timed recording is taken when its time is up, not an
            // interval later.
            if let Some(left) = recording.as_ref().and_then(|r| r.remaining()) {
                deadline = deadline.min(Instant::now() + left.max(Duration::from_millis(300)));
            }
            loop {
                match ctl.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(Ctl::Select(pid)) => {
                        selected = pid;
                        if let Some(pid) = pid {
                            let _ = tx.send(Msg::Detail(detail(pid)));
                            wake();
                        }
                    }
                    Ok(Ctl::Interval(d)) => {
                        interval = d;
                        wait = d;
                    }
                    Ok(Ctl::ThreadNames(on)) => self.thread_names = on,
                    Ok(Ctl::Folder(folder)) => {
                        self.folder = folder;
                        deadline = deadline.min(soon());
                    }
                    Ok(Ctl::Paused(p)) => {
                        if paused && !p {
                            deadline = deadline.min(soon());
                        }
                        paused = p;
                        self.net.pause(p && recording.is_none());
                    }
                    Ok(Ctl::Record(rec)) => {
                        if rec.is_some() {
                            deadline = deadline.min(soon());
                            if paused {
                                // Rates since the last sample would be averages over the
                                // whole pause: the recording starts from fresh counters.
                                self.counters.clear();
                                self.last = None;
                                self.ticks = None;
                            }
                        }
                        recording = rec;
                        self.net.pause(paused && recording.is_none());
                    }
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        }
    }

    /// Hands a snapshot to the recording. False when the recording is over.
    fn feed(&self, rec: &mut Recorder, snap: &Snapshot) -> bool {
        let followed = match rec.target() {
            Target::Folder(folder) => Some(folder.clone()),
            _ => None,
        };
        // While the table looks into the same folder the answer is already in the snapshot.
        let listed = followed.is_some() && followed == self.folder;
        rec.feed(snap, |p| {
            if listed {
                p.in_folder.is_some()
            } else {
                followed.as_deref().is_some_and(|folder| {
                    folder_use(folder, p.pid, &p.path, &p.args, p.limited).is_some()
                })
            }
        })
    }

    fn sample(&mut self) -> Snapshot {
        let now = Instant::now();
        // Too short an interval turns one scheduler tick into a spike.
        let dt = self
            .last
            .map(|t| now.duration_since(t).as_secs_f64())
            .filter(|&d| d > 0.2);
        let rates = self.net.rates();

        let seen: Vec<(Pid, Option<sys::Bsd>, Option<sys::Usage>)> = sys::all_pids()
            .into_iter()
            .map(|pid| (pid, sys::bsd(pid), sys::usage(pid)))
            .collect();
        // libproc says nothing about other users' processes unless asked by root; ps is
        // allowed to tell. Neither describes kernel_task (pid 0), which is left out.
        let mut ps: HashMap<Pid, sys::PsRow> = HashMap::new();
        if seen.iter().any(|(_, b, u)| b.is_none() || u.is_none()) {
            ps = sys::ps().into_iter().map(|r| (r.pid, r)).collect();
        }

        let mut procs = Vec::with_capacity(seen.len());
        let mut counters = HashMap::with_capacity(seen.len());
        for (pid, bsd, usage) in seen {
            let row = ps.get(&pid);
            let (ppid, uid, short, start) = match (&bsd, row) {
                (Some(b), _) => (b.ppid, b.uid, b.name.clone(), b.start),
                (None, Some(r)) => (r.ppid, r.uid, base(&r.command).to_string(), 0),
                // Gone between listing and asking.
                (None, None) => continue,
            };
            // The same pid with another start time or name is another program: a recycled
            // pid, or the same process after exec.
            let stale = self
                .fixed
                .get(&pid)
                .is_none_or(|f| f.start != start || !f.name.starts_with(&short));
            if stale {
                let path = sys::path(pid)
                    .or_else(|| {
                        row.map(|r| r.command.clone())
                            .filter(|c| c.starts_with('/'))
                    })
                    .unwrap_or_default();
                // The kernel cuts names short; the executable's file name is whole.
                let name = match base(&path) {
                    full if full.len() > short.len() && full.starts_with(&short) => {
                        full.to_string()
                    }
                    _ => short.clone(),
                };
                self.fixed.insert(
                    pid,
                    Fixed {
                        start,
                        name,
                        path: path.into(),
                        args: sys::args(pid, &mut self.scratch).unwrap_or_default().into(),
                        owner: sys::responsible(pid),
                    },
                );
            }
            let fixed = &self.fixed[&pid];
            let limited = usage.is_none();
            let (cpu_ns, mem) = match (&usage, row) {
                (Some(u), _) => (Some(u.cpu_ns), Some(u.mem)),
                (None, Some(r)) => (Some(r.cpu_ns), Some(r.mem)),
                (None, None) => (None, None),
            };
            let (disk_read, disk_write) = usage
                .as_ref()
                .map_or((0, 0), |u| (u.disk_read, u.disk_write));
            let before = self.counters.get(&pid).filter(|c| c.start == start);
            let rate = |now: u64, then: fn(&Counters) -> u64| {
                Some(now.saturating_sub(then(before?)) as f64 / dt?)
            };
            let threads = if limited {
                None
            } else {
                sys::thread_count(pid)
            };
            let net = rates.as_ref().and_then(|r| r.get(&pid));
            procs.push(Proc {
                pid,
                ppid,
                owner: fixed.owner.unwrap_or(ppid),
                uid,
                user: self
                    .users
                    .entry(uid)
                    .or_insert_with(|| sys::user_name(uid).into())
                    .clone(),
                name: fixed.name.clone(),
                path: fixed.path.clone(),
                args: fixed.args.clone(),
                start,
                cpu: cpu_ns
                    .and_then(|ns| rate(ns, |c| c.cpu_ns))
                    .map(|ns_per_sec| (ns_per_sec / 1e9 * 100.0) as f32),
                mem,
                threads,
                disk_read: (!limited)
                    .then(|| rate(disk_read, |c| c.disk_read))
                    .flatten()
                    .map(|r| r as f32),
                disk_write: (!limited)
                    .then(|| rate(disk_write, |c| c.disk_write))
                    .flatten()
                    .map(|r| r as f32),
                net_in: net.map(|n| n.0),
                net_out: net.map(|n| n.1),
                limited,
                in_folder: self
                    .folder
                    .as_deref()
                    .and_then(|f| folder_use(f, pid, &fixed.path, &fixed.args, limited)),
                thread_names: if self.thread_names && !limited {
                    sys::thread_names(pid, threads.unwrap_or(8) as usize).into()
                } else {
                    Arc::default()
                },
            });
            if let Some(cpu_ns) = cpu_ns {
                counters.insert(
                    pid,
                    Counters {
                        start,
                        cpu_ns,
                        disk_read,
                        disk_write,
                    },
                );
            }
        }
        self.fixed.retain(|pid, _| counters.contains_key(pid));
        self.counters = counters;
        self.last = Some(now);

        let ticks = sys::cpu_ticks();
        let cpu = self
            .ticks
            .zip(ticks)
            .and_then(|(before, after)| sys::cpu_busy(before, after));
        self.ticks = ticks;
        let (mem_used, mem_total) = sys::memory().unwrap_or((0, 0));
        Snapshot {
            procs,
            host: Host {
                cpu,
                cores: std::thread::available_parallelism().map_or(1, |n| n.get()),
                mem_used,
                mem_total,
                net: rates.map(|r| {
                    r.values()
                        .fold((0.0, 0.0), |sum, r| (sum.0 + r.0, sum.1 + r.1))
                }),
            },
        }
    }
}

/// Whether `path` is `folder` or lies inside it.
pub fn under(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/') || folder.ends_with('/'))
}

/// How a process uses a folder, the most telling reason first.
fn folder_use(
    folder: &str,
    pid: Pid,
    path: &str,
    args: &[String],
    limited: bool,
) -> Option<String> {
    if under(path, folder) {
        return Some("runs from here".to_string());
    }
    if !limited && sys::cwd(pid).is_some_and(|cwd| under(&cwd, folder)) {
        return Some("working folder".to_string());
    }
    if !limited {
        let open = sys::fds(pid)
            .unwrap_or_default()
            .into_iter()
            .find_map(|fd| match fd {
                sys::Fd::File(file) if under(&file, folder) => Some(file),
                _ => None,
            });
        if let Some(file) = open {
            return Some(format!("has {} open", base(&file)));
        }
    }
    args.iter()
        .skip(1)
        .any(|a| under(a, folder))
        .then(|| "named on its command line".to_string())
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn detail(pid: Pid) -> Detail {
    let fds = sys::fds(pid);
    let threads = sys::threads(pid, sys::thread_count(pid).unwrap_or(8) as usize);
    let mut d = Detail {
        pid,
        readable: fds.is_some() || threads.is_some(),
        cwd: sys::cwd(pid),
        files: Vec::new(),
        sockets: Vec::new(),
        other: Vec::new(),
        threads: threads.unwrap_or_default(),
    };
    for fd in fds.unwrap_or_default() {
        match fd {
            sys::Fd::File(path) => d.files.push(path),
            sys::Fd::Socket(s) => d.sockets.push(s),
            sys::Fd::Other(kind) => match d.other.iter_mut().find(|(k, _)| *k == kind) {
                Some((_, n)) => *n += 1,
                None => d.other.push((kind, 1)),
            },
        }
    }
    d.files.sort();
    // The same file is often open more than once.
    d.files.dedup();
    d.threads.sort_by(|a, b| {
        b.cpu
            .total_cmp(&a.cpu)
            .then_with(|| b.cpu_ns.cmp(&a.cpu_ns))
    });
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn two_samples_give_rates_for_this_process() {
        let mut s = Sampler::new();
        let me = std::process::id() as Pid;
        let first = s.sample();
        let mine = first.procs.iter().find(|p| p.pid == me).expect("listed");
        assert!(mine.cpu.is_none(), "no rate from a single sample");
        assert!(!mine.limited);
        assert!(mine.path.starts_with('/'));
        assert!(!mine.args.is_empty());
        assert!(mine.mem.is_some_and(|m| m > 0));

        let t = Instant::now();
        let mut x = 0u64;
        while t.elapsed().as_millis() < 400 {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
        }
        let second = s.sample();
        let mine = second.procs.iter().find(|p| p.pid == me).expect("listed");
        let cpu = mine.cpu.expect("a rate from two samples");
        // One thread spinning: close to one core, with slack for a loaded CI runner.
        assert!(cpu > 10.0 && cpu < 400.0, "cpu {cpu}");
        assert!(mine.disk_read.is_some());
        // None when the kernel did not advance its tick counters within the 400 ms.
        assert!(second.host.cpu.is_none_or(|c| (0.0..=100.0).contains(&c)));
        assert!(second.host.mem_total > 0);
        // Processes of other users are listed too, from ps when libproc refuses.
        assert!(
            second
                .procs
                .iter()
                .any(|p| p.pid == 1 && p.name == "launchd")
        );
    }

    #[test]
    fn under_a_folder() {
        assert!(under("/a/b", "/a/b"));
        assert!(under("/a/b/c.txt", "/a/b"));
        assert!(!under("/a/bc", "/a/b"));
        assert!(!under("/a", "/a/b"));
        assert!(under("/anything", "/"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_is_found_by_the_folder_it_works_in() {
        let me = std::process::id() as Pid;
        let cwd = sys::cwd(me).unwrap();
        let mut s = Sampler::new();
        s.folder = Some(cwd);
        let snap = s.sample();
        let mine = snap.procs.iter().find(|p| p.pid == me).unwrap();
        // The test binary lives in target/ under the crate folder it runs in.
        assert_eq!(mine.in_folder.as_deref(), Some("runs from here"));
        assert!(snap.procs.iter().any(|p| p.in_folder.is_none()));
        assert_eq!(
            folder_use("/nonexistent-folder", me, "/bin/x", &[], false),
            None
        );
        assert_eq!(
            folder_use(
                "/data",
                0,
                "/bin/x",
                &["x".into(), "/data/in.csv".into()],
                true
            )
            .as_deref(),
            Some("named on its command line")
        );
    }

    #[test]
    fn detail_of_this_process_is_readable() {
        let d = detail(std::process::id() as Pid);
        assert!(d.readable);
        assert!(d.cwd.is_some());
        assert!(!d.threads.is_empty());
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "sampler_linux_tests.rs"]
mod linux_tests;
