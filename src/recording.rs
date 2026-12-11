//! Recordings: what a process, the users of a folder or everything did over a stretch of
//! time, kept in one SQLite file (`.redline`) that Redline can play back and anyone can query
//! with `sqlite3`. The format is versioned by `PRAGMA user_version`.
//!
//! Nothing here runs on the window's thread: the sampler thread turns each snapshot into a
//! `Frame`, the writer thread stores it, and the reader thread answers the viewer.

use crate::sampler::{Host, Proc, Snapshot};
use crate::sys::{self, Fd, Pid};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FORMAT: &str = "redline-recording";
/// Bumped with every change to the schema. A reader refuses a newer file and never rewrites
/// an older one.
pub const SCHEMA_VERSION: i32 = 1;
pub const EXTENSION: &str = "redline";

const SCHEMA: &str = "
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE process(
    id INTEGER PRIMARY KEY,
    pid INTEGER NOT NULL,
    start INTEGER NOT NULL,
    ppid INTEGER NOT NULL,
    owner INTEGER NOT NULL,
    uid INTEGER NOT NULL,
    user TEXT NOT NULL,
    name TEXT NOT NULL,
    path TEXT NOT NULL,
    args TEXT,
    UNIQUE(pid, start)
);
CREATE TABLE sample(
    id INTEGER PRIMARY KEY,
    t REAL NOT NULL,
    cpu REAL,
    mem_used INTEGER NOT NULL,
    net_in REAL,
    net_out REAL
);
CREATE TABLE usage(
    sample_id INTEGER NOT NULL REFERENCES sample(id),
    process_id INTEGER NOT NULL REFERENCES process(id),
    cpu REAL,
    mem INTEGER,
    threads INTEGER,
    disk_read REAL,
    disk_write REAL,
    net_in REAL,
    net_out REAL,
    PRIMARY KEY(sample_id, process_id)
) WITHOUT ROWID;
CREATE TABLE event(
    t REAL NOT NULL,
    process_id INTEGER NOT NULL REFERENCES process(id),
    kind TEXT NOT NULL,
    detail TEXT NOT NULL
);
CREATE INDEX sample_by_time ON sample(t);
CREATE INDEX usage_by_process ON usage(process_id, sample_id);
CREATE INDEX event_by_process ON event(process_id, t);
CREATE INDEX event_by_time ON event(t);
";

/// A pid is handed out again after its process exits; with the start time it names one
/// process for good.
pub type Key = (Pid, i64);

fn key(p: &Proc) -> Key {
    (p.pid, p.start)
}

/// What a recording follows.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    All,
    /// This process and everything it starts.
    Process {
        pid: Pid,
        start: i64,
        name: String,
    },
    /// The processes using this folder, as an absolute resolved path.
    Folder(String),
}

impl Target {
    fn scope(&self) -> &'static str {
        match self {
            Target::All => "all",
            Target::Process { .. } => "process",
            Target::Folder(_) => "folder",
        }
    }

    /// The `target` value in `meta`: pid and name, or the folder.
    fn meta(&self) -> String {
        match self {
            Target::All => String::new(),
            Target::Process { pid, name, .. } => format!("{pid} {name}"),
            Target::Folder(folder) => folder.clone(),
        }
    }

    /// For the banner and the status bar.
    pub fn label(&self) -> String {
        match self {
            Target::All => "Everything".to_string(),
            Target::Process { pid, name, .. } => format!("{name} (PID {pid}) and its children"),
            Target::Folder(folder) => format!("Processes using {folder}"),
        }
    }

    /// The part of the suggested file name that says what was recorded.
    fn file_stem(&self) -> &str {
        match self {
            Target::All => "everything",
            Target::Process { name, .. } => name,
            Target::Folder(folder) => folder
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(""),
        }
    }
}

/// What the user chose in the Record dialog.
#[derive(Clone, Debug)]
pub struct Options {
    pub path: PathBuf,
    pub target: Target,
    /// None: until stopped.
    pub limit: Option<Duration>,
    /// Command lines often carry tokens, and a recording is made to be shared.
    pub command_lines: bool,
    pub interval: Duration,
}

/// `<name>-<YYYY-MM-DD-HHMM>.redline`. `local` is the local time as `sys::local_time` writes
/// it: "2026-12-11 14:03:55".
pub fn default_file_name(target: &Target, local: &str) -> String {
    let name: String = target
        .file_stem()
        .chars()
        .map(|c| match c {
            '/' | ':' | '\\' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .collect();
    // A leading dot would hide the file in Finder.
    let name = name.trim().trim_start_matches('.');
    let name = if name.is_empty() { "recording" } else { name };
    let (date, time) = local.split_once(' ').unwrap_or((local, ""));
    let hhmm: String = time.chars().filter(char::is_ascii_digit).take(4).collect();
    format!("{name}-{date}-{hhmm}.{EXTENSION}")
}

/// Where the save dialog starts: `~/Documents/Redline`.
pub fn default_dir(home: &Path) -> PathBuf {
    home.join("Documents").join("Redline")
}

// MARK: from snapshot to frame

/// Usage of one process in one sample. None where Redline has no value.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub cpu: Option<f32>,
    pub mem: Option<u64>,
    pub threads: Option<u32>,
    pub disk_read: Option<f32>,
    pub disk_write: Option<f32>,
    pub net_in: Option<f32>,
    pub net_out: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProcRow {
    pub key: Key,
    pub ppid: Pid,
    pub owner: Pid,
    pub uid: u32,
    pub user: Arc<str>,
    pub name: String,
    pub path: Arc<str>,
    /// None unless command lines were asked for.
    pub args: Option<String>,
    pub usage: Usage,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    /// Seconds since the epoch.
    pub t: f64,
    pub key: Key,
    pub kind: &'static str,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HostRow {
    pub cpu: Option<f32>,
    pub cores: usize,
    pub mem_used: u64,
    pub mem_total: u64,
    pub net: Option<(f32, f32)>,
}

/// One sample as it goes into the file: host totals, the processes in scope, and what
/// happened since the sample before.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub t: f64,
    pub host: HostRow,
    pub procs: Vec<ProcRow>,
    pub events: Vec<Event>,
    /// The recorded process and all its children are gone: nothing is left to record.
    pub done: bool,
}

/// The processes a recording of `root` covers: the root, everything already covered that is
/// still alive, and every process whose chain of parents reaches one of those. `members` is
/// the answer of the sample before, which keeps a child in after its parent has exited and
/// launchd has adopted it.
pub fn tree_scope(procs: &[Proc], root: Key, members: &HashSet<Key>) -> HashSet<Key> {
    let by_pid: HashMap<Pid, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let anchored = |p: &Proc| key(p) == root || members.contains(&key(p));
    let mut known: HashMap<Pid, bool> = HashMap::new();
    for p in procs {
        let mut chain: Vec<Pid> = Vec::new();
        let mut at = Some(p);
        let inside = loop {
            let Some(q) = at else { break false };
            if let Some(&answer) = known.get(&q.pid) {
                break answer;
            }
            if anchored(q) {
                break true;
            }
            // Parentage read while processes come and go can form a loop.
            if chain.contains(&q.pid) || chain.len() > 64 {
                break false;
            }
            chain.push(q.pid);
            at = by_pid.get(&q.ppid).copied();
        };
        for pid in chain {
            known.insert(pid, inside);
        }
        known.insert(p.pid, inside);
    }
    procs
        .iter()
        .filter(|p| known.get(&p.pid).copied().unwrap_or(false))
        .map(key)
        .collect()
}

/// A file or socket as an event names it: whether it is a socket, and the path or
/// "tcp 10.0.0.2:51234 → 140.82.121.4:443". None for what says nothing: pipes, kqueues and
/// sockets that are not bound or connected to anything.
fn describe_fd(fd: &Fd) -> Option<(bool, String)> {
    match fd {
        Fd::File(path) => Some((false, path.clone())),
        Fd::Socket(s) => {
            let unbound = s.local.is_empty() || s.local == "*:0";
            if unbound && s.remote.is_empty() {
                return None;
            }
            let proto = s.proto.to_lowercase();
            Some((
                true,
                if s.remote.is_empty() {
                    // The state of a connection changes while it stays the same socket, so
                    // only the one state that never changes is part of the name.
                    let listening = if s.state == "listening" {
                        " (listening)"
                    } else {
                        ""
                    };
                    format!("{proto} {}{listening}", s.local)
                } else if unbound {
                    format!("{proto} → {}", s.remote)
                } else {
                    format!("{proto} {} → {}", s.local, s.remote)
                },
            ))
        }
        Fd::Other(_) => None,
    }
}

/// What a process closed and opened between two readings of its descriptors, as event kind
/// and detail: closes first, each in order of name. The same file open twice counts once.
pub fn diff_fds(before: &[Fd], after: &[Fd]) -> Vec<(&'static str, String)> {
    let set =
        |fds: &[Fd]| -> BTreeSet<(bool, String)> { fds.iter().filter_map(describe_fd).collect() };
    let (before, after) = (set(before), set(after));
    let closed = before.difference(&after).map(|(socket, what)| {
        let kind = if *socket {
            "socket_close"
        } else {
            "file_close"
        };
        (kind, what.clone())
    });
    let opened = after.difference(&before).map(|(socket, what)| {
        let kind = if *socket { "socket_open" } else { "file_open" };
        (kind, what.clone())
    });
    closed.chain(opened).collect()
}

/// Turns snapshots into frames: which processes are in scope, which came and went, and for a
/// recorded process tree what each opened and closed.
pub struct Tracker {
    target: Target,
    command_lines: bool,
    /// Every process in the last snapshot; None before the first.
    alive: Option<HashSet<Key>>,
    /// The processes in scope in the last snapshot.
    scope: HashSet<Key>,
    fds: HashMap<Key, Vec<Fd>>,
}

impl Tracker {
    pub fn new(target: Target, command_lines: bool) -> Tracker {
        Tracker {
            target,
            command_lines,
            alive: None,
            scope: HashSet::new(),
            fds: HashMap::new(),
        }
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    /// `uses_folder` is only asked for a folder recording, `fds` only for a process tree:
    /// for everything it would be thousands of system calls per sample.
    pub fn frame(
        &mut self,
        snap: &Snapshot,
        t: f64,
        uses_folder: impl Fn(&Proc) -> bool,
        fds: impl Fn(Pid) -> Option<Vec<Fd>>,
    ) -> Frame {
        let alive: HashSet<Key> = snap.procs.iter().map(key).collect();
        let tree = matches!(self.target, Target::Process { .. });
        let scope: HashSet<Key> = match &self.target {
            Target::All => alive.clone(),
            Target::Process { pid, start, .. } => {
                tree_scope(&snap.procs, (*pid, *start), &self.scope)
            }
            Target::Folder(_) => snap
                .procs
                .iter()
                .filter(|p| uses_folder(p))
                .map(key)
                .collect(),
        };

        let mut events = Vec::new();
        let mut gone: Vec<Key> = self
            .scope
            .iter()
            .filter(|k| !alive.contains(k))
            .copied()
            .collect();
        gone.sort_unstable();
        for key in gone {
            events.push(Event {
                t,
                key,
                kind: "exit",
                detail: String::new(),
            });
        }

        let mut procs = Vec::with_capacity(scope.len());
        for p in snap.procs.iter().filter(|p| scope.contains(&key(p))) {
            let key = key(p);
            // What was already running when the recording began did not start during it.
            let new = self.alive.as_ref().is_some_and(|b| !b.contains(&key));
            if new {
                events.push(Event {
                    t,
                    key,
                    kind: "start",
                    detail: p.path.to_string(),
                });
            }
            // Another user's process cannot be looked into: it is skipped without a word.
            if tree
                && !p.limited
                && let Some(now) = fds(p.pid)
            {
                // The first reading of a process that was already running is what it had
                // open before: nothing it did during the recording.
                let before = match self.fds.get(&key) {
                    Some(before) => Some(before.as_slice()),
                    None if new => Some(&[][..]),
                    None => None,
                };
                if let Some(before) = before {
                    events.extend(
                        diff_fds(before, &now)
                            .into_iter()
                            .map(|(kind, detail)| Event {
                                t,
                                key,
                                kind,
                                detail,
                            }),
                    );
                }
                self.fds.insert(key, now);
            }
            procs.push(ProcRow {
                key,
                ppid: p.ppid,
                owner: p.owner,
                uid: p.uid,
                user: p.user.clone(),
                name: p.name.clone(),
                path: p.path.clone(),
                args: self.command_lines.then(|| p.args.join(" ")),
                usage: Usage {
                    cpu: p.cpu,
                    mem: p.mem,
                    threads: p.threads,
                    disk_read: p.disk_read,
                    disk_write: p.disk_write,
                    net_in: p.net_in,
                    net_out: p.net_out,
                },
            });
        }
        self.fds.retain(|key, _| scope.contains(key));
        self.alive = Some(alive);
        self.scope = scope;
        Frame {
            t,
            host: HostRow {
                cpu: snap.host.cpu,
                cores: snap.host.cores,
                mem_used: snap.host.mem_used,
                mem_total: snap.host.mem_total,
                net: snap.host.net,
            },
            done: tree && procs.is_empty(),
            procs,
            events,
        }
    }
}

// MARK: writing

/// Why a recording ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    Stopped,
    TimeUp,
    TargetGone,
}

/// What the writer thread tells the window.
#[derive(Debug)]
pub enum Status {
    Progress {
        samples: u64,
        bytes: u64,
    },
    Done {
        samples: u64,
        bytes: u64,
        why: End,
    },
    /// The disk write failed: recording has stopped.
    Failed(String),
}

enum ToWriter {
    Frame(Frame),
    End(End),
}

/// The sampler thread's end of a recording: it is fed every snapshot and passes on what is
/// in scope.
pub struct Recorder {
    tx: Sender<ToWriter>,
    tracker: Tracker,
    began: Instant,
    limit: Option<Duration>,
}

impl Recorder {
    pub fn target(&self) -> &Target {
        self.tracker.target()
    }

    /// How long the recording still has to run. None: until stopped.
    pub fn remaining(&self) -> Option<Duration> {
        self.limit.map(|l| l.saturating_sub(self.began.elapsed()))
    }

    /// False when the recording is over: its time is up, its process tree is gone, or the
    /// writer gave up.
    pub fn feed(&mut self, snap: &Snapshot, uses_folder: impl Fn(&Proc) -> bool) -> bool {
        let frame = self.tracker.frame(snap, unix_now(), uses_folder, sys::fds);
        let done = frame.done;
        if self.tx.send(ToWriter::Frame(frame)).is_err() {
            return false;
        }
        let end = if done {
            Some(End::TargetGone)
        } else if self.limit.is_some_and(|l| self.began.elapsed() >= l) {
            Some(End::TimeUp)
        } else {
            None
        };
        if let Some(end) = end {
            let _ = self.tx.send(ToWriter::End(end));
        }
        end.is_none()
    }
}

/// Starts the writer thread for a new recording. The `Recorder` goes to the sampler thread;
/// dropping it ends the recording. `wake` is called after every status.
pub fn start(opts: Options, wake: impl Fn() + Send + 'static) -> (Recorder, Receiver<Status>) {
    let (tx, rx) = mpsc::channel::<ToWriter>();
    let (status_tx, status_rx) = mpsc::channel();
    let recorder = Recorder {
        tx,
        tracker: Tracker::new(opts.target.clone(), opts.command_lines),
        began: Instant::now(),
        limit: opts.limit,
    };
    std::thread::spawn(move || {
        let size = |path: &Path| std::fs::metadata(path).map_or(0, |m| m.len());
        let result = (|| -> Result<(u64, End), String> {
            let mut writer = Writer::create(&opts, unix_now() as i64)?;
            let mut why = End::Stopped;
            for msg in rx {
                match msg {
                    ToWriter::Frame(frame) => {
                        writer.write(&frame)?;
                        let _ = status_tx.send(Status::Progress {
                            samples: writer.samples,
                            bytes: size(&opts.path),
                        });
                        wake();
                    }
                    ToWriter::End(end) => {
                        why = end;
                        break;
                    }
                }
            }
            let samples = writer.samples;
            writer.finish(unix_now() as i64)?;
            Ok((samples, why))
        })();
        let _ = status_tx.send(match result {
            Ok((samples, why)) => Status::Done {
                samples,
                bytes: size(&opts.path),
                why,
            },
            Err(e) => Status::Failed(e),
        });
        wake();
    });
    (recorder, status_rx)
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn db_error(e: rusqlite::Error) -> String {
    e.to_string()
}

pub struct Writer {
    conn: Connection,
    /// The row of every process written so far, with the name it was written under.
    ids: HashMap<Key, (i64, String)>,
    pub samples: u64,
}

impl Writer {
    /// A new, empty recording at `opts.path`, replacing what is there: the save dialog has
    /// asked.
    pub fn create(opts: &Options, started: i64) -> Result<Writer, String> {
        if let Some(dir) = opts.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        match std::fs::remove_file(&opts.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{}: {e}", opts.path.display()));
            }
            _ => {}
        }
        let conn = Connection::open(&opts.path).map_err(db_error)?;
        (|| -> rusqlite::Result<()> {
            // Not WAL: a recording is one file, also while it is being written.
            conn.pragma_update_and_check(None, "journal_mode", "DELETE", |_| Ok(()))?;
            conn.execute_batch(SCHEMA)?;
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            let mut put = conn.prepare("INSERT INTO meta(key, value) VALUES(?1, ?2)")?;
            let target_start = match &opts.target {
                Target::Process { start, .. } => start.to_string(),
                _ => String::new(),
            };
            for (key, value) in [
                ("format", FORMAT.to_string()),
                ("redline_version", env!("CARGO_PKG_VERSION").to_string()),
                ("started", started.to_string()),
                // Kept up with every sample, so a recording cut short still says when.
                ("ended", started.to_string()),
                ("interval_ms", opts.interval.as_millis().to_string()),
                ("scope", opts.target.scope().to_string()),
                ("target", opts.target.meta()),
                ("target_start", target_start),
                ("host_mem_total", "0".to_string()),
                ("host_cores", "0".to_string()),
                (
                    "with_command_lines",
                    if opts.command_lines { "1" } else { "0" }.to_string(),
                ),
            ] {
                put.execute(params![key, value])?;
            }
            Ok(())
        })()
        .map_err(db_error)?;
        Ok(Writer {
            conn,
            ids: HashMap::new(),
            samples: 0,
        })
    }

    /// Stores one sample, all of it or nothing.
    pub fn write(&mut self, frame: &Frame) -> Result<(), String> {
        let first = self.samples == 0;
        let tx = self.conn.transaction().map_err(db_error)?;
        (|| -> rusqlite::Result<()> {
            tx.prepare_cached(
                "INSERT INTO sample(t, cpu, mem_used, net_in, net_out) VALUES(?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![
                frame.t,
                frame.host.cpu,
                frame.host.mem_used as i64,
                frame.host.net.map(|n| n.0),
                frame.host.net.map(|n| n.1),
            ])?;
            let sample = tx.last_insert_rowid();
            let mut set = tx.prepare_cached("UPDATE meta SET value = ?2 WHERE key = ?1")?;
            set.execute(params!["ended", (frame.t.ceil() as i64).to_string()])?;
            if first {
                set.execute(params!["host_mem_total", frame.host.mem_total.to_string()])?;
                set.execute(params!["host_cores", frame.host.cores.to_string()])?;
            }

            let mut add = tx.prepare_cached(
                "INSERT INTO process(pid, start, ppid, owner, uid, user, name, path, args)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            // The same process under another name is the program it turned into with exec.
            let mut rename = tx.prepare_cached(
                "UPDATE process SET name = ?2, path = ?3, args = ?4 WHERE id = ?1",
            )?;
            let mut usage = tx.prepare_cached(
                "INSERT INTO usage(sample_id, process_id, cpu, mem, threads, disk_read,
                                   disk_write, net_in, net_out)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for p in &frame.procs {
                let id = match self.ids.get_mut(&p.key) {
                    Some((id, name)) => {
                        if *name != p.name {
                            rename.execute(params![*id, p.name, &*p.path, p.args])?;
                            name.clone_from(&p.name);
                        }
                        *id
                    }
                    None => {
                        add.execute(params![
                            p.key.0, p.key.1, p.ppid, p.owner, p.uid, &*p.user, p.name, &*p.path,
                            p.args
                        ])?;
                        let id = tx.last_insert_rowid();
                        self.ids.insert(p.key, (id, p.name.clone()));
                        id
                    }
                };
                let u = &p.usage;
                usage.execute(params![
                    sample,
                    id,
                    u.cpu,
                    u.mem.map(|m| m as i64),
                    u.threads,
                    u.disk_read,
                    u.disk_write,
                    u.net_in,
                    u.net_out
                ])?;
            }
            let mut event = tx.prepare_cached(
                "INSERT INTO event(t, process_id, kind, detail) VALUES(?1, ?2, ?3, ?4)",
            )?;
            for e in &frame.events {
                // Every event is about a process that was in scope in this sample or an
                // earlier one, so it has a row.
                if let Some((id, _)) = self.ids.get(&e.key) {
                    event.execute(params![e.t, id, e.kind, e.detail])?;
                }
            }
            Ok(())
        })()
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        self.samples += 1;
        Ok(())
    }

    /// Writes when the recording ended and closes the file.
    pub fn finish(self, ended: i64) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE meta SET value = ?1 WHERE key = 'ended'",
                params![ended.to_string()],
            )
            .map_err(db_error)?;
        self.conn.close().map_err(|(_, e)| db_error(e))
    }
}

// MARK: reading

#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub path: PathBuf,
    pub target: Target,
    /// Seconds since the epoch.
    pub started: i64,
    pub ended: i64,
    pub interval_ms: u64,
    pub mem_total: u64,
    pub cores: usize,
    pub command_lines: bool,
    pub redline_version: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SampleRow {
    pub id: i64,
    pub t: f64,
    pub cpu: Option<f32>,
    pub mem_used: u64,
    pub net: Option<(f32, f32)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProcessRow {
    pub id: i64,
    pub key: Key,
    pub ppid: Pid,
    pub owner: Pid,
    pub uid: u32,
    pub user: Arc<str>,
    pub name: String,
    pub path: Arc<str>,
    /// Empty unless command lines were recorded.
    pub args: Arc<[String]>,
}

/// What the viewer reads once when a recording opens.
pub struct Index {
    pub info: Info,
    /// In order of time.
    pub samples: Vec<SampleRow>,
    by_id: HashMap<i64, usize>,
    /// What the timeline draws, one value per sample: the host's CPU, or for a recorded
    /// process tree or folder the CPU of the recorded processes together.
    pub series: Vec<Option<f32>>,
    pub processes: HashMap<i64, ProcessRow>,
    pub events: u64,
}

/// The processes of one sample, shaped like a live snapshot so the table can show it.
pub struct Moment {
    pub snap: Snapshot,
    /// For each process of the snapshot its row in the `process` table.
    pub ids: Vec<i64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Point {
    /// Index into `Index::samples`.
    pub sample: usize,
    pub usage: Usage,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EventRow {
    pub t: f64,
    pub kind: String,
    pub detail: String,
}

/// One process over the whole recording.
pub struct History {
    pub process: i64,
    pub points: Vec<Point>,
    pub events: Vec<EventRow>,
}

pub struct Reader {
    conn: Connection,
    path: PathBuf,
}

impl Reader {
    /// Opens a recording to read. The file is never changed, with one exception: a recording
    /// whose writer died in the middle of a sample is first put back to its last whole
    /// sample, which SQLite does from the journal left next to it.
    pub fn open(path: &Path) -> Result<Reader, String> {
        if !path.is_file() {
            return Err(format!("{} is not a file", path.display()));
        }
        let not_ours = || format!("{} is not a Redline recording", path.display());
        let read_only = || {
            Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
        };
        let version =
            |conn: &Connection| conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0));
        let mut conn = read_only().map_err(|_| not_ours())?;
        let version = match version(&conn) {
            Ok(v) => v,
            Err(first) => {
                let mut journal = path.as_os_str().to_owned();
                journal.push("-journal");
                if !Path::new(&journal).exists() {
                    return Err(match first.sqlite_error_code() {
                        Some(rusqlite::ErrorCode::NotADatabase) => not_ours(),
                        _ => format!("{}: {first}", path.display()),
                    });
                }
                drop(conn);
                Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
                    .and_then(|c| version(&c))
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                conn = read_only().map_err(db_error)?;
                version(&conn).map_err(db_error)?
            }
        };
        if version > SCHEMA_VERSION {
            return Err(format!(
                "{} was made by a newer Redline (format {version}); this one reads up to format {SCHEMA_VERSION}. Update Redline to open it.",
                path.display()
            ));
        }
        // The file may come from anyone: nothing in its schema is to be run.
        let _ = conn.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA,
            false,
        );
        let reader = Reader {
            conn,
            path: path.to_path_buf(),
        };
        if version < 1 || reader.meta("format").as_deref() != Some(FORMAT) {
            return Err(not_ours());
        }
        Ok(reader)
    }

    fn meta(&self, key: &str) -> Option<String> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    pub fn index(&self) -> Result<Index, String> {
        self.index_inner().map_err(db_error)
    }

    fn index_inner(&self) -> rusqlite::Result<Index> {
        let samples: Vec<SampleRow> = self
            .conn
            .prepare("SELECT id, t, cpu, mem_used, net_in, net_out FROM sample ORDER BY t, id")?
            .query_map([], |r| {
                Ok(SampleRow {
                    id: r.get(0)?,
                    t: r.get(1)?,
                    cpu: r.get(2)?,
                    mem_used: r.get::<_, i64>(3)?.max(0) as u64,
                    net: r.get::<_, Option<f32>>(4)?.zip(r.get::<_, Option<f32>>(5)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let by_id: HashMap<i64, usize> =
            samples.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
        let processes: HashMap<i64, ProcessRow> = self
            .conn
            .prepare(
                "SELECT id, pid, start, ppid, owner, uid, user, name, path, args FROM process",
            )?
            .query_map([], |r| {
                let args: Option<String> = r.get(9)?;
                Ok(ProcessRow {
                    id: r.get(0)?,
                    key: (r.get(1)?, r.get(2)?),
                    ppid: r.get(3)?,
                    owner: r.get(4)?,
                    uid: r.get(5)?,
                    user: r.get::<_, String>(6)?.into(),
                    name: r.get(7)?,
                    path: r.get::<_, String>(8)?.into(),
                    // Stored as one line; the words are close enough to the arguments for
                    // searching and describing.
                    args: args
                        .map(|a| a.split(' ').map(str::to_string).collect())
                        .unwrap_or_default(),
                })
            })?
            .map(|row| row.map(|p| (p.id, p)))
            .collect::<rusqlite::Result<_>>()?;

        let number = |key: &str| self.meta(key).and_then(|v| v.parse::<i64>().ok());
        let target = match self.meta("scope").as_deref() {
            Some("process") => {
                let text = self.meta("target").unwrap_or_default();
                let (pid, name) = text.split_once(' ').unwrap_or((&text, ""));
                Target::Process {
                    pid: pid.parse().unwrap_or(0),
                    start: number("target_start").unwrap_or(0),
                    name: name.to_string(),
                }
            }
            Some("folder") => Target::Folder(self.meta("target").unwrap_or_default()),
            _ => Target::All,
        };
        let first = samples.first().map(|s| s.t as i64);
        let last = samples.last().map(|s| s.t.ceil() as i64);
        let started = number("started").or(first).unwrap_or(0);
        // A recording cut short has no end written, or one older than its last sample.
        let ended = number("ended")
            .unwrap_or(started)
            .max(last.unwrap_or(started));

        let mut series: Vec<Option<f32>> = samples.iter().map(|s| s.cpu).collect();
        if target != Target::All {
            series.fill(None);
            let mut sums = self
                .conn
                .prepare("SELECT sample_id, SUM(cpu) FROM usage GROUP BY sample_id")?;
            let mut rows = sums.query([])?;
            while let Some(r) = rows.next()? {
                if let Some(&i) = by_id.get(&r.get::<_, i64>(0)?) {
                    series[i] = r.get(1)?;
                }
            }
        }
        let events: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM event", [], |r| r.get(0))?;
        Ok(Index {
            info: Info {
                path: self.path.clone(),
                target,
                started,
                ended,
                interval_ms: number("interval_ms").unwrap_or(0).max(0) as u64,
                mem_total: number("host_mem_total").unwrap_or(0).max(0) as u64,
                cores: number("host_cores").unwrap_or(0).max(0) as usize,
                command_lines: self.meta("with_command_lines").as_deref() == Some("1"),
                redline_version: self.meta("redline_version").unwrap_or_default(),
            },
            samples,
            by_id,
            series,
            processes,
            events: events.max(0) as u64,
        })
    }

    /// The processes at one sample. None when there is no such sample.
    pub fn moment(&self, index: &Index, sample: usize) -> Result<Option<Moment>, String> {
        let Some(row) = index.samples.get(sample) else {
            return Ok(None);
        };
        let mut ids = Vec::new();
        let mut procs = Vec::new();
        (|| -> rusqlite::Result<()> {
            let mut usage = self.conn.prepare_cached(
                "SELECT process_id, cpu, mem, threads, disk_read, disk_write, net_in, net_out
                 FROM usage WHERE sample_id = ?1",
            )?;
            let mut rows = usage.query([row.id])?;
            while let Some(r) = rows.next()? {
                let id: i64 = r.get(0)?;
                let Some(p) = index.processes.get(&id) else {
                    continue;
                };
                let threads: Option<u32> = r.get(3)?;
                ids.push(id);
                procs.push(Proc {
                    pid: p.key.0,
                    ppid: p.ppid,
                    owner: p.owner,
                    uid: p.uid,
                    user: p.user.clone(),
                    name: p.name.clone(),
                    path: p.path.clone(),
                    args: p.args.clone(),
                    start: p.key.1,
                    cpu: r.get(1)?,
                    mem: r.get::<_, Option<i64>>(2)?.map(|m| m.max(0) as u64),
                    threads,
                    disk_read: r.get(4)?,
                    disk_write: r.get(5)?,
                    net_in: r.get(6)?,
                    net_out: r.get(7)?,
                    // What Redline could not look into, it recorded no threads for.
                    limited: threads.is_none(),
                    thread_names: Arc::default(),
                    in_folder: None,
                });
            }
            Ok(())
        })()
        .map_err(db_error)?;
        Ok(Some(Moment {
            snap: Snapshot {
                procs,
                host: Host {
                    cpu: row.cpu,
                    cores: index.info.cores.max(1),
                    mem_used: row.mem_used,
                    mem_total: index.info.mem_total,
                    net: row.net,
                },
            },
            ids,
        }))
    }

    /// One process over the whole recording: its usage in every sample it is in, and its
    /// events.
    pub fn history(&self, index: &Index, process: i64) -> Result<History, String> {
        (|| -> rusqlite::Result<History> {
            let mut points = Vec::new();
            let mut usage = self.conn.prepare_cached(
                "SELECT sample_id, cpu, mem, threads, disk_read, disk_write, net_in, net_out
                 FROM usage WHERE process_id = ?1",
            )?;
            let mut rows = usage.query([process])?;
            while let Some(r) = rows.next()? {
                let Some(&sample) = index.by_id.get(&r.get::<_, i64>(0)?) else {
                    continue;
                };
                points.push(Point {
                    sample,
                    usage: Usage {
                        cpu: r.get(1)?,
                        mem: r.get::<_, Option<i64>>(2)?.map(|m| m.max(0) as u64),
                        threads: r.get(3)?,
                        disk_read: r.get(4)?,
                        disk_write: r.get(5)?,
                        net_in: r.get(6)?,
                        net_out: r.get(7)?,
                    },
                });
            }
            points.sort_by_key(|p| p.sample);
            let events = self
                .conn
                .prepare_cached(
                    "SELECT t, kind, detail FROM event WHERE process_id = ?1 ORDER BY t, rowid",
                )?
                .query_map([process], |r| {
                    Ok(EventRow {
                        t: r.get(0)?,
                        kind: r.get(1)?,
                        detail: r.get(2)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(History {
                process,
                points,
                events,
            })
        })()
        .map_err(db_error)
    }
}

/// What the viewer asks the reader thread for.
pub enum Request {
    Moment(usize),
    History(i64),
}

pub enum Loaded {
    Index(Arc<Index>),
    Moment(Moment),
    History(History),
    /// The file could not be opened or read.
    Failed(String),
}

/// Opens a recording on its own thread. The index comes first; after that every request is
/// answered, except that of several waiting requests of a kind only the last is: the cursor
/// has moved on from the others.
pub fn open(
    path: PathBuf,
    wake: impl Fn() + Send + 'static,
) -> (Sender<Request>, Receiver<Loaded>) {
    let (req_tx, req_rx) = mpsc::channel::<Request>();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let opened = Reader::open(&path).and_then(|r| Ok((r.index()?, r)));
        let (index, reader) = match opened {
            Ok((index, reader)) => (Arc::new(index), reader),
            Err(e) => {
                let _ = tx.send(Loaded::Failed(e));
                wake();
                return;
            }
        };
        let _ = tx.send(Loaded::Index(index.clone()));
        wake();
        while let Ok(first) = req_rx.recv() {
            let (mut moment, mut history) = (None, None);
            for req in std::iter::once(first).chain(req_rx.try_iter()) {
                match req {
                    Request::Moment(sample) => moment = Some(sample),
                    Request::History(process) => history = Some(process),
                }
            }
            let mut answers = Vec::new();
            if let Some(sample) = moment {
                answers.push(match reader.moment(&index, sample) {
                    Ok(Some(m)) => Loaded::Moment(m),
                    Ok(None) => continue,
                    Err(e) => Loaded::Failed(e),
                });
            }
            if let Some(process) = history {
                answers.push(match reader.history(&index, process) {
                    Ok(h) => Loaded::History(h),
                    Err(e) => Loaded::Failed(e),
                });
            }
            for answer in answers {
                if tx.send(answer).is_err() {
                    return;
                }
            }
            wake();
        }
    });
    (req_tx, rx)
}

// MARK: export

/// One CSV field as RFC 4180 wants it, quoted when it holds a comma, a quote or a line
/// break. A field a spreadsheet would run as a formula gets a `'` in front.
pub fn csv_field(text: &str) -> String {
    let guarded = text.starts_with(['=', '+', '-', '@', '\t', '\r']);
    let quoted = text.contains([',', '"', '\n', '\r']);
    let mut out = String::with_capacity(text.len() + 3);
    if quoted {
        out.push('"');
    }
    if guarded {
        out.push('\'');
    }
    if quoted {
        out.push_str(&text.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(text);
    }
    out
}

fn csv_line(fields: &[String]) -> String {
    let fields: Vec<String> = fields.iter().map(|f| csv_field(f)).collect();
    format!("{}\r\n", fields.join(","))
}

/// A JSON string, quotes included.
pub fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A number or NULL from the database as text: empty for CSV, `null` for JSON.
fn number(value: rusqlite::types::ValueRef, null: &str) -> String {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) if f.is_finite() => f.to_string(),
        _ => null.to_string(),
    }
}

const USAGE_COLUMNS: [&str; 7] = [
    "cpu",
    "mem",
    "threads",
    "disk_read",
    "disk_write",
    "net_in",
    "net_out",
];

const EXPORT_USAGE: &str =
    "SELECT u.sample_id, s.t, p.pid, p.start, p.name, p.user, p.path, u.cpu, u.mem, u.threads,
            u.disk_read, u.disk_write, u.net_in, u.net_out
     FROM usage u JOIN sample s ON s.id = u.sample_id JOIN process p ON p.id = u.process_id
     ORDER BY s.t, u.sample_id, u.process_id";

fn io_error(out: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", out.display())
}

/// One row per sample and process, with a header. Returns the number of rows.
pub fn export_csv(recording: &Path, out: &Path) -> Result<u64, String> {
    let reader = Reader::open(recording)?;
    let file = std::fs::File::create(out).map_err(io_error(out))?;
    let mut w = std::io::BufWriter::new(file);
    let mut header: Vec<String> = ["sample", "t", "pid", "start", "name", "user", "path"]
        .map(String::from)
        .to_vec();
    header.extend(USAGE_COLUMNS.map(String::from));
    w.write_all(csv_line(&header).as_bytes())
        .map_err(io_error(out))?;
    let mut rows_written = 0;
    let mut stmt = reader.conn.prepare(EXPORT_USAGE).map_err(db_error)?;
    let mut rows = stmt.query([]).map_err(db_error)?;
    while let Some(r) = rows.next().map_err(db_error)? {
        let mut fields = Vec::with_capacity(14);
        for i in 0..14 {
            let value = r.get_ref(i).map_err(db_error)?;
            fields.push(match value {
                rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
                other => number(other, ""),
            });
        }
        w.write_all(csv_line(&fields).as_bytes())
            .map_err(io_error(out))?;
        rows_written += 1;
    }
    w.flush().map_err(io_error(out))?;
    Ok(rows_written)
}

/// One object per sample with its `processes`, then one object per event. Returns the number
/// of lines.
pub fn export_jsonl(recording: &Path, out: &Path) -> Result<u64, String> {
    let reader = Reader::open(recording)?;
    let index = reader.index()?;
    let file = std::fs::File::create(out).map_err(io_error(out))?;
    let mut w = std::io::BufWriter::new(file);
    let float = |v: Option<f32>| {
        v.filter(|v| v.is_finite())
            .map_or("null".to_string(), |v| v.to_string())
    };
    let mut lines = 0;

    let mut stmt = reader.conn.prepare(EXPORT_USAGE).map_err(db_error)?;
    let mut rows = stmt.query([]).map_err(db_error)?;
    let mut pending = rows.next().map_err(db_error)?;
    for s in &index.samples {
        let mut line = format!(
            "{{\"type\":\"sample\",\"sample\":{},\"t\":{},\"host\":{{\"cpu\":{},\"mem_used\":{},\"net_in\":{},\"net_out\":{}}},\"processes\":[",
            s.id,
            s.t,
            float(s.cpu),
            s.mem_used,
            float(s.net.map(|n| n.0)),
            float(s.net.map(|n| n.1)),
        );
        let mut first = true;
        // The rows come in the order of the samples, so each sample takes its own from the
        // front.
        while let Some(r) = pending {
            if r.get::<_, i64>(0).map_err(db_error)? != s.id {
                break;
            }
            if !std::mem::take(&mut first) {
                line.push(',');
            }
            let text = |i: usize| -> Result<String, String> {
                Ok(json_string(&r.get::<_, String>(i).map_err(db_error)?))
            };
            line.push_str(&format!(
                "{{\"pid\":{},\"start\":{},\"name\":{},\"user\":{},\"path\":{}",
                number(r.get_ref(2).map_err(db_error)?, "null"),
                number(r.get_ref(3).map_err(db_error)?, "null"),
                text(4)?,
                text(5)?,
                text(6)?,
            ));
            for (i, column) in USAGE_COLUMNS.iter().enumerate() {
                line.push_str(&format!(
                    ",\"{column}\":{}",
                    number(r.get_ref(7 + i).map_err(db_error)?, "null")
                ));
            }
            line.push('}');
            pending = rows.next().map_err(db_error)?;
        }
        line.push_str("]}\n");
        w.write_all(line.as_bytes()).map_err(io_error(out))?;
        lines += 1;
    }

    let mut stmt = reader
        .conn
        .prepare(
            "SELECT e.t, p.pid, p.start, p.name, e.kind, e.detail
             FROM event e JOIN process p ON p.id = e.process_id ORDER BY e.t, e.rowid",
        )
        .map_err(db_error)?;
    let mut rows = stmt.query([]).map_err(db_error)?;
    while let Some(r) = rows.next().map_err(db_error)? {
        let text = |i: usize| -> Result<String, String> {
            Ok(json_string(&r.get::<_, String>(i).map_err(db_error)?))
        };
        let line = format!(
            "{{\"type\":\"event\",\"t\":{},\"pid\":{},\"start\":{},\"name\":{},\"kind\":{},\"detail\":{}}}\n",
            number(r.get_ref(0).map_err(db_error)?, "null"),
            number(r.get_ref(1).map_err(db_error)?, "null"),
            number(r.get_ref(2).map_err(db_error)?, "null"),
            text(3)?,
            text(4)?,
            text(5)?,
        );
        w.write_all(line.as_bytes()).map_err(io_error(out))?;
        lines += 1;
    }
    w.flush().map_err(io_error(out))?;
    Ok(lines)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A file name of its own in the system's temporary folder, removed when dropped.
    pub struct Temp(pub PathBuf);

    impl Temp {
        pub fn new(name: &str) -> Temp {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("redline-test-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Temp(dir.join(name))
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    pub fn proc(pid: Pid, ppid: Pid, name: &str, cpu: f32) -> Proc {
        Proc {
            pid,
            ppid,
            owner: ppid,
            uid: 501,
            user: "me".into(),
            name: name.to_string(),
            path: format!("/bin/{name}").into(),
            args: vec![name.to_string(), "--token=secret".to_string()].into(),
            start: 1000 + pid as i64,
            cpu: Some(cpu),
            mem: Some(4096 * pid as u64),
            threads: Some(3),
            disk_read: Some(1.5),
            disk_write: Some(0.0),
            net_in: None,
            net_out: None,
            limited: false,
            thread_names: Arc::default(),
            in_folder: None,
        }
    }

    pub fn snapshot(procs: Vec<Proc>) -> Snapshot {
        Snapshot {
            procs,
            host: Host {
                cpu: Some(12.5),
                cores: 8,
                mem_used: 6 << 30,
                mem_total: 16 << 30,
                net: Some((100.0, 20.0)),
            },
        }
    }

    pub fn options(path: &Path, target: Target, command_lines: bool) -> Options {
        Options {
            path: path.to_path_buf(),
            target,
            limit: None,
            command_lines,
            interval: Duration::from_secs(2),
        }
    }

    fn no_fds(_: Pid) -> Option<Vec<Fd>> {
        None
    }

    /// Records these snapshots, two seconds apart from t = 5000.
    pub fn record(opts: &Options, snaps: &[Snapshot], finish: bool) {
        let mut tracker = Tracker::new(opts.target.clone(), opts.command_lines);
        let mut writer = Writer::create(opts, 5000).unwrap();
        for (i, snap) in snaps.iter().enumerate() {
            let t = 5000.0 + 2.0 * i as f64;
            let frame = tracker.frame(snap, t, |p| p.in_folder.is_some(), no_fds);
            writer.write(&frame).unwrap();
        }
        if finish {
            writer.finish(5000 + 2 * snaps.len() as i64).unwrap();
        }
    }

    fn keys(set: &HashSet<Key>) -> Vec<Pid> {
        let mut pids: Vec<Pid> = set.iter().map(|k| k.0).collect();
        pids.sort_unstable();
        pids
    }

    fn file(path: &str) -> Fd {
        Fd::File(path.to_string())
    }

    fn tcp(local: &str, remote: &str, state: &'static str) -> Fd {
        Fd::Socket(sys::Socket {
            proto: "TCP",
            local: local.to_string(),
            remote: remote.to_string(),
            state,
        })
    }

    #[test]
    fn a_round_trip_gives_back_what_was_recorded() {
        let tmp = Temp::new("all.redline");
        let mut other = proc(7, 1, "daemon", 0.5);
        // Another user's process: CPU and memory only.
        (
            other.threads,
            other.disk_read,
            other.disk_write,
            other.limited,
        ) = (None, None, None, true);
        let snaps = [
            snapshot(vec![
                proc(100, 1, "app", 20.0),
                proc(101, 100, "helper", 3.0),
                other,
            ]),
            snapshot(vec![
                proc(100, 1, "app", 40.0),
                proc(102, 100, "worker", 9.0),
            ]),
        ];
        record(&options(&tmp.0, Target::All, true), &snaps, true);

        let reader = Reader::open(&tmp.0).unwrap();
        let index = reader.index().unwrap();
        assert_eq!(
            index.info,
            Info {
                path: tmp.0.clone(),
                target: Target::All,
                started: 5000,
                ended: 5004,
                interval_ms: 2000,
                mem_total: 16 << 30,
                cores: 8,
                command_lines: true,
                redline_version: env!("CARGO_PKG_VERSION").to_string(),
            }
        );
        assert_eq!(index.samples.len(), 2);
        assert_eq!(index.samples[1].t, 5002.0);
        assert_eq!(index.series, [Some(12.5), Some(12.5)]);
        assert_eq!(index.processes.len(), 4);
        // helper and the daemon went, worker came.
        assert_eq!(index.events, 3);

        for (i, snap) in snaps.iter().enumerate() {
            let moment = reader.moment(&index, i).unwrap().unwrap();
            assert_eq!(moment.snap.host.cpu, snap.host.cpu);
            assert_eq!(moment.snap.host.cores, 8);
            assert_eq!(moment.snap.host.mem_used, snap.host.mem_used);
            assert_eq!(moment.snap.host.mem_total, snap.host.mem_total);
            assert_eq!(moment.snap.host.net, snap.host.net);
            assert_eq!(moment.snap.procs.len(), snap.procs.len());
            assert_eq!(moment.ids.len(), snap.procs.len());
            for want in &snap.procs {
                let got = moment
                    .snap
                    .procs
                    .iter()
                    .find(|p| p.pid == want.pid)
                    .unwrap();
                assert_eq!(
                    (
                        got.ppid, got.owner, got.uid, &*got.user, &got.name, &*got.path
                    ),
                    (
                        want.ppid,
                        want.owner,
                        want.uid,
                        &*want.user,
                        &want.name,
                        &*want.path
                    )
                );
                assert_eq!((got.start, &*got.args), (want.start, &*want.args));
                assert_eq!(
                    (got.cpu, got.mem, got.threads, got.disk_read, got.disk_write),
                    (
                        want.cpu,
                        want.mem,
                        want.threads,
                        want.disk_read,
                        want.disk_write
                    )
                );
                assert_eq!(
                    (got.net_in, got.net_out, got.limited),
                    (None, None, want.limited)
                );
            }
        }
        assert!(reader.moment(&index, 2).unwrap().is_none());

        let app = index.processes.values().find(|p| p.name == "app").unwrap();
        let history = reader.history(&index, app.id).unwrap();
        let cpu: Vec<Option<f32>> = history.points.iter().map(|p| p.usage.cpu).collect();
        assert_eq!(cpu, [Some(20.0), Some(40.0)]);
        assert_eq!(history.points[1].sample, 1);
        assert!(history.events.is_empty());
        let worker = index
            .processes
            .values()
            .find(|p| p.name == "worker")
            .unwrap();
        let history = reader.history(&index, worker.id).unwrap();
        assert_eq!(
            history.events,
            [EventRow {
                t: 5002.0,
                kind: "start".to_string(),
                detail: "/bin/worker".to_string()
            }]
        );
    }

    #[test]
    fn the_schema_is_version_one_in_a_single_file() {
        let tmp = Temp::new("schema.redline");
        record(
            &options(&tmp.0, Target::All, false),
            &[snapshot(vec![proc(100, 1, "app", 1.0)])],
            true,
        );
        let conn = Connection::open(&tmp.0).unwrap();
        let version: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let mut tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        tables.retain(|t| !t.starts_with("sqlite_"));
        assert_eq!(tables, ["event", "meta", "process", "sample", "usage"]);
        let meta = |key: &str| -> String {
            conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(meta("format"), "redline-recording");
        assert_eq!(meta("scope"), "all");
        assert_eq!(meta("with_command_lines"), "0");
        assert_eq!(meta("host_mem_total"), (16u64 << 30).to_string());
        drop(conn);
        let files: Vec<_> = std::fs::read_dir(tmp.0.parent().unwrap())
            .unwrap()
            .collect();
        assert_eq!(files.len(), 1, "no journal or WAL is left next to it");
    }

    #[test]
    fn command_lines_are_only_stored_when_asked_for() {
        let snaps = [snapshot(vec![proc(100, 1, "app", 1.0)])];
        let args = |command_lines: bool| -> Option<String> {
            let tmp = Temp::new("args.redline");
            record(&options(&tmp.0, Target::All, command_lines), &snaps, true);
            let bytes = std::fs::read(&tmp.0).unwrap();
            let leaked = bytes.windows(6).any(|w| w == b"secret");
            assert_eq!(
                leaked, command_lines,
                "nowhere in the file unless asked for"
            );
            let reader = Reader::open(&tmp.0).unwrap();
            let index = reader.index().unwrap();
            assert_eq!(index.info.command_lines, command_lines);
            assert_eq!(
                index.processes.values().next().unwrap().args.is_empty(),
                !command_lines
            );
            reader
                .conn
                .query_row("SELECT args FROM process", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(args(false), None);
        assert_eq!(args(true).as_deref(), Some("app --token=secret"));
    }

    #[test]
    fn a_newer_format_is_refused_and_left_alone() {
        let tmp = Temp::new("newer.redline");
        record(
            &options(&tmp.0, Target::All, false),
            &[snapshot(vec![proc(100, 1, "app", 1.0)])],
            true,
        );
        Connection::open(&tmp.0)
            .unwrap()
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        let before = std::fs::read(&tmp.0).unwrap();
        let error = Reader::open(&tmp.0).err().unwrap();
        assert!(
            error.contains("newer Redline") && error.contains("format 2"),
            "{error}"
        );
        assert_eq!(std::fs::read(&tmp.0).unwrap(), before);
        assert!(export_csv(&tmp.0, &tmp.0.with_extension("csv")).is_err());
    }

    #[test]
    fn what_is_not_a_recording_is_refused() {
        let tmp = Temp::new("notes.redline");
        std::fs::write(
            &tmp.0,
            "just some text that is long enough to not be a database header",
        )
        .unwrap();
        assert!(
            Reader::open(&tmp.0)
                .err()
                .unwrap()
                .contains("not a Redline recording")
        );
        // Another program's SQLite database.
        let other = Temp::new("other.redline");
        Connection::open(&other.0)
            .unwrap()
            .execute_batch("CREATE TABLE t(x); PRAGMA user_version = 1;")
            .unwrap();
        assert!(
            Reader::open(&other.0)
                .err()
                .unwrap()
                .contains("not a Redline recording")
        );
        assert!(Reader::open(Path::new("/nonexistent/x.redline")).is_err());
    }

    #[test]
    fn a_recording_cut_short_still_opens() {
        let tmp = Temp::new("crashed.redline");
        let snaps = [
            snapshot(vec![proc(100, 1, "app", 1.0)]),
            snapshot(vec![proc(100, 1, "app", 2.0)]),
            snapshot(vec![proc(100, 1, "app", 3.0)]),
        ];
        // The writer goes away without finishing: the end is that of the last sample.
        record(&options(&tmp.0, Target::All, false), &snaps, false);
        let reader = Reader::open(&tmp.0).unwrap();
        let index = reader.index().unwrap();
        assert_eq!(index.samples.len(), 3);
        assert_eq!((index.info.started, index.info.ended), (5000, 5004));
        drop(reader);

        // Even with no end written at all.
        Connection::open(&tmp.0)
            .unwrap()
            .execute("DELETE FROM meta WHERE key IN ('ended', 'started')", [])
            .unwrap();
        let index = Reader::open(&tmp.0).unwrap().index().unwrap();
        assert_eq!((index.info.started, index.info.ended), (5000, 5004));
    }

    #[test]
    fn a_sample_the_writer_died_in_is_rolled_back() {
        let tmp = Temp::new("torn.redline");
        let opts = options(&tmp.0, Target::All, false);
        let mut tracker = Tracker::new(Target::All, false);
        let mut writer = Writer::create(&opts, 5000).unwrap();
        let snap = snapshot(vec![proc(100, 1, "app", 1.0)]);
        writer
            .write(&tracker.frame(&snap, 5000.0, |_| false, no_fds))
            .unwrap();
        // Half a sample: enough changed pages to reach the file, and no commit.
        writer.conn.pragma_update(None, "cache_size", 1).unwrap();
        writer.conn.execute_batch("BEGIN").unwrap();
        for i in 0..2000 {
            writer
                .conn
                .execute(
                    "INSERT INTO sample(t, mem_used) VALUES(?1, 0)",
                    [6000.0 + i as f64],
                )
                .unwrap();
        }
        let mut journal = tmp.0.as_os_str().to_owned();
        journal.push("-journal");
        let journal = PathBuf::from(journal);
        let kept = tmp.0.with_extension("journal-copy");
        std::fs::copy(&journal, &kept).unwrap();
        let torn = std::fs::read(&tmp.0).unwrap();
        drop(writer);
        // As the crash left them: the file with half a sample in it, and its journal.
        std::fs::write(&tmp.0, torn).unwrap();
        std::fs::rename(&kept, &journal).unwrap();

        let index = Reader::open(&tmp.0).unwrap().index().unwrap();
        assert_eq!(index.samples.len(), 1);
        assert!(!journal.exists());
    }

    #[test]
    fn a_recorded_tree_is_the_root_and_everything_it_starts() {
        let root = (100, 1100);
        let procs = vec![
            proc(1, 0, "launchd", 0.0),
            proc(50, 1, "other", 0.0),
            proc(100, 1, "app", 0.0),
            proc(101, 100, "child", 0.0),
            proc(102, 101, "grandchild", 0.0),
        ];
        let first = tree_scope(&procs, root, &HashSet::new());
        assert_eq!(keys(&first), [100, 101, 102]);

        // A child started later is in; so is one whose parent has exited and that launchd
        // adopted, because it was in before.
        let mut later = vec![
            proc(1, 0, "launchd", 0.0),
            proc(50, 1, "other", 0.0),
            proc(100, 1, "app", 0.0),
            proc(102, 1, "grandchild", 0.0),
            proc(103, 102, "late", 0.0),
            proc(104, 50, "unrelated", 0.0),
        ];
        assert_eq!(keys(&tree_scope(&later, root, &first)), [100, 102, 103]);

        // The same pid with another start time is another process.
        later[2].start = 9999;
        assert_eq!(keys(&tree_scope(&later, root, &first)), [102, 103]);
        assert!(tree_scope(&later, root, &HashSet::new()).is_empty());

        // Parentage in a loop ends the walk.
        let odd = vec![proc(200, 201, "a", 0.0), proc(201, 200, "b", 0.0)];
        assert!(tree_scope(&odd, root, &HashSet::new()).is_empty());
    }

    #[test]
    fn only_the_tree_is_written_and_the_recording_ends_with_it() {
        let target = Target::Process {
            pid: 100,
            start: 1100,
            name: "app".to_string(),
        };
        let mut tracker = Tracker::new(target, false);
        let host_only = |f: &Frame| f.host.cpu == Some(12.5) && f.host.mem_total == 16 << 30;
        let pids = |f: &Frame| f.procs.iter().map(|p| p.key.0).collect::<Vec<_>>();
        fn kinds(f: &Frame) -> Vec<(Pid, &str, &str)> {
            f.events
                .iter()
                .map(|e| (e.key.0, e.kind, e.detail.as_str()))
                .collect()
        }
        let open = std::cell::RefCell::new(vec![file("/tmp/a.txt")]);
        let fds = |pid: Pid| {
            (pid != 101).then(|| {
                open.borrow()
                    .iter()
                    .map(|f| match f {
                        Fd::File(p) => file(p),
                        _ => unreachable!(),
                    })
                    .collect()
            })
        };

        let a = snapshot(vec![proc(50, 1, "other", 9.0), proc(100, 1, "app", 1.0)]);
        let f = tracker.frame(&a, 1.0, |_| false, fds);
        assert_eq!(pids(&f), [100]);
        // What was already open is not an event, and nothing started.
        assert!(f.events.is_empty() && !f.done && host_only(&f));
        assert_eq!(f.procs[0].args, None);

        open.borrow_mut().push(file("/tmp/b.txt"));
        let b = snapshot(vec![
            proc(50, 1, "other", 9.0),
            proc(100, 1, "app", 1.0),
            proc(101, 100, "child", 1.0),
            proc(60, 1, "newcomer", 1.0),
        ]);
        let f = tracker.frame(&b, 2.0, |_| false, fds);
        assert_eq!(pids(&f), [100, 101]);
        assert_eq!(
            kinds(&f),
            [
                (100, "file_open", "/tmp/b.txt"),
                (101, "start", "/bin/child")
            ]
        );

        // The root exits; its child lives on.
        let c = snapshot(vec![proc(50, 1, "other", 9.0), proc(101, 1, "child", 1.0)]);
        let f = tracker.frame(&c, 3.0, |_| false, fds);
        assert_eq!(pids(&f), [101]);
        assert_eq!(kinds(&f), [(100, "exit", "")]);
        assert!(!f.done);

        let d = snapshot(vec![proc(50, 1, "other", 9.0)]);
        let f = tracker.frame(&d, 4.0, |_| false, fds);
        assert!(f.procs.is_empty() && f.done && host_only(&f));
        assert_eq!(kinds(&f), [(101, "exit", "")]);
    }

    #[test]
    fn a_folder_recording_keeps_what_uses_the_folder() {
        let mut tracker = Tracker::new(Target::Folder("/code".to_string()), false);
        let mut user = proc(100, 1, "editor", 1.0);
        user.in_folder = Some("working folder".to_string());
        let snap = snapshot(vec![proc(50, 1, "other", 9.0), user]);
        let f = tracker.frame(
            &snap,
            1.0,
            |p| p.in_folder.is_some(),
            |_| panic!("not read"),
        );
        assert_eq!(f.procs.len(), 1);
        assert_eq!(f.procs[0].name, "editor");
        assert!(!f.done);
    }

    #[test]
    fn descriptors_that_came_and_went_become_events() {
        let before = [
            file("/var/log/a.log"),
            file("/var/log/a.log"),
            file("/tmp/gone.txt"),
            tcp("10.0.0.2:51234", "140.82.121.4:443", "connecting"),
            tcp("10.0.0.2:50000", "1.1.1.1:53", "connected"),
            Fd::Other("pipe"),
        ];
        let after = [
            file("/var/log/a.log"),
            file("/tmp/new.txt"),
            // The same connection further along is not a new one.
            tcp("10.0.0.2:51234", "140.82.121.4:443", "connected"),
            tcp("*:8080", "", "listening"),
            // Not bound to anything yet: says nothing.
            tcp("*:0", "", "closed"),
            Fd::Other("kqueue"),
        ];
        assert_eq!(
            diff_fds(&before, &after),
            [
                ("file_close", "/tmp/gone.txt".to_string()),
                (
                    "socket_close",
                    "tcp 10.0.0.2:50000 → 1.1.1.1:53".to_string()
                ),
                ("file_open", "/tmp/new.txt".to_string()),
                ("socket_open", "tcp *:8080 (listening)".to_string()),
            ]
        );
        assert!(diff_fds(&after, &after).is_empty());
        assert_eq!(
            diff_fds(
                &[],
                &[tcp("10.0.0.2:51234", "140.82.121.4:443", "connected")]
            ),
            [(
                "socket_open",
                "tcp 10.0.0.2:51234 → 140.82.121.4:443".to_string()
            )]
        );
    }

    #[test]
    fn csv_fields_are_quoted_and_never_run_as_formulas() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field(""), "");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_field("two\nlines"), "\"two\nlines\"");
        assert_eq!(csv_field("=1+1"), "'=1+1");
        assert_eq!(csv_field("+1"), "'+1");
        assert_eq!(csv_field("-1"), "'-1");
        assert_eq!(csv_field("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(
            csv_field("=cmd|' /C calc'!A0,1"),
            "\"'=cmd|' /C calc'!A0,1\""
        );
        assert_eq!(csv_field("a=b"), "a=b");
        assert_eq!(
            csv_line(&["a".to_string(), "b,c".to_string()]),
            "a,\"b,c\"\r\n"
        );
        assert_eq!(json_string("a\"b\\c\n\u{1}é"), "\"a\\\"b\\\\c\\n\\u0001é\"");
    }

    #[test]
    fn exports_hold_every_sample_and_event() {
        let tmp = Temp::new("export.redline");
        let snaps = [
            snapshot(vec![proc(100, 1, "=app", 20.0), proc(101, 100, "a,b", 3.0)]),
            snapshot(vec![proc(100, 1, "=app", 40.0)]),
        ];
        record(&options(&tmp.0, Target::All, false), &snaps, true);

        let csv = tmp.0.with_extension("csv");
        assert_eq!(export_csv(&tmp.0, &csv).unwrap(), 3);
        let text = std::fs::read_to_string(&csv).unwrap();
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(
            lines[0],
            "sample,t,pid,start,name,user,path,cpu,mem,threads,disk_read,disk_write,net_in,net_out"
        );
        assert_eq!(
            lines[1],
            "1,5000,100,1100,'=app,me,/bin/=app,20,409600,3,1.5,0,,"
        );
        assert_eq!(
            lines[2],
            "1,5000,101,1101,\"a,b\",me,\"/bin/a,b\",3,413696,3,1.5,0,,"
        );
        assert_eq!(
            lines.len(),
            5,
            "header, three rows and the end of the last line"
        );

        let jsonl = tmp.0.with_extension("jsonl");
        assert_eq!(export_jsonl(&tmp.0, &jsonl).unwrap(), 3);
        let text = std::fs::read_to_string(&jsonl).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[1],
            "{\"type\":\"sample\",\"sample\":2,\"t\":5002,\"host\":{\"cpu\":12.5,\"mem_used\":6442450944,\"net_in\":100,\"net_out\":20},\"processes\":[{\"pid\":100,\"start\":1100,\"name\":\"=app\",\"user\":\"me\",\"path\":\"/bin/=app\",\"cpu\":40,\"mem\":409600,\"threads\":3,\"disk_read\":1.5,\"disk_write\":0,\"net_in\":null,\"net_out\":null}]}"
        );
        assert!(lines[0].contains("\"name\":\"a,b\""));
        assert_eq!(
            lines[2],
            "{\"type\":\"event\",\"t\":5002,\"pid\":101,\"start\":1101,\"name\":\"a,b\",\"kind\":\"exit\",\"detail\":\"\"}"
        );
    }

    #[test]
    fn the_suggested_file_says_what_and_when() {
        let local = "2026-12-11 14:03:55";
        assert_eq!(
            default_file_name(&Target::All, local),
            "everything-2026-12-11-1403.redline"
        );
        let process = Target::Process {
            pid: 1,
            start: 2,
            name: "Google Chrome".to_string(),
        };
        assert_eq!(
            default_file_name(&process, local),
            "Google Chrome-2026-12-11-1403.redline"
        );
        assert_eq!(
            default_file_name(&Target::Folder("/Users/me/code/app/".to_string()), local),
            "app-2026-12-11-1403.redline"
        );
        // A name must not climb out of the folder or hide the file.
        let odd = Target::Process {
            pid: 1,
            start: 2,
            name: "../.a:b".to_string(),
        };
        assert_eq!(
            default_file_name(&odd, local),
            "-.a-b-2026-12-11-1403.redline"
        );
        assert_eq!(
            default_file_name(&Target::Folder("/".to_string()), local),
            "recording-2026-12-11-1403.redline"
        );
        assert_eq!(
            default_dir(Path::new("/Users/me")),
            Path::new("/Users/me/Documents/Redline")
        );
    }

    #[test]
    fn the_threads_record_and_read_a_file() {
        let tmp = Temp::new("threads.redline");
        let target = Target::Process {
            pid: 100,
            start: 1100,
            name: "app".to_string(),
        };
        let (mut recorder, status) = start(options(&tmp.0, target.clone(), false), || {});
        assert!(recorder.feed(&snapshot(vec![proc(100, 1, "app", 1.0)]), |_| false));
        // The tree is gone: the recorder says so and the writer finishes by itself.
        assert!(!recorder.feed(&snapshot(vec![proc(50, 1, "other", 1.0)]), |_| false));
        let mut last = None;
        for s in status.iter() {
            last = Some(s);
        }
        assert!(matches!(
            last,
            Some(Status::Done {
                samples: 2,
                why: End::TargetGone,
                ..
            })
        ));

        let (requests, loaded) = open(tmp.0.clone(), || {});
        let Ok(Loaded::Index(index)) = loaded.recv() else {
            panic!("the index comes first");
        };
        assert_eq!(index.info.target, target);
        assert_eq!(index.series, [Some(1.0), None]);
        requests.send(Request::Moment(0)).unwrap();
        let Ok(Loaded::Moment(moment)) = loaded.recv() else {
            panic!("a moment");
        };
        assert_eq!(moment.snap.procs.len(), 1);
        requests.send(Request::History(moment.ids[0])).unwrap();
        let Ok(Loaded::History(history)) = loaded.recv() else {
            panic!("a history");
        };
        assert_eq!(history.points.len(), 1);
        assert_eq!(history.events.len(), 1);

        let (_requests, loaded) = open(PathBuf::from("/nonexistent/x.redline"), || {});
        assert!(matches!(loaded.recv(), Ok(Loaded::Failed(_))));
    }

    #[test]
    fn a_write_that_fails_ends_the_recording_with_the_reason() {
        // A folder where the file should be: it cannot be created.
        let tmp = Temp::new("dir.redline");
        std::fs::create_dir_all(tmp.0.join("inside")).unwrap();
        let (mut recorder, status) = start(options(&tmp.0, Target::All, false), || {});
        let Ok(Status::Failed(why)) = status.recv() else {
            panic!("it fails");
        };
        assert!(!why.is_empty());
        assert!(!recorder.feed(&snapshot(vec![proc(100, 1, "app", 1.0)]), |_| false));
    }
}
