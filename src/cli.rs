//! `redline-cli`: the sampler without the window, for a terminal, an SSH session or a script, on
//! macOS and Linux. It prints a table, or JSON with `--json`, and only reads: it has no action
//! that signals a process.

use crate::sampler::{self, Ctl, Detail, Host, Msg, Proc, Snapshot};
use crate::sys::{self, Pid};
use std::cmp::Ordering;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

const HELP: &str = "\
redline-cli: what every process is and what it is doing

Usage: redline-cli [options] [pid | folder | search]

  (nothing)        the busiest processes
  1234             that process: path, parent, open files, sockets, threads
  ~/code           the processes that run from, work in or hold a file open in that folder
  chrome           the processes whose name or path contains that

  -n, --top N      how many rows (default 20, 0 for all)
  --sort KEY       cpu (default), memory, disk, network, threads, pid or name
  --args           show command lines; off by default, they often hold tokens and passwords
  --no-addresses   only the ports of a process's sockets, not the addresses
  --json           JSON instead of a table
  -h, --help       this help
  -V, --version    the version

It takes two samples about half a second apart, so rates are measured, and only reads:
it never signals a process and never reads one's environment.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    Cpu,
    Memory,
    Disk,
    Network,
    Threads,
    Pid,
    Name,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opts {
    /// The argument as given; `target` decides what it means.
    pub arg: Option<String>,
    /// 0 is every row.
    pub top: usize,
    pub sort: Sort,
    pub args: bool,
    /// The addresses of sockets, not only their ports.
    pub addresses: bool,
    pub json: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    Run(Opts),
    Help,
    Version,
}

pub fn parse(args: &[String]) -> Result<Parsed, String> {
    let mut opts = Opts {
        arg: None,
        top: 20,
        sort: Sort::Cpu,
        args: false,
        addresses: true,
        json: false,
    };
    let mut it = args.iter();
    let mut only_args = false;
    while let Some(a) = it.next() {
        if only_args || !a.starts_with('-') || a == "-" {
            if opts.arg.replace(a.clone()).is_some() {
                return Err("give one pid, folder or search".into());
            }
            continue;
        }
        match a.as_str() {
            "--" => only_args = true,
            "-h" | "--help" => return Ok(Parsed::Help),
            "-V" | "--version" => return Ok(Parsed::Version),
            "--args" => opts.args = true,
            "--no-addresses" => opts.addresses = false,
            "--json" => opts.json = true,
            "-n" | "--top" => opts.top = number(a, it.next())?,
            "--sort" => opts.sort = sort_key(it.next().ok_or("--sort needs a key")?)?,
            _ => {
                if let Some(v) = a.strip_prefix("--top=") {
                    opts.top = number("--top", Some(&v.to_string()))?;
                } else if let Some(v) = a.strip_prefix("--sort=") {
                    opts.sort = sort_key(v)?;
                } else {
                    return Err(format!("unknown option {a}"));
                }
            }
        }
    }
    Ok(Parsed::Run(opts))
}

fn number(opt: &str, v: Option<&String>) -> Result<usize, String> {
    let v = v.ok_or(format!("{opt} needs a number"))?;
    v.parse()
        .map_err(|_| format!("{opt} needs a number, not {v:?}"))
}

fn sort_key(v: &str) -> Result<Sort, String> {
    Ok(match v {
        "cpu" => Sort::Cpu,
        "memory" | "mem" => Sort::Memory,
        "disk" => Sort::Disk,
        "network" | "net" => Sort::Network,
        "threads" => Sort::Threads,
        "pid" => Sort::Pid,
        "name" => Sort::Name,
        _ => {
            return Err(format!(
                "--sort is cpu, memory, disk, network, threads, pid or name, not {v:?}"
            ));
        }
    })
}

/// What the argument asks for, read the way the app reads `redline <arg>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    All,
    Pid(Pid),
    /// An absolute path with links resolved, which is what the sampler compares against.
    Folder(String),
    Search(String),
}

pub fn target(arg: Option<&str>) -> Target {
    let Some(arg) = arg.filter(|a| !a.is_empty()) else {
        return Target::All;
    };
    if let Ok(pid) = arg.parse::<Pid>()
        && pid >= 0
    {
        return Target::Pid(pid);
    }
    let path = expand_home(arg);
    if path.is_dir()
        && let Ok(real) = std::fs::canonicalize(&path)
    {
        return Target::Folder(real.to_string_lossy().into_owned());
    }
    Target::Search(arg.to_string())
}

/// A quoted `~/code` reaches us unexpanded; the shell would have turned it into a path.
fn expand_home(arg: &str) -> std::path::PathBuf {
    match (arg.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Path::new(&home).join(rest),
        _ => arg.into(),
    }
}

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opts = match parse(&args) {
        Ok(Parsed::Run(o)) => o,
        Ok(Parsed::Help) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::Version) => {
            println!("redline-cli {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("redline-cli: {e}\nTry redline-cli --help.");
            return ExitCode::from(2);
        }
    };
    match run(&opts) {
        Ok(out) => {
            // A closed pipe (`| head`) is not an error worth a message.
            let _ = std::io::stdout().lock().write_all(out.as_bytes());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("redline-cli: {e}");
            ExitCode::FAILURE
        }
    }
}

/// What the command line prints for these arguments, for a host that serves it from its own
/// process: the Patina suite's MCP server. Help and version are for a terminal and are refused.
pub fn output(args: &[String]) -> Result<String, String> {
    match parse(args)? {
        Parsed::Run(opts) => run(&opts),
        Parsed::Help | Parsed::Version => Err("help and version are for the terminal".into()),
    }
}

fn run(opts: &Opts) -> Result<String, String> {
    let target = target(opts.arg.as_deref());
    let (snap, detail) = gather(&target)?;
    let now = now();
    Ok(match &target {
        Target::Pid(pid) => {
            let proc = snap
                .procs
                .iter()
                .find(|p| p.pid == *pid)
                .ok_or(format!("no process {pid}"))?;
            let mut detail = detail.filter(|d| d.pid == *pid);
            if let Some(d) = detail.as_mut().filter(|_| !opts.addresses) {
                hide_addresses(d);
            }
            if opts.json {
                process_json(proc, detail.as_ref(), opts.args)
            } else {
                process_text(proc, detail.as_ref(), &snap.procs, opts.args, now)
            }
        }
        _ => {
            // Its own sampling puts redline-cli at the top of every list; it is not what was asked about.
            let me = std::process::id() as Pid;
            let procs: Vec<Proc> = snap.procs.into_iter().filter(|p| p.pid != me).collect();
            let (rows, more) = select(&procs, &target, opts.sort, opts.top);
            if opts.json {
                list_json(&snap.host, &rows, more, &target, opts.args)
            } else {
                list_text(&snap.host, &rows, more, &target, opts.args)
            }
        }
    })
}

/// The second snapshot, whose rates are measured over the gap since the first, and for a pid
/// the detail the sampler sends after it.
fn gather(target: &Target) -> Result<(Snapshot, Option<Detail>), String> {
    let (ctl, msgs) = sampler::spawn(|| {});
    match target {
        Target::Pid(pid) => {
            let _ = ctl.send(Ctl::Select(Some(*pid)));
        }
        Target::Folder(folder) => {
            let _ = ctl.send(Ctl::Folder(Some(folder.clone())));
        }
        Target::Search(_) | Target::All => {}
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut snaps = 0;
    let mut second = None;
    let mut detail = None;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match msgs.recv_timeout(left) {
            Ok(Msg::Snapshot(s)) => {
                snaps += 1;
                if snaps == 2 {
                    second = Some(s);
                    if !matches!(target, Target::Pid(_)) {
                        break;
                    }
                }
            }
            Ok(Msg::Detail(d)) => {
                detail = Some(d);
                if second.is_some() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    second
        .map(|s| (s, detail))
        .ok_or("the processes could not be read".into())
}

// MARK: the list

pub fn select<'a>(
    procs: &'a [Proc],
    target: &Target,
    sort: Sort,
    top: usize,
) -> (Vec<&'a Proc>, usize) {
    let needle = match target {
        Target::Search(s) => Some(s.to_lowercase()),
        _ => None,
    };
    let mut rows: Vec<&Proc> = procs
        .iter()
        .filter(|p| match target {
            Target::Folder(_) => p.in_folder.is_some(),
            Target::Search(_) => needle.as_deref().is_some_and(|n| {
                p.name.to_lowercase().contains(n) || p.path.to_lowercase().contains(n)
            }),
            Target::All | Target::Pid(_) => true,
        })
        .collect();
    rows.sort_by(|a, b| order(a, b, sort));
    let more = if top > 0 {
        rows.len().saturating_sub(top)
    } else {
        0
    };
    if top > 0 {
        rows.truncate(top);
    }
    (rows, more)
}

/// Biggest first for the measurements, unknown last; ties by name, then pid.
fn order(a: &Proc, b: &Proc, sort: Sort) -> Ordering {
    let desc = |x: Option<f64>, y: Option<f64>| match (x, y) {
        (Some(x), Some(y)) => y.partial_cmp(&x).unwrap_or(Ordering::Equal),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    };
    let sum = |x: Option<f32>, y: Option<f32>| match (x, y) {
        (None, None) => None,
        _ => Some(x.unwrap_or(0.0) as f64 + y.unwrap_or(0.0) as f64),
    };
    let by = match sort {
        Sort::Cpu => desc(a.cpu.map(f64::from), b.cpu.map(f64::from)),
        Sort::Memory => desc(a.mem.map(|m| m as f64), b.mem.map(|m| m as f64)),
        Sort::Disk => desc(
            sum(a.disk_read, a.disk_write),
            sum(b.disk_read, b.disk_write),
        ),
        Sort::Network => desc(sum(a.net_in, a.net_out), sum(b.net_in, b.net_out)),
        Sort::Threads => desc(a.threads.map(f64::from), b.threads.map(f64::from)),
        Sort::Pid => a.pid.cmp(&b.pid),
        Sort::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    };
    by.then_with(|| a.name.cmp(&b.name)).then(a.pid.cmp(&b.pid))
}

fn host_line(h: &Host) -> String {
    let mut s = format!(
        "CPU {} of {} cores, memory {} of {}",
        h.cpu.map_or("?".into(), |c| format!("{c:.0}%")),
        h.cores,
        mem_size(h.mem_used),
        mem_size(h.mem_total)
    );
    if let Some((rx, tx)) = h.net {
        s.push_str(&format!(", network in {} out {}", rate(rx), rate(tx)));
    }
    s
}

pub fn list_text(host: &Host, rows: &[&Proc], more: usize, target: &Target, args: bool) -> String {
    let mut out = host_line(host);
    out.push('\n');
    match target {
        Target::Folder(f) => out.push_str(&format!("Processes using {f}:\n")),
        Target::Search(s) => out.push_str(&format!("Processes matching {s:?}:\n")),
        _ => {}
    }
    if rows.is_empty() {
        out.push_str("None.\n");
        return out;
    }
    let folder = matches!(target, Target::Folder(_));
    let mut head = vec![
        "PID", "CPU", "MEMORY", "THREADS", "READ", "WRITE", "IN", "OUT", "USER", "NAME",
    ];
    if folder {
        head.push("USE");
    }
    if args {
        head.push("COMMAND");
    }
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|p| {
            let mut r = vec![
                p.pid.to_string(),
                p.cpu.map_or(String::new(), |c| format!("{c:.1}%")),
                p.mem.map_or(String::new(), mem_size),
                p.threads.map_or(String::new(), |t| t.to_string()),
                quiet(p.disk_read),
                quiet(p.disk_write),
                quiet(p.net_in),
                quiet(p.net_out),
                p.user.to_string(),
                p.name.clone(),
            ];
            if folder {
                r.push(p.in_folder.clone().unwrap_or_default());
            }
            if args {
                r.push(p.args.join(" "));
            }
            r
        })
        .collect();
    out.push_str(&table(&head, &body, 8));
    if more > 0 {
        out.push_str(&format!("… and {more} more (--top 0 shows all)\n"));
    }
    if rows.iter().any(|p| p.limited) {
        out.push_str("Another user's processes show CPU and memory only; the rest needs root.\n");
    }
    out
}

pub fn list_json(host: &Host, rows: &[&Proc], more: usize, target: &Target, args: bool) -> String {
    let procs: Vec<String> = rows.iter().map(|p| proc_json(p, args)).collect();
    let target = match target {
        Target::All | Target::Pid(_) => "null".to_string(),
        Target::Folder(f) => format!("{{\"folder\":{}}}", json_str(f)),
        Target::Search(s) => format!("{{\"search\":{}}}", json_str(s)),
    };
    format!(
        "{{\"host\":{},\"target\":{target},\"more\":{more},\"processes\":[{}]}}\n",
        host_json(host),
        procs.join(",")
    )
}

fn host_json(h: &Host) -> String {
    format!(
        "{{\"cpu\":{},\"cores\":{},\"mem_used\":{},\"mem_total\":{},\"net_in\":{},\"net_out\":{}}}",
        opt_f(h.cpu),
        h.cores,
        h.mem_used,
        h.mem_total,
        opt_f(h.net.map(|n| n.0)),
        opt_f(h.net.map(|n| n.1))
    )
}

fn proc_json(p: &Proc, args: bool) -> String {
    let mut s = format!(
        "{{\"pid\":{},\"ppid\":{},\"owner\":{},\"uid\":{},\"user\":{},\"name\":{},\"path\":{},\"start\":{},\"cpu\":{},\"mem\":{},\"threads\":{},\"disk_read\":{},\"disk_write\":{},\"net_in\":{},\"net_out\":{},\"limited\":{},\"in_folder\":{}",
        p.pid,
        p.ppid,
        p.owner,
        p.uid,
        json_str(&p.user),
        json_str(&p.name),
        json_str(&p.path),
        p.start,
        opt_f(p.cpu),
        p.mem.map_or("null".into(), |m| m.to_string()),
        p.threads.map_or("null".into(), |t| t.to_string()),
        opt_f(p.disk_read),
        opt_f(p.disk_write),
        opt_f(p.net_in),
        opt_f(p.net_out),
        p.limited,
        p.in_folder.as_deref().map_or("null".into(), json_str)
    );
    if args {
        let a: Vec<String> = p.args.iter().map(|a| json_str(a)).collect();
        s.push_str(&format!(",\"args\":[{}]", a.join(",")));
    }
    s.push('}');
    s
}

// MARK: one process

/// The sockets without their addresses: `198.51.100.7:443` becomes `:443`. A local socket has a path
/// and no address, and keeps it.
pub fn hide_addresses(detail: &mut Detail) {
    for s in &mut detail.sockets {
        if s.proto != "Unix" {
            for end in [&mut s.local, &mut s.remote] {
                if let Some(at) = end.rfind(':') {
                    end.replace_range(..at, "");
                }
            }
        }
    }
}

pub fn process_text(
    p: &Proc,
    detail: Option<&Detail>,
    all: &[Proc],
    args: bool,
    now: i64,
) -> String {
    let name_of = |pid: Pid| {
        all.iter()
            .find(|q| q.pid == pid)
            .map_or(pid.to_string(), |q| format!("{pid} {}", q.name))
    };
    let mut lines = vec![
        (
            "Path",
            if p.path.is_empty() {
                "unknown".into()
            } else {
                p.path.to_string()
            },
        ),
        ("Parent", name_of(p.ppid)),
    ];
    if p.owner != p.ppid {
        lines.push(("Responsible", name_of(p.owner)));
    }
    lines.push(("User", format!("{} ({})", p.user, p.uid)));
    if p.start > 0 {
        lines.push((
            "Started",
            format!("{} ({})", sys::local_time(p.start), ago(now, p.start)),
        ));
    }
    lines.push((
        "CPU",
        p.cpu.map_or("?".into(), |c| format!("{c:.1}% of one core")),
    ));
    lines.push(("Memory", p.mem.map_or("?".into(), mem_size)));
    lines.push(("Threads", p.threads.map_or("?".into(), |t| t.to_string())));
    lines.push((
        "Disk",
        format!(
            "read {}, write {}",
            opt_rate(p.disk_read),
            opt_rate(p.disk_write)
        ),
    ));
    lines.push((
        "Network",
        format!("in {}, out {}", opt_rate(p.net_in), opt_rate(p.net_out)),
    ));
    if args {
        lines.push(("Command", p.args.join(" ")));
    }
    let mut out = format!("{} (pid {})\n", p.name, p.pid);
    for (k, v) in &lines {
        out.push_str(&format!("  {k:<12}{v}\n"));
    }
    let Some(d) = detail else {
        return out;
    };
    if !d.readable {
        out.push_str("Only root can look inside another user's process.\n");
        return out;
    }
    if let Some(cwd) = &d.cwd {
        out.push_str(&format!("  {:<12}{cwd}\n", "Working in"));
    }
    out.push_str(&format!("Open files ({})\n", d.files.len()));
    for f in &d.files {
        out.push_str(&format!("  {f}\n"));
    }
    out.push_str(&format!("Sockets ({})\n", d.sockets.len()));
    if !d.sockets.is_empty() {
        let rows: Vec<Vec<String>> = d
            .sockets
            .iter()
            .map(|s| {
                vec![
                    s.proto.to_string(),
                    s.local.clone(),
                    if s.remote.is_empty() {
                        String::new()
                    } else {
                        format!("→ {}", s.remote)
                    },
                    s.state.to_string(),
                ]
            })
            .collect();
        out.push_str(&indent(&table(
            &["PROTO", "LOCAL", "REMOTE", "STATE"],
            &rows,
            0,
        )));
    }
    if !d.other.is_empty() {
        let other: Vec<String> = d.other.iter().map(|(k, n)| format!("{n} {k}")).collect();
        out.push_str(&format!("Other: {}\n", other.join(", ")));
    }
    out.push_str(&format!("Threads ({})\n", d.threads.len()));
    if !d.threads.is_empty() {
        let mut threads: Vec<&sys::Thread> = d.threads.iter().collect();
        threads.sort_by(|a, b| b.cpu.partial_cmp(&a.cpu).unwrap_or(Ordering::Equal));
        let rows: Vec<Vec<String>> = threads
            .iter()
            .map(|t| {
                vec![
                    format!("{:.1}%", t.cpu),
                    t.state.to_string(),
                    if t.name.is_empty() {
                        "(unnamed)".into()
                    } else {
                        t.name.clone()
                    },
                ]
            })
            .collect();
        out.push_str(&indent(&table(&["CPU", "STATE", "NAME"], &rows, 1)));
    }
    out
}

pub fn process_json(p: &Proc, detail: Option<&Detail>, args: bool) -> String {
    let mut s = format!("{{\"process\":{}", proc_json(p, args));
    if let Some(d) = detail {
        let files: Vec<String> = d.files.iter().map(|f| json_str(f)).collect();
        let sockets: Vec<String> = d
            .sockets
            .iter()
            .map(|so| {
                format!(
                    "{{\"proto\":{},\"local\":{},\"remote\":{},\"state\":{}}}",
                    json_str(so.proto),
                    json_str(&so.local),
                    json_str(&so.remote),
                    json_str(so.state)
                )
            })
            .collect();
        let other: Vec<String> = d
            .other
            .iter()
            .map(|(k, n)| format!("{{\"kind\":{},\"count\":{n}}}", json_str(k)))
            .collect();
        let threads: Vec<String> = d
            .threads
            .iter()
            .map(|t| {
                format!(
                    "{{\"name\":{},\"cpu\":{},\"state\":{},\"cpu_ns\":{}}}",
                    json_str(&t.name),
                    opt_f(Some(t.cpu)),
                    json_str(t.state),
                    t.cpu_ns
                )
            })
            .collect();
        s.push_str(&format!(
            ",\"readable\":{},\"cwd\":{},\"files\":[{}],\"sockets\":[{}],\"other\":[{}],\"threads\":[{}]",
            d.readable,
            d.cwd.as_deref().map_or("null".into(), json_str),
            files.join(","),
            sockets.join(","),
            other.join(","),
            threads.join(",")
        ));
    }
    s.push_str("}\n");
    s
}

// MARK: formatting

/// Columns padded to the widest cell: right-aligned before column `text_from`, left after it.
pub fn table(head: &[&str], rows: &[Vec<String>], text_from: usize) -> String {
    let n = head.len();
    let mut width: Vec<usize> = head.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (w, cell) in width.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let line = |cells: &[&str]| {
        let mut s = String::new();
        for (c, cell) in cells.iter().enumerate() {
            let pad = " ".repeat(width[c] - cell.chars().count());
            if c > 0 {
                s.push_str("  ");
            }
            if c < text_from {
                s.push_str(&pad);
                s.push_str(cell);
            } else {
                s.push_str(cell);
                if c + 1 < n {
                    s.push_str(&pad);
                }
            }
        }
        s.truncate(s.trim_end().len());
        s.push('\n');
        s
    };
    let mut out = line(head);
    for row in rows {
        let cells: Vec<&str> = row.iter().map(String::as_str).collect();
        out.push_str(&line(&cells));
    }
    out
}

fn indent(s: &str) -> String {
    s.lines().map(|l| format!("  {l}\n")).collect()
}

/// Memory in binary units under decimal names, as the app and Activity Monitor count it.
pub fn mem_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= KB * KB * KB {
        format!("{:.2} GB", b / (KB * KB * KB))
    } else if b >= KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else {
        format!("{:.0} KB", b / KB)
    }
}

/// Bytes in decimal units, as the app shows disk and network.
pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e12 {
        format!("{:.2} TB", b / 1e12)
    } else if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} KB", b / 1e3)
    } else {
        format!("{bytes} B")
    }
}

fn rate(bytes_per_sec: f32) -> String {
    format!("{}/s", size(bytes_per_sec.max(0.0) as u64))
}

fn opt_rate(r: Option<f32>) -> String {
    r.map_or("?".into(), rate)
}

/// Nothing at all for a trickle, so that real traffic stands out, as in the app's table.
fn quiet(r: Option<f32>) -> String {
    match r {
        Some(r) if r >= 1.0 => rate(r),
        _ => String::new(),
    }
}

pub fn ago(now: i64, then: i64) -> String {
    let s = (now - then).max(0);
    let (n, unit) = match s {
        0..60 => return "just now".into(),
        60..3600 => (s / 60, "minute"),
        3600..86_400 => (s / 3600, "hour"),
        _ => (s / 86_400, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn opt_f(v: Option<f32>) -> String {
    match v {
        Some(v) if v.is_finite() => format!("{}", (v as f64 * 100.0).round() / 100.0),
        _ => "null".into(),
    }
}

pub fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn opts(s: &str) -> Opts {
        match parse(&args(s)).unwrap() {
            Parsed::Run(o) => o,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parses_options() {
        let o = opts("");
        assert_eq!(
            (o.arg, o.top, o.sort, o.args, o.json),
            (None, 20, Sort::Cpu, false, false)
        );
        let o = opts("--sort memory -n 5 --args --json chrome");
        assert_eq!(o.arg.as_deref(), Some("chrome"));
        assert_eq!(
            (o.top, o.sort, o.args, o.json),
            (5, Sort::Memory, true, true)
        );
        assert_eq!(opts("--top=0 --sort=net").sort, Sort::Network);
        assert_eq!(opts("-- -x").arg.as_deref(), Some("-x"));
        assert_eq!(parse(&args("--help 1")).unwrap(), Parsed::Help);
        assert_eq!(parse(&args("-V")).unwrap(), Parsed::Version);
        for bad in ["a b", "-n", "-n x", "--sort", "--sort fast", "--kill"] {
            assert!(parse(&args(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_the_argument_like_the_app() {
        assert_eq!(target(None), Target::All);
        assert_eq!(target(Some("1234")), Target::Pid(1234));
        assert_eq!(target(Some("-5")), Target::Search("-5".into()));
        assert_eq!(target(Some("chrome")), Target::Search("chrome".into()));
        let dir = std::env::temp_dir();
        let real = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(
            target(dir.to_str()),
            Target::Folder(real.to_string_lossy().into_owned())
        );
    }

    fn proc(pid: Pid, name: &str, cpu: Option<f32>, mem: u64) -> Proc {
        Proc {
            pid,
            ppid: 1,
            owner: 1,
            uid: 501,
            user: Arc::from("me"),
            name: name.into(),
            path: Arc::from(format!("/Applications/{name}.app/Contents/MacOS/{name}")),
            args: Arc::from(vec![name.to_string(), "--token=secret".to_string()]),
            start: 1_000_000,
            cpu,
            mem: Some(mem),
            threads: Some(4),
            disk_read: Some(0.0),
            disk_write: Some(2_500_000.0),
            net_in: None,
            net_out: None,
            limited: false,
            thread_names: Arc::from(Vec::new()),
            in_folder: None,
        }
    }

    fn host() -> Host {
        Host {
            cpu: Some(23.4),
            cores: 8,
            mem_used: 8 << 30,
            mem_total: 16 << 30,
            net: Some((1_200_000.0, 40_000.0)),
        }
    }

    fn procs() -> Vec<Proc> {
        let mut quiet = proc(30, "Quiet", Some(0.0), 10 << 20);
        quiet.in_folder = Some("working folder".into());
        vec![
            proc(10, "Safari", Some(12.5), 1 << 30),
            proc(20, "Mail", None, 200 << 20),
            quiet,
            proc(40, "safaridriver", Some(50.0), 5 << 20),
        ]
    }

    #[test]
    fn selects_sorts_and_cuts() {
        let all = procs();
        let pids = |v: Vec<&Proc>| v.iter().map(|p| p.pid).collect::<Vec<_>>();
        assert_eq!(
            pids(select(&all, &Target::All, Sort::Cpu, 0).0),
            [40, 10, 30, 20]
        );
        assert_eq!(
            pids(select(&all, &Target::All, Sort::Memory, 0).0),
            [10, 20, 30, 40]
        );
        assert_eq!(
            pids(select(&all, &Target::All, Sort::Name, 0).0),
            [20, 30, 10, 40]
        );
        let (rows, more) = select(&all, &Target::All, Sort::Pid, 2);
        assert_eq!((pids(rows), more), (vec![10, 20], 2));
        let safari = Target::Search("SAFARI".into());
        assert_eq!(pids(select(&all, &safari, Sort::Pid, 0).0), [10, 40]);
        let folder = Target::Folder("/x".into());
        assert_eq!(pids(select(&all, &folder, Sort::Cpu, 0).0), [30]);
    }

    #[test]
    fn list_as_text_and_json() {
        let all = procs();
        let (rows, more) = select(&all, &Target::All, Sort::Cpu, 2);
        let text = list_text(&host(), &rows, more, &Target::All, false);
        assert_eq!(
            text,
            concat!(
                "CPU 23% of 8 cores, memory 8.00 GB of 16.00 GB, network in 1.2 MB/s out 40 KB/s\n",
                "PID    CPU   MEMORY  THREADS  READ     WRITE  IN  OUT  USER  NAME\n",
                " 40  50.0%   5.0 MB        4        2.5 MB/s           me    safaridriver\n",
                " 10  12.5%  1.00 GB        4        2.5 MB/s           me    Safari\n",
                "… and 2 more (--top 0 shows all)\n",
            )
        );
        assert!(!text.contains("secret"));
        let with_args = list_text(&host(), &rows, more, &Target::All, true);
        assert!(with_args.contains("COMMAND") && with_args.contains("--token=secret"));
        let folder = Target::Folder("/x".into());
        let (rows, _) = select(&all, &folder, Sort::Cpu, 0);
        let text = list_text(&host(), &rows, 0, &folder, false);
        assert!(text.contains("Processes using /x:\n") && text.contains("working folder"));
        let json = list_json(&host(), &rows, 0, &folder, false);
        assert!(
            json.starts_with("{\"host\":{\"cpu\":23.4,\"cores\":8,"),
            "{json}"
        );
        assert!(json.contains("\"target\":{\"folder\":\"/x\"}"));
        assert!(json.contains("\"in_folder\":\"working folder\""));
        assert!(!json.contains("args"));
        assert!(
            list_json(&host(), &rows, 0, &folder, true)
                .contains("\"args\":[\"Quiet\",\"--token=secret\"]")
        );
        assert!(
            list_text(&host(), &[], 0, &Target::Search("x".into()), false).ends_with("None.\n")
        );
    }

    #[test]
    fn one_process_as_text_and_json() {
        let all = procs();
        let detail = Detail {
            pid: 10,
            readable: true,
            cwd: Some("/Users/me".into()),
            files: vec!["/Users/me/a \"b\".txt".into()],
            sockets: vec![sys::Socket {
                proto: "TCP",
                local: "192.0.2.1:50000".into(),
                remote: "198.51.100.7:443".into(),
                state: "ESTABLISHED",
            }],
            other: vec![("pipe", 2)],
            threads: vec![sys::Thread {
                name: String::new(),
                cpu: 1.5,
                state: "running",
                cpu_ns: 9,
            }],
        };
        let text = process_text(&all[0], Some(&detail), &all, false, 1_000_000 + 7200);
        assert!(
            text.starts_with("Safari (pid 10)\n  Path        /Applications/Safari.app"),
            "{text}"
        );
        assert!(
            text.contains("  Started     ") && text.contains("(2 hours ago)"),
            "{text}"
        );
        assert!(text.contains("  Disk        read 0 B/s, write 2.5 MB/s\n"));
        assert!(text.contains("  Network     in ?, out ?\n"));
        assert!(text.contains("Open files (1)\n  /Users/me/a \"b\".txt\n"));
        assert!(
            text.contains("TCP    192.0.2.1:50000  → 198.51.100.7:443  ESTABLISHED"),
            "{text}"
        );
        assert!(text.contains("Other: 2 pipe\n"));
        assert!(text.contains("(unnamed)"));
        assert!(!text.contains("secret"));
        let json = process_json(&all[0], Some(&detail), false);
        assert!(json.contains("\"readable\":true,\"cwd\":\"/Users/me\""));
        assert!(json.contains("\"files\":[\"/Users/me/a \\\"b\\\".txt\"]"));
        assert!(json.contains("\"other\":[{\"kind\":\"pipe\",\"count\":2}]"));
        let closed = Detail {
            readable: false,
            ..detail
        };
        assert!(
            process_text(&all[0], Some(&closed), &all, false, 0)
                .ends_with("Only root can look inside another user's process.\n")
        );
        let mut hidden = closed;
        hidden.sockets.extend([
            sys::Socket {
                proto: "UDP",
                local: "[2001:db8::1]:5353".into(),
                remote: String::new(),
                state: "",
            },
            sys::Socket {
                proto: "Unix",
                local: "/var/run/a:b".into(),
                remote: String::new(),
                state: "",
            },
        ]);
        hide_addresses(&mut hidden);
        let ends: Vec<(&str, &str)> = hidden
            .sockets
            .iter()
            .map(|s| (s.local.as_str(), s.remote.as_str()))
            .collect();
        assert_eq!(
            ends,
            [(":50000", ":443"), (":5353", ""), ("/var/run/a:b", "")]
        );
    }

    #[test]
    fn formats() {
        assert_eq!(mem_size(1536 << 20), "1.50 GB");
        assert_eq!(size(999), "999 B");
        assert_eq!(quiet(Some(0.5)), "");
        assert_eq!(quiet(Some(2000.0)), "2 KB/s");
        assert_eq!(ago(100, 40), "1 minute ago");
        assert_eq!(opt_f(Some(1.23456)), "1.23");
        assert_eq!(opt_f(Some(f32::NAN)), "null");
        assert_eq!(json_str("a\u{1}\\"), "\"a\\u0001\\\\\"");
    }

    /// Reads this machine's real processes, on macOS and on Linux alike.
    #[test]
    fn reads_its_own_process() {
        let me = std::process::id() as Pid;
        let (snap, detail) = gather(&Target::Pid(me)).unwrap();
        let p = snap
            .procs
            .iter()
            .find(|p| p.pid == me)
            .expect("own process listed");
        assert!(p.cpu.is_some(), "the second sample has a rate");
        let d = detail.expect("a detail for the selected pid");
        assert_eq!(d.pid, me);
        assert!(d.readable);
        assert!(!d.threads.is_empty());
        let json = run(&Opts {
            arg: Some(me.to_string()),
            top: 20,
            sort: Sort::Cpu,
            args: false,
            addresses: true,
            json: true,
        })
        .unwrap();
        assert!(
            json.contains(&format!("{{\"process\":{{\"pid\":{me},")),
            "{json}"
        );
        assert!(
            run(&Opts {
                arg: Some("999999999".into()),
                top: 20,
                sort: Sort::Cpu,
                args: false,
                addresses: true,
                json: false
            })
            .is_err()
        );
    }

    #[test]
    fn output_is_the_command_line_without_a_terminal() {
        assert!(output(&args("--help")).is_err());
        assert!(output(&args("--version")).is_err());
        assert!(output(&args("--frobnicate")).is_err());
    }
}
