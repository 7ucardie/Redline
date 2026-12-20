//! Everything read from the kernel on Linux: the text files under `/proc`. Nothing here
//! changes another process except `signal`. Every file format has a plain parser with a
//! fixture in the tests; the environment (`/proc/<pid>/environ`) is never opened.

use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::sys_common::endpoint;
// The window is the only caller of some of these, and Linux has none yet.
#[allow(unused_imports)]
pub use crate::sys_common::{
    Bsd, Fd, Pid, PsRow, Socket, Thread, Usage, agent, cpu_busy, daemon_url, local_time, my_uid,
    user_name,
};

/// Lossy because a process name is bytes of the program's choosing, not always UTF-8.
fn read(path: String) -> Option<String> {
    fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Clock ticks per second, the unit of the CPU and start times in `stat`.
fn hz() -> u64 {
    static HZ: OnceLock<u64> = OnceLock::new();
    *HZ.get_or_init(|| {
        // SAFETY: no arguments beyond the constant.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if hz > 0 { hz as u64 } else { 100 }
    })
}

fn ticks_to_ns(ticks: u64) -> u64 {
    (ticks as u128 * 1_000_000_000 / hz() as u128) as u64
}

/// Read once: the kernel derives btime from the wall clock, so it moves when the clock is
/// set, and a start time that moves would make every process look like a recycled pid.
fn boot_time() -> Option<i64> {
    static BOOT: OnceLock<Option<i64>> = OnceLock::new();
    *BOOT.get_or_init(|| parse_btime(&read("/proc/stat".into())?))
}

pub fn all_pids() -> Vec<Pid> {
    let Ok(dir) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect()
}

/// The fields of `/proc/<pid>/stat`, or of one thread's, that Redline uses.
#[derive(Debug, PartialEq)]
pub struct Stat {
    pub comm: String,
    pub state: char,
    pub ppid: Pid,
    /// utime + stime.
    pub cpu_ticks: u64,
    pub threads: u32,
    /// Ticks after boot.
    pub start_ticks: u64,
}

pub fn parse_stat(text: &str) -> Option<Stat> {
    // comm is whatever the program called itself, spaces and parentheses included: only the
    // last ")" ends it.
    let comm = text.get(text.find('(')? + 1..text.rfind(')')?)?;
    let rest: Vec<&str> = text[text.rfind(')')? + 1..]
        .split_ascii_whitespace()
        .collect();
    // Numbered as in proc(5), where pid is 1 and comm 2.
    let field = |n: usize| rest.get(n - 3).copied();
    Some(Stat {
        comm: comm.to_string(),
        state: field(3)?.chars().next()?,
        ppid: field(4)?.parse().ok()?,
        cpu_ticks: field(14)?
            .parse::<u64>()
            .ok()?
            .saturating_add(field(15)?.parse().ok()?),
        threads: field(20)?.parse().ok()?,
        start_ticks: field(22)?.parse().ok()?,
    })
}

#[derive(Debug, PartialEq)]
pub struct Status {
    /// The effective user, as `ps` and macOS report it.
    pub uid: u32,
    pub mem: u64,
}

/// `/proc/<pid>/status`. Memory is RssAnon + RssShmem: what the process itself holds, the
/// closest to the macOS footprint. VmRSS would add RssFile, the mapped pages of executables
/// and libraries that are shared with every other user of them and given back under
/// pressure. Pss would be more exact still, but smaps_rollup is not readable for other
/// users' processes and makes the kernel walk every mapping. VmRSS only where the kernel
/// (before 4.5) does not split it; a kernel thread has neither and holds 0.
pub fn parse_status(text: &str) -> Option<Status> {
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
    };
    let kib = |key: &str| -> Option<u64> { field(key)?.split_whitespace().next()?.parse().ok() };
    let mem = match (kib("RssAnon"), kib("RssShmem")) {
        (Some(anon), shmem) => anon + shmem.unwrap_or(0),
        (None, _) => kib("VmRSS").unwrap_or(0),
    };
    Some(Status {
        uid: field("Uid")?.split_whitespace().nth(1)?.parse().ok()?,
        mem: mem * 1024,
    })
}

/// (read_bytes, write_bytes) of `/proc/<pid>/io`: what reached storage, not what went
/// through read() and write(), which rchar and wchar count, pipes and cache hits included.
pub fn parse_io(text: &str) -> Option<(u64, u64)> {
    let field = |key: &str| -> Option<u64> {
        text.lines()
            .find_map(|l| l.strip_prefix(key))?
            .trim()
            .parse()
            .ok()
    };
    Some((field("read_bytes:")?, field("write_bytes:")?))
}

/// For every process: on Linux `stat` and `status` are world-readable.
pub fn bsd(pid: Pid) -> Option<Bsd> {
    let stat = parse_stat(&read(format!("/proc/{pid}/stat"))?)?;
    let status = parse_status(&read(format!("/proc/{pid}/status"))?)?;
    Some(Bsd {
        ppid: stat.ppid,
        uid: status.uid,
        name: stat.comm,
        start: boot_time()? + (stat.start_ticks / hz()) as i64,
    })
}

/// Whether this process may be looked into: the kernel asks the same of whoever reads
/// `io`, `cwd`, `exe` and where the entries of `fd` point. Not listing `fd`: root in a
/// container without CAP_SYS_PTRACE may list it for anyone and then read none of its links.
fn readable(pid: Pid) -> bool {
    fs::read_link(format!("/proc/{pid}/cwd")).is_ok()
}

/// Only for your own processes, or all of them as root: `io` is not readable otherwise, and
/// a process without disk counters is one the sampler shows as limited, from `ps`.
pub fn usage(pid: Pid) -> Option<Usage> {
    let (disk_read, disk_write) = match fs::read(format!("/proc/{pid}/io")) {
        Ok(io) => parse_io(&String::from_utf8_lossy(&io))?,
        // A kernel built without I/O accounting has no such file for anyone: the process is
        // still ours to look into, only its disk use reads as nothing.
        Err(e) if e.kind() == ErrorKind::NotFound && readable(pid) => (0, 0),
        Err(_) => return None,
    };
    let stat = parse_stat(&read(format!("/proc/{pid}/stat"))?)?;
    let status = parse_status(&read(format!("/proc/{pid}/status"))?)?;
    Some(Usage {
        cpu_ns: ticks_to_ns(stat.cpu_ticks),
        mem: status.mem,
        disk_read,
        disk_write,
    })
}

pub fn thread_count(pid: Pid) -> Option<u32> {
    Some(parse_stat(&read(format!("/proc/{pid}/stat"))?)?.threads)
}

pub fn path(pid: Pid) -> Option<String> {
    let exe = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let exe = exe.to_string_lossy();
    // The kernel's note that the file was replaced since, by an upgrade for instance; the
    // path is still where the program came from.
    Some(exe.strip_suffix(" (deleted)").unwrap_or(&exe).to_string()).filter(|p| !p.is_empty())
}

pub fn cwd(pid: Pid) -> Option<String> {
    let cwd = fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    Some(cwd.to_string_lossy().into_owned()).filter(|p| !p.is_empty())
}

/// The largest argument block the kernel hands out, to size the buffer for `args`.
pub fn arg_max() -> usize {
    // SAFETY: no arguments beyond the constant.
    let max = unsafe { libc::sysconf(libc::_SC_ARG_MAX) };
    if max > 0 { max as usize } else { 2 << 20 }
}

/// The command line, from `cmdline`. `scratch` is reused between calls because the block
/// can be megabytes; what does not fit in it is cut off.
pub fn args(pid: Pid, scratch: &mut [u8]) -> Option<Vec<String>> {
    let mut file = fs::File::open(format!("/proc/{pid}/cmdline")).ok()?;
    let mut len = 0;
    while len < scratch.len() {
        match file.read(&mut scratch[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    parse_cmdline(&scratch[..len])
}

/// `/proc/<pid>/cmdline`: the arguments, each ended by a NUL. None for a kernel thread or a
/// zombie, which have none.
pub fn parse_cmdline(buf: &[u8]) -> Option<Vec<String>> {
    let buf = buf.strip_suffix(&[0]).unwrap_or(buf);
    if buf.is_empty() {
        return None;
    }
    let mut args: Vec<String> = buf
        .split(|&b| b == 0)
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    // A program that writes a title over its arguments (postgres, sshd) leaves the rest of
    // the block as NULs. One empty argument at the end can be real; a run of them is that.
    let filled = args
        .iter()
        .rposition(|a| !a.is_empty())
        .map_or(0, |i| i + 1);
    if args.len() - filled > 1 {
        args.truncate(filled);
    }
    Some(args)
}

/// Where one entry of `/proc/<pid>/fd` points.
#[derive(Debug, PartialEq)]
pub enum Link {
    File(String),
    /// By inode, the key into the socket tables.
    Socket(u64),
    Other(&'static str),
}

pub fn parse_link(link: &str) -> Link {
    let kind = |prefix: &str| {
        link.strip_prefix(prefix)
            .map(|rest| rest.trim_matches(['[', ']']))
    };
    if let Some(inode) = kind("socket:").and_then(|i| i.parse().ok()) {
        Link::Socket(inode)
    } else if kind("pipe:").is_some() {
        Link::Other("pipe")
    } else if link.starts_with("/memfd:") {
        Link::Other("shared memory")
    } else if let Some(what) = kind("anon_inode:") {
        Link::Other(match what {
            "eventpoll" => "epoll",
            "eventfd" => "eventfd",
            "timerfd" => "timerfd",
            "signalfd" => "signalfd",
            "inotify" | "fanotify" => "file watch",
            "io_uring" => "io_uring",
            "pidfd" => "process handle",
            _ => "other",
        })
    } else if link.starts_with('/') {
        Link::File(link.to_string())
    } else {
        Link::Other("other")
    }
}

/// "0100007F:1F90" or its 32-digit IPv6 form, as `/proc/net/tcp` and friends print it.
fn parse_address(text: &str) -> Option<(IpAddr, u16)> {
    let (addr, port) = text.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    // The kernel prints each 32-bit word of the address, which it holds in network order,
    // as a native integer: the native bytes of the number read back are the address.
    let word = |i: usize| -> Option<[u8; 4]> {
        Some(
            u32::from_str_radix(addr.get(i * 8..i * 8 + 8)?, 16)
                .ok()?
                .to_ne_bytes(),
        )
    };
    let addr = match addr.len() {
        8 => IpAddr::V4(Ipv4Addr::from(word(0)?)),
        32 => {
            let mut bytes = [0u8; 16];
            for i in 0..4 {
                bytes[i * 4..i * 4 + 4].copy_from_slice(&word(i)?);
            }
            let v6 = Ipv6Addr::from(bytes);
            // A dual-stack socket talking IPv4.
            v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4)
        }
        _ => return None,
    };
    Some((addr, port))
}

/// The states of `enum tcp_state` in the kernel's <net/tcp_states.h>, in the words the
/// macOS backend uses.
fn tcp_state(state: u8) -> &'static str {
    match state {
        1 => "connected",
        2 | 3 => "connecting",
        7 => "closed",
        10 => "listening",
        _ => "closing",
    }
}

/// `/proc/<pid>/net/tcp`, `tcp6`, `udp` and `udp6`: one socket per line after the header,
/// keyed by inode. `proto` is "TCP" or "UDP".
pub fn parse_inet(text: &str, proto: &'static str) -> Vec<(u64, Socket)> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_ascii_whitespace().collect();
            let (laddr, lport) = parse_address(f.get(1)?)?;
            let (raddr, rport) = parse_address(f.get(2)?)?;
            let state = u8::from_str_radix(f.get(3)?, 16).ok()?;
            let inode = f.get(9)?.parse().ok()?;
            Some((
                inode,
                Socket {
                    proto,
                    local: endpoint(laddr, lport),
                    remote: if rport == 0 && raddr.is_unspecified() {
                        String::new()
                    } else {
                        endpoint(raddr, rport)
                    },
                    state: if proto == "TCP" { tcp_state(state) } else { "" },
                },
            ))
        })
        .collect()
}

/// `/proc/<pid>/net/unix`: "Num RefCount Protocol Flags Type St Inode Path", the path only
/// for a bound socket. The peer is not in this table, so `remote` stays empty.
pub fn parse_unix(text: &str) -> Vec<(u64, Socket)> {
    text.lines()
        .filter_map(|line| {
            let mut rest = line;
            let mut field = || {
                rest = rest.trim_start();
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                let (f, tail) = rest.split_at(end);
                rest = tail;
                f
            };
            field().strip_suffix(':')?;
            let (_refs, _protocol) = (field(), field());
            let flags = u32::from_str_radix(field(), 16).ok()?;
            let _kind = field();
            let state = u8::from_str_radix(field(), 16).ok()?;
            let inode = field().parse().ok()?;
            // __SO_ACCEPTCON, then SS_CONNECTED of <linux/net.h>.
            let state = match (flags & 0x10000 != 0, state) {
                (true, _) => "listening",
                (false, 3) => "connected",
                _ => "",
            };
            Some((
                inode,
                Socket {
                    proto: "Unix",
                    // Last because a path may contain spaces.
                    local: rest.trim().to_string(),
                    remote: String::new(),
                    state,
                },
            ))
        })
        .collect()
}

/// Every socket in the network namespace of `pid`, by inode. Read from the process's own
/// `net` folder so that a process in a container is matched against its own tables.
fn sockets(pid: Pid) -> HashMap<u64, Socket> {
    let table = |file: &str| read(format!("/proc/{pid}/net/{file}")).unwrap_or_default();
    let mut all: HashMap<u64, Socket> = HashMap::new();
    for (file, proto) in [
        ("tcp", "TCP"),
        ("tcp6", "TCP"),
        ("udp", "UDP"),
        ("udp6", "UDP"),
    ] {
        all.extend(parse_inet(&table(file), proto));
    }
    all.extend(parse_unix(&table("unix")));
    // What no descriptor refers to, a connection not yet accepted for instance.
    all.remove(&0);
    all
}

/// Open files and sockets right now. None when the process is not yours to look into.
pub fn fds(pid: Pid) -> Option<Vec<Fd>> {
    if !readable(pid) {
        return None;
    }
    let folder = format!("/proc/{pid}/fd");
    let links: Vec<Link> = fs::read_dir(&folder)
        .ok()?
        .flatten()
        .filter_map(|e| fs::read_link(e.path()).ok())
        .map(|l| parse_link(&l.to_string_lossy()))
        // Listing our own descriptors opens one more, on the listing itself.
        .filter(|l| !matches!(l, Link::File(p) if *p == folder))
        .collect();
    // Only read for a process that has a socket: the tables hold every socket of the machine.
    let mut table: Option<HashMap<u64, Socket>> = None;
    Some(
        links
            .into_iter()
            .map(|link| match link {
                Link::File(path) => Fd::File(path),
                Link::Other(kind) => Fd::Other(kind),
                Link::Socket(inode) => Fd::Socket(
                    table
                        .get_or_insert_with(|| sockets(pid))
                        .get(&inode)
                        .cloned()
                        // Netlink, packet and raw sockets are in none of the tables read.
                        .unwrap_or(Socket {
                            proto: "Other",
                            local: String::new(),
                            remote: String::new(),
                            state: "",
                        }),
                ),
            })
            .collect(),
    )
}

fn tids(pid: Pid) -> Option<Vec<Pid>> {
    Some(
        fs::read_dir(format!("/proc/{pid}/task"))
            .ok()?
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .collect(),
    )
}

/// Percent of one core per thread between two readings of their CPU time. A thread that
/// was not there before has used all of its time since.
pub fn thread_rates(
    before: &HashMap<Pid, u64>,
    after: &HashMap<Pid, u64>,
    secs: f64,
) -> HashMap<Pid, f32> {
    after
        .iter()
        .map(|(tid, &ns)| {
            let used = ns.saturating_sub(before.get(tid).copied().unwrap_or(0));
            (*tid, (used as f64 / 1e9 / secs * 100.0) as f32)
        })
        .collect()
}

/// The previous reading of the threads of one process, to measure the next against.
struct Reading {
    pid: Pid,
    at: Instant,
    cpu_ns: HashMap<Pid, u64>,
    rates: HashMap<Pid, f32>,
}

/// `hint` is unused here. None when the process is not yours to look into: the per-thread
/// files are world-readable, but a process whose files and sockets stay hidden is shown as
/// unreadable as a whole, as on macOS.
pub fn threads(pid: Pid, _hint: usize) -> Option<Vec<Thread>> {
    // Linux keeps no recent usage per thread, so it is measured between calls. Only for
    // the process asked about last: that is the one selected in the window.
    static LAST: Mutex<Option<Reading>> = Mutex::new(None);
    // Over less than this, one 10 ms tick of CPU time reads as a spike.
    const SHORTEST: Duration = Duration::from_millis(250);

    if !readable(pid) {
        return None;
    }
    let now = Instant::now();
    let stats: Vec<(Pid, Stat)> = tids(pid)?
        .into_iter()
        .filter_map(|tid| {
            let stat = parse_stat(&read(format!("/proc/{pid}/task/{tid}/stat"))?)?;
            Some((tid, stat))
        })
        .collect();
    let cpu_ns: HashMap<Pid, u64> = stats
        .iter()
        .map(|(tid, s)| (*tid, ticks_to_ns(s.cpu_ticks)))
        .collect();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let reading = match last.take().filter(|r| r.pid == pid) {
        Some(before) if now.duration_since(before.at) < SHORTEST => before,
        Some(before) => Reading {
            pid,
            at: now,
            rates: thread_rates(
                &before.cpu_ns,
                &cpu_ns,
                now.duration_since(before.at).as_secs_f64(),
            ),
            cpu_ns: cpu_ns.clone(),
        },
        None => Reading {
            pid,
            at: now,
            cpu_ns: cpu_ns.clone(),
            rates: HashMap::new(),
        },
    };
    let threads = stats
        .into_iter()
        .map(|(tid, s)| Thread {
            name: s.comm,
            cpu: reading.rates.get(&tid).copied().unwrap_or(0.0),
            state: match s.state {
                'R' => "running",
                'S' | 'I' => "waiting",
                'D' => "uninterruptible",
                'T' | 't' => "stopped",
                'Z' | 'X' => "halted",
                _ => "",
            },
            cpu_ns: cpu_ns[&tid],
        })
        .collect();
    *last = Some(reading);
    Some(threads)
}

/// The distinct names a process gave its threads, for searching.
pub fn thread_names(pid: Pid, _hint: usize) -> Vec<String> {
    let comm = |path: String| read(path).map(|c| c.trim_end_matches('\n').to_string());
    // A thread that was never named carries the name of the process, which says nothing new.
    let process = comm(format!("/proc/{pid}/comm")).unwrap_or_default();
    let mut names: Vec<String> = tids(pid)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|tid| comm(format!("/proc/{pid}/task/{tid}/comm")))
        .filter(|n| !n.is_empty() && *n != process)
        .collect();
    names.sort();
    names.dedup();
    names
}

/// macOS names an app responsible for a process; Linux has no such notion, so the sampler
/// falls back to the parent.
pub fn responsible(_pid: Pid) -> Option<Pid> {
    None
}

/// The "cpu" line of `/proc/stat` as user, system, idle, nice, to match the macOS
/// counters. System includes interrupts and time stolen by a hypervisor (not idle, and not
/// ours to use); idle includes waiting for I/O.
pub fn parse_cpu(text: &str) -> Option<[u32; 4]> {
    let mut fields = text
        .lines()
        .find_map(|l| l.strip_prefix("cpu "))?
        .split_ascii_whitespace()
        .map(|f| f.parse::<u64>().unwrap_or(0));
    let [user, nice, system, idle] = std::array::from_fn(|_| fields.next());
    // Absent on kernels older than the column.
    let [iowait, irq, softirq, steal] = std::array::from_fn(|_| fields.next().unwrap_or(0));
    // Cut to 32 bits on purpose: `cpu_busy` takes wrapping differences, and those are the
    // same for the low half of a counter as for the whole, as long as fewer than 2^32
    // ticks (months, even on 256 cores) pass between two readings.
    Some([
        user? as u32,
        system?
            .wrapping_add(irq)
            .wrapping_add(softirq)
            .wrapping_add(steal) as u32,
        idle?.wrapping_add(iowait) as u32,
        nice? as u32,
    ])
}

/// The "btime" line of `/proc/stat`: when the machine booted, in seconds since the epoch.
pub fn parse_btime(text: &str) -> Option<i64> {
    text.lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()
}

/// CPU ticks over all cores since boot: user, system, idle, nice. The kernel counts in 64
/// bits; these are the low 32, so only differences mean anything, as on macOS.
pub fn cpu_ticks() -> Option<[u32; 4]> {
    parse_cpu(&read("/proc/stat".into())?)
}

/// (used, total) bytes from `/proc/meminfo`: used is MemTotal - MemAvailable, so the page
/// cache the kernel would give up when asked does not count, as in `free`.
pub fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
    let kib = |key: &str| -> Option<u64> {
        text.lines()
            .find_map(|l| l.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let total = kib("MemTotal:")?;
    Some((
        total.saturating_sub(kib("MemAvailable:")?) * 1024,
        total * 1024,
    ))
}

pub fn memory() -> Option<(u64, u64)> {
    parse_meminfo(&read("/proc/meminfo".into())?)
}

/// The one call that acts on another process: SIGTERM to ask, SIGKILL to force.
pub fn signal(pid: Pid, force: bool) -> std::io::Result<()> {
    let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
    // SAFETY: kill takes any pid and signal number.
    if unsafe { libc::kill(pid, sig) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// CPU and memory of every process from the files anyone may read, for the processes
/// `usage` refuses. No `ps` is run: the name keeps the sampler's fallback in one shape.
pub fn ps() -> Vec<PsRow> {
    all_pids()
        .into_iter()
        .filter_map(|pid| {
            let stat = parse_stat(&read(format!("/proc/{pid}/stat"))?)?;
            let status = parse_status(&read(format!("/proc/{pid}/status"))?)?;
            Some(PsRow {
                pid,
                ppid: stat.ppid,
                uid: status.uid,
                mem: status.mem,
                cpu_ns: ticks_to_ns(stat.cpu_ticks),
                command: stat.comm,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> Pid {
        std::process::id() as Pid
    }

    #[test]
    fn stat_with_spaces_and_parentheses_in_the_name() {
        let line = "4242 (tmux: server) :-) (x) S 1 4242 4242 0 -1 4194624 1520 0 0 0 12 34 0 0 20 0 3 0 86400 10485760 512 18446744073709551615 1 1 0 0 0 0 0 4096 134433281 0 0 0 17 2 0 0 0 0 0 0 0 0 0 0 0 0 0\n";
        assert_eq!(
            parse_stat(line),
            Some(Stat {
                comm: "tmux: server) :-) (x".into(),
                state: 'S',
                ppid: 1,
                cpu_ticks: 46,
                threads: 3,
                start_ticks: 86400,
            })
        );
        let kernel = "17 (kworker/1:0H-events_highpri) I 2 0 0 0 -1 69238880 0 0 0 0 0 7 0 0 0 -20 1 0 31 0 0 18446744073709551615 0 0 0 0 0 0 0 2147483647 0 0 0 0 17 1 0 0 0 0 0 0 0 0 0 0 0 0 0\n";
        let stat = parse_stat(kernel).unwrap();
        assert_eq!(stat.comm, "kworker/1:0H-events_highpri");
        assert_eq!((stat.state, stat.ppid, stat.cpu_ticks), ('I', 2, 7));
        assert_eq!(parse_stat("4242 (cut short) S 1 4242"), None);
        assert_eq!(parse_stat(""), None);
        assert_eq!(parse_stat(") ("), None);
    }

    const STATUS: &str = "Name:\tpostgres\nUmask:\t0077\nState:\tS (sleeping)\nTgid:\t812\nNgid:\t0\nPid:\t812\nPPid:\t1\nTracerPid:\t0\nUid:\t1000\t113\t113\t113\nGid:\t121\t121\t121\t121\nFDSize:\t64\nGroups:\t120 121 \nVmPeak:\t  220340 kB\nVmSize:\t  220340 kB\nVmRSS:\t   29184 kB\nRssAnon:\t    2944 kB\nRssFile:\t   18560 kB\nRssShmem:\t    7680 kB\nVmData:\t    1668 kB\nThreads:\t1\n";

    #[test]
    fn status_gives_the_effective_user_and_own_memory() {
        assert_eq!(
            parse_status(STATUS),
            Some(Status {
                uid: 113,
                mem: (2944 + 7680) * 1024,
            })
        );
        // Before Linux 4.5.
        let old = "Name:\tinit\nUid:\t0\t0\t0\t0\nVmRSS:\t    1200 kB\n";
        assert_eq!(parse_status(old).unwrap().mem, 1200 * 1024);
        let kernel_thread = "Name:\tkthreadd\nUid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\nThreads:\t1\n";
        assert_eq!(parse_status(kernel_thread), Some(Status { uid: 0, mem: 0 }));
        assert_eq!(parse_status("Name:\tx\n"), None);
    }

    #[test]
    fn io_counts_what_reached_storage() {
        let io = "rchar: 4292711\nwchar: 1071\nsyscr: 1326\nsyscw: 22\nread_bytes: 1855488\nwrite_bytes: 4096\ncancelled_write_bytes: 0\n";
        assert_eq!(parse_io(io), Some((1855488, 4096)));
        assert_eq!(parse_io("rchar: 1\n"), None);
    }

    #[test]
    fn cmdline_keeps_empty_arguments_and_drops_title_padding() {
        let args = |list: &[&str]| Some(list.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            parse_cmdline(b"grep\0-e\0\0hello world\0"),
            args(&["grep", "-e", "", "hello world"])
        );
        assert_eq!(parse_cmdline(b"printf\0\0"), args(&["printf", ""]));
        assert_eq!(
            parse_cmdline(b"postgres: checkpointer \0\0\0\0\0\0\0\0"),
            args(&["postgres: checkpointer "])
        );
        assert_eq!(
            parse_cmdline(b"sshd: deploy@pts/0"),
            args(&["sshd: deploy@pts/0"])
        );
        assert_eq!(parse_cmdline(b""), None);
        assert_eq!(parse_cmdline(b"\0"), None);
    }

    #[test]
    fn descriptor_links() {
        assert_eq!(
            parse_link("/var/log/syslog"),
            Link::File("/var/log/syslog".into())
        );
        assert_eq!(
            parse_link("/tmp/gone.txt (deleted)"),
            Link::File("/tmp/gone.txt (deleted)".into())
        );
        assert_eq!(parse_link("socket:[48291]"), Link::Socket(48291));
        assert_eq!(parse_link("pipe:[9911]"), Link::Other("pipe"));
        assert_eq!(parse_link("anon_inode:[eventpoll]"), Link::Other("epoll"));
        assert_eq!(parse_link("anon_inode:inotify"), Link::Other("file watch"));
        assert_eq!(
            parse_link("anon_inode:[pidfd]"),
            Link::Other("process handle")
        );
        assert_eq!(parse_link("anon_inode:bpf-map"), Link::Other("other"));
        assert_eq!(
            parse_link("/memfd:pulseaudio (deleted)"),
            Link::Other("shared memory")
        );
        assert_eq!(parse_link("net:[4026531840]"), Link::Other("other"));
    }

    fn socket(proto: &'static str, local: &str, remote: &str, state: &'static str) -> Socket {
        Socket {
            proto,
            local: local.into(),
            remote: remote.into(),
            state,
        }
    }

    // The tables print addresses in the byte order of the machine; these are from arm64
    // and x86-64.
    #[cfg(target_endian = "little")]
    #[test]
    fn tcp_and_udp_tables() {
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode                                                     \n   0: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 21042 1 0000000000000000 100 0 0 10 0                     \n   1: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 48291 1 0000000000000000 100 0 0 10 0                     \n   2: 0F02000A:D4B2 22D8B85D:01BB 01 00000000:00000000 02:000A7C3E 00000000  1000        0 51822 2 0000000000000000 21 4 30 10 -1                    \n   3: 0F02000A:D4B4 22D8B85D:01BB 02 00000001:00000000 01:00000064 00000001  1000        0 51830 2 0000000000000000 100 0 0 10 -1                    \n   4: 0100007F:1F90 0100007F:C350 08 00000000:00000001 00:00000000 00000000  1000        0 0 1 0000000000000000 20 4 0 10 -1                         \n";
        assert_eq!(
            parse_inet(tcp, "TCP"),
            vec![
                (21042, socket("TCP", "*:22", "", "listening")),
                (48291, socket("TCP", "127.0.0.1:8080", "", "listening")),
                (
                    51822,
                    socket("TCP", "10.0.2.15:54450", "93.184.216.34:443", "connected")
                ),
                (
                    51830,
                    socket("TCP", "10.0.2.15:54452", "93.184.216.34:443", "connecting")
                ),
                (
                    0,
                    socket("TCP", "127.0.0.1:8080", "127.0.0.1:50000", "closing")
                ),
            ]
        );

        let tcp6 = "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 00000000000000000000000000000000:0016 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 21044 1 0000000000000000 100 0 0 10 0\n   1: 0000000000000000FFFF00000100007F:1F90 0000000000000000FFFF00000100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 60111 1 0000000000000000 20 4 30 10 -1\n   2: 00000000000000000000000001000000:0CEA 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000   999        0 33005 1 0000000000000000 100 0 0 10 0\n   3: B80D0120000000000000000001000000:01BB B80D01200000000000000000FF000000:E1F2 01 00000000:00000000 00:00000000 00000000    33        0 70001 1 0000000000000000 20 4 30 10 -1\n";
        assert_eq!(
            parse_inet(tcp6, "TCP"),
            vec![
                (21044, socket("TCP", "*:22", "", "listening")),
                (
                    60111,
                    socket("TCP", "127.0.0.1:8080", "127.0.0.1:50000", "connected")
                ),
                (33005, socket("TCP", "[::1]:3306", "", "listening")),
                (
                    70001,
                    socket(
                        "TCP",
                        "[2001:db8::1]:443",
                        "[2001:db8::ff]:57842",
                        "connected"
                    )
                ),
            ]
        );

        let udp = "   sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n 1234: 3500007F:0035 00000000:0000 07 00000000:00000000 00:00000000 00000000   101        0 19003 2 0000000000000000 0\n 2177: 0F02000A:0044 0102000A:0043 01 00000000:00000000 00:00000000 00000000     0        0 19950 2 0000000000000000 0\n";
        assert_eq!(
            parse_inet(udp, "UDP"),
            vec![
                (19003, socket("UDP", "127.0.0.53:53", "", "")),
                (19950, socket("UDP", "10.0.2.15:68", "10.0.2.1:67", "")),
            ]
        );
        assert!(parse_inet("nonsense\n\n 1: xyz:1 0:0 0A\n", "TCP").is_empty());
    }

    #[test]
    fn unix_table() {
        let unix = "Num       RefCount Protocol Flags    Type St Inode Path\n0000000000000000: 00000002 00000000 00010000 0001 01 15389 /run/dbus/system_bus_socket\n0000000000000000: 00000003 00000000 00000000 0001 03 22871\n0000000000000000: 00000002 00000000 00010000 0001 01 18211 @/tmp/.X11-unix/X0\n0000000000000000: 00000002 00000000 00000000 0002 01 14002 /run/user/1000/My App/notify sock\n0000000000000000: 00000003 00000000 00000000 0001 03 22872 /run/dbus/system_bus_socket\n";
        assert_eq!(
            parse_unix(unix),
            vec![
                (
                    15389,
                    socket("Unix", "/run/dbus/system_bus_socket", "", "listening")
                ),
                (22871, socket("Unix", "", "", "connected")),
                (18211, socket("Unix", "@/tmp/.X11-unix/X0", "", "listening")),
                (
                    14002,
                    socket("Unix", "/run/user/1000/My App/notify sock", "", "")
                ),
                (
                    22872,
                    socket("Unix", "/run/dbus/system_bus_socket", "", "connected")
                ),
            ]
        );
    }

    const PROC_STAT: &str = "cpu  74608 2520 24433 1117073 6176 4054 12 30 0 0\ncpu0 37784 1260 12300 558009 3090 2000 6 15 0 0\ncpu1 36824 1260 12133 559064 3086 2054 6 15 0 0\nintr 4168237 0 9 0 0\nctxt 1990473\nbtime 1765432100\nprocesses 2915\nprocs_running 1\nprocs_blocked 0\nsoftirq 1227661 1 399873 0\n";

    #[test]
    fn host_cpu_line_and_boot_time() {
        assert_eq!(
            parse_cpu(PROC_STAT),
            Some([74608, 24433 + 4054 + 12 + 30, 1117073 + 6176, 2520])
        );
        assert_eq!(parse_btime(PROC_STAT), Some(1765432100));
        // Linux 2.4: four columns.
        assert_eq!(parse_cpu("cpu  10 1 5 100\n"), Some([10, 5, 100, 1]));
        assert_eq!(parse_cpu("cpu0 10 1 5 100\n"), None);
        assert_eq!(parse_btime("cpu  1 2 3 4\n"), None);

        // A counter past 32 bits: the low half still gives the right difference.
        let before = parse_cpu("cpu  4294967290 0 0 100 0 0 0 0\n").unwrap();
        let after = parse_cpu("cpu  4294967301 0 0 133 0 0 0 0\n").unwrap();
        assert_eq!((before[0], after[0]), (u32::MAX - 5, 5));
        assert_eq!(cpu_busy(before, after), Some(25.0));
    }

    #[test]
    fn meminfo_counts_what_cannot_be_given_back() {
        let meminfo = "MemTotal:        8029360 kB\nMemFree:         1203548 kB\nMemAvailable:    6170212 kB\nBuffers:          201312 kB\nCached:          4712340 kB\nSwapTotal:       1048572 kB\n";
        assert_eq!(
            parse_meminfo(meminfo),
            Some(((8029360 - 6170212) * 1024, 8029360 * 1024))
        );
        assert_eq!(parse_meminfo("MemTotal:        8029360 kB\n"), None);
    }

    #[test]
    fn thread_rates_between_two_readings() {
        let before = HashMap::from([(1, 1_000_000_000), (2, 500_000_000)]);
        let after = HashMap::from([(1, 2_000_000_000), (2, 500_000_000), (3, 250_000_000)]);
        let rates = thread_rates(&before, &after, 2.0);
        assert_eq!(rates[&1], 50.0);
        assert_eq!(rates[&2], 0.0);
        // Started in between.
        assert_eq!(rates[&3], 12.5);
    }

    #[test]
    fn this_process_is_described() {
        assert!(all_pids().contains(&me()));
        let b = bsd(me()).expect("own bsd info");
        assert_eq!(b.uid, my_uid());
        assert_eq!(b.ppid, std::os::unix::process::parent_id() as Pid);
        // Cut to the 15 bytes the kernel keeps.
        assert!(b.name.starts_with("redline-"), "name {}", b.name);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        // Started moments ago; the slack is for a wall clock that was set since boot.
        assert!((now - b.start).abs() < 3600, "start {} now {now}", b.start);
        assert_eq!(bsd(me()).unwrap().start, b.start);
        assert!(path(me()).is_some_and(|p| p.starts_with('/')));
        assert!(cwd(me()).is_some_and(|p| p.starts_with('/')));
        let mut scratch = vec![0u8; arg_max()];
        let args = args(me(), &mut scratch).expect("own arguments");
        assert_eq!(args, std::env::args().collect::<Vec<_>>());
        assert!(thread_count(me()).is_some_and(|n| n >= 1));
        assert!(!user_name(my_uid()).is_empty());
        assert_eq!(local_time(0).len(), 19);
        assert_eq!(responsible(me()), None);
        assert!(bsd(-1).is_none() && usage(-1).is_none() && fds(-1).is_none());
    }

    #[test]
    fn cpu_time_is_in_nanoseconds() {
        let before = usage(me()).expect("own usage").cpu_ns;
        let t = Instant::now();
        let mut x = 0u64;
        while t.elapsed().as_millis() < 200 {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
        }
        let burned = usage(me()).expect("own usage").cpu_ns - before;
        // Unconverted clock ticks would read as about 20 ns.
        assert!(burned > 150_000_000, "burned {burned} ns");
        assert!(burned < 5_000_000_000, "burned {burned} ns");
    }

    #[test]
    fn own_memory_and_disk_counters_are_read() {
        let block = std::hint::black_box(vec![1u8; 32 << 20]);
        let u = usage(me()).expect("own usage");
        assert!(u.mem > 32 << 20, "mem {}", u.mem);
        assert!(u.mem < 8 << 30, "mem {}", u.mem);
        drop(block);
        // The fallback describes this process the same way.
        let row = ps().into_iter().find(|r| r.pid == me()).expect("listed");
        assert_eq!(row.uid, my_uid());
        assert!(row.mem > 0 && row.cpu_ns < 3_600_000_000_000);
        assert!(row.command.starts_with("redline-"));
    }

    #[test]
    fn own_files_sockets_and_threads_are_listed() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let listener6 = std::net::TcpListener::bind("[::1]:0").ok();
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let udp_port = udp.local_addr().unwrap().port();
        let unix_path = std::env::temp_dir().join(format!("redline-test-{}.sock", me()));
        let _ = std::fs::remove_file(&unix_path);
        let unix = std::os::unix::net::UnixListener::bind(&unix_path).unwrap();
        let file = std::fs::File::open("Cargo.toml").unwrap();
        // The thread reports in once it runs: only then has it been given its name. It
        // spins so that it has CPU time to show.
        let (up_tx, up_rx) = std::sync::mpsc::channel();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        let named = std::thread::Builder::new()
            // No longer than the 15 bytes the kernel keeps.
            .name("redline-thread".into())
            .spawn(move || {
                up_tx.send(()).unwrap();
                let mut x = 0u64;
                while !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                    x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
                }
            })
            .unwrap();
        up_rx.recv().unwrap();

        let fds = fds(me()).expect("own fds");
        let sockets: Vec<&Socket> = fds
            .iter()
            .filter_map(|f| match f {
                Fd::Socket(s) => Some(s),
                _ => None,
            })
            .collect();
        assert!(
            sockets.contains(&&socket(
                "TCP",
                &format!("127.0.0.1:{port}"),
                "",
                "listening"
            )),
            "{sockets:?}"
        );
        assert!(sockets.iter().any(|s| s.proto == "TCP"
            && s.remote == format!("127.0.0.1:{port}")
            && s.state == "connected"));
        if let Some(l) = &listener6 {
            let port = l.local_addr().unwrap().port();
            assert!(
                sockets.contains(&&socket("TCP", &format!("[::1]:{port}"), "", "listening")),
                "{sockets:?}"
            );
        }
        assert!(
            sockets.contains(&&socket("UDP", &format!("127.0.0.1:{udp_port}"), "", "")),
            "{sockets:?}"
        );
        assert!(
            sockets.contains(&&socket(
                "Unix",
                &unix_path.to_string_lossy(),
                "",
                "listening"
            )),
            "{sockets:?}"
        );
        assert!(
            fds.iter()
                .any(|f| matches!(f, Fd::File(p) if p.ends_with("/Cargo.toml")))
        );
        assert!(
            !fds.iter()
                .any(|f| matches!(f, Fd::File(p) if p.ends_with("/fd")))
        );

        let first = threads(me(), 8).expect("own threads");
        assert!(first.iter().any(|t| t.name == "redline-thread"));
        assert!(thread_names(me(), 8).contains(&"redline-thread".to_string()));
        std::thread::sleep(Duration::from_millis(500));
        let second = threads(me(), 8).expect("own threads");
        let spinning = second
            .iter()
            .find(|t| t.name == "redline-thread")
            .expect("still there");
        // Close to one core, with slack for a loaded machine.
        assert!(
            spinning.cpu > 10.0 && spinning.cpu < 150.0,
            "cpu {}",
            spinning.cpu
        );
        assert!(spinning.cpu_ns > 50_000_000, "cpu_ns {}", spinning.cpu_ns);
        assert_eq!(spinning.state, "running");

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        named.join().unwrap();
        let _ = std::fs::remove_file(&unix_path);
        drop((client, file, unix, udp, listener6));
    }

    #[test]
    fn host_statistics_are_sane() {
        let before = cpu_ticks().expect("cpu ticks");
        let t = Instant::now();
        let mut x = 0u64;
        while t.elapsed().as_millis() < 300 {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
        }
        let busy = cpu_busy(before, cpu_ticks().expect("cpu ticks")).expect("ticks advanced");
        assert!(busy > 0.0 && busy <= 100.0, "busy {busy}");
        let (used, total) = memory().expect("memory");
        assert!(used > 0 && used < total);
        assert!(boot_time().is_some_and(|b| b > 1_600_000_000));
        assert!(hz() >= 100);
    }

    #[test]
    fn another_users_process_is_limited_unless_root() {
        let Some((pid, other)) = all_pids()
            .into_iter()
            .filter_map(|pid| Some((pid, bsd(pid)?)))
            .find(|(_, b)| b.uid != my_uid())
        else {
            eprintln!("no process of another user here: nothing to check");
            return;
        };
        assert!(other.start > 1_600_000_000);
        let row = ps().into_iter().find(|r| r.pid == pid).expect("in ps");
        assert_eq!((row.uid, row.ppid), (other.uid, other.ppid));
        let mut scratch = vec![0u8; arg_max()];
        let seen = (
            usage(pid).is_some(),
            fds(pid).is_some(),
            cwd(pid).is_some(),
            path(pid).is_some(),
            threads(pid, 8).is_some(),
        );
        eprintln!(
            "uid {} looking at pid {pid} ({}) of uid {}: usage, fds, cwd, path, threads readable = {seen:?}; args = {:?}; thread_count = {:?}; ps row mem = {} cpu_ns = {}",
            my_uid(),
            other.name,
            other.uid,
            args(pid, &mut scratch),
            thread_count(pid),
            row.mem,
            row.cpu_ns,
        );
        // What is refused is refused as a whole, or the sampler's "limited" would be half true.
        assert!(seen.0 == seen.1 && seen.1 == seen.4, "{seen:?}");
        // Root sees everything, unless it is the root of a container without CAP_SYS_PTRACE.
        if my_uid() != 0 {
            assert_eq!(seen, (false, false, false, false, false));
        } else {
            assert_eq!(seen.0, seen.2);
        }
    }
}
