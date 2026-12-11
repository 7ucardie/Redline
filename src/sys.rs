//! Everything read from the kernel: libproc, sysctl and Mach host statistics. Nothing here
//! changes another process except `signal`.

// libc marks its Mach bindings deprecated in favour of the mach2 crate; a handful of calls do
// not justify another dependency.
#![allow(deprecated)]

use std::ffi::c_void;
use std::mem;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;

pub type Pid = i32;

// Not in the libc crate. Values and layouts from <sys/proc_info.h>; the sizes are checked
// against the kernel's answer in the tests.
const PROC_PIDLISTTHREADS: libc::c_int = 6;
const PROC_PIDFDVNODEPATHINFO: libc::c_int = 2;
const PROC_PIDFDSOCKETINFO: libc::c_int = 3;
const VNODE_FDINFO_SIZE: usize = 1200;
const VNODE_PATH_OFFSET: usize = 176;
const SOCKET_FDINFO_SIZE: usize = 792;
const PATH_MAX: usize = 4096;

/// A fixed-size C char array, whatever shape libc gives it, up to its first NUL.
fn text<T>(field: &T) -> String {
    // SAFETY: any initialised value can be viewed as its own bytes.
    let bytes =
        unsafe { std::slice::from_raw_parts(field as *const T as *const u8, mem::size_of::<T>()) };
    bytes_text(bytes)
}

fn bytes_text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

pub fn all_pids() -> Vec<Pid> {
    // SAFETY: the buffer is as long as the size passed with it.
    unsafe {
        let n = libc::proc_listallpids(std::ptr::null_mut(), 0);
        if n <= 0 {
            return Vec::new();
        }
        // Room for processes that start between the two calls.
        let mut pids = vec![0 as Pid; n as usize + 64];
        let got = libc::proc_listallpids(
            pids.as_mut_ptr() as *mut c_void,
            (pids.len() * mem::size_of::<Pid>()) as libc::c_int,
        );
        pids.truncate(got.max(0) as usize);
        pids
    }
}

pub struct Bsd {
    pub ppid: Pid,
    pub uid: u32,
    pub name: String,
    /// Seconds since the epoch.
    pub start: i64,
}

/// Only for your own processes, or all of them as root.
pub fn bsd(pid: Pid) -> Option<Bsd> {
    // SAFETY: zeroed is a valid proc_bsdinfo and the kernel writes at most `size` bytes.
    let info = unsafe {
        let mut info: libc::proc_bsdinfo = mem::zeroed();
        let size = mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let n = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut info as *mut _ as *mut c_void,
            size,
        );
        if n != size {
            return None;
        }
        info
    };
    let mut name = text(&info.pbi_name);
    if name.is_empty() {
        name = text(&info.pbi_comm);
    }
    Some(Bsd {
        ppid: info.pbi_ppid as Pid,
        uid: info.pbi_uid,
        name,
        start: info.pbi_start_tvsec as i64,
    })
}

pub struct Usage {
    /// CPU time used since the process started.
    pub cpu_ns: u64,
    /// Physical footprint, the number Activity Monitor shows as Memory.
    pub mem: u64,
    pub disk_read: u64,
    pub disk_write: u64,
}

/// Only for your own processes, or all of them as root.
pub fn usage(pid: Pid) -> Option<Usage> {
    // SAFETY: zeroed is a valid rusage_info_v4, the flavor the kernel is asked to fill.
    let ri = unsafe {
        let mut ri: libc::rusage_info_v4 = mem::zeroed();
        let r = libc::proc_pid_rusage(
            pid,
            libc::RUSAGE_INFO_V4,
            &mut ri as *mut _ as *mut libc::rusage_info_t,
        );
        if r != 0 {
            return None;
        }
        ri
    };
    Some(Usage {
        cpu_ns: ticks_to_ns(ri.ri_user_time.saturating_add(ri.ri_system_time)),
        mem: if ri.ri_phys_footprint > 0 {
            ri.ri_phys_footprint
        } else {
            ri.ri_resident_size
        },
        disk_read: ri.ri_diskio_bytesread,
        disk_write: ri.ri_diskio_byteswritten,
    })
}

/// rusage reports CPU time in Mach ticks, which are not nanoseconds on Apple silicon.
fn ticks_to_ns(ticks: u64) -> u64 {
    static TIMEBASE: OnceLock<(u64, u64)> = OnceLock::new();
    let (numer, denom) = *TIMEBASE.get_or_init(|| {
        let mut tb = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: writes the two fields of the struct it is given.
        unsafe { libc::mach_timebase_info(&mut tb) };
        if tb.denom == 0 {
            (1, 1)
        } else {
            (tb.numer as u64, tb.denom as u64)
        }
    });
    (ticks as u128 * numer as u128 / denom as u128) as u64
}

pub fn thread_count(pid: Pid) -> Option<u32> {
    // SAFETY: zeroed is a valid proc_taskinfo and the kernel writes at most `size` bytes.
    unsafe {
        let mut info: libc::proc_taskinfo = mem::zeroed();
        let size = mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        let n = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            &mut info as *mut _ as *mut c_void,
            size,
        );
        (n == size).then_some(info.pti_threadnum as u32)
    }
}

pub fn path(pid: Pid) -> Option<String> {
    let mut buf = [0u8; PATH_MAX];
    // SAFETY: the buffer is as long as the size passed with it.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr() as *mut c_void, PATH_MAX as u32) };
    (n > 0).then(|| bytes_text(&buf[..n as usize]))
}

pub fn cwd(pid: Pid) -> Option<String> {
    // SAFETY: zeroed is a valid proc_vnodepathinfo and the kernel writes at most `size` bytes.
    let info = unsafe {
        let mut info: libc::proc_vnodepathinfo = mem::zeroed();
        let size = mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
        let n = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            &mut info as *mut _ as *mut c_void,
            size,
        );
        if n != size {
            return None;
        }
        info
    };
    Some(text(&info.pvi_cdir.vip_path)).filter(|p| !p.is_empty())
}

/// The largest argument block the kernel hands out, to size the buffer for `args`.
pub fn arg_max() -> usize {
    let mut max: libc::c_int = 0;
    let mut len = mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: `max` is as long as `len` says.
    let r = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            &mut max as *mut _ as *mut c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if r == 0 && max > 0 {
        max as usize
    } else {
        1 << 20
    }
}

/// The command line. `scratch` is reused between calls because the block can be a megabyte.
pub fn args(pid: Pid, scratch: &mut Vec<u8>) -> Option<Vec<String>> {
    let mut len = scratch.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // SAFETY: `scratch` is as long as `len` says.
    let r = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            scratch.as_mut_ptr() as *mut c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if r != 0 {
        return None;
    }
    parse_procargs(&scratch[..len.min(scratch.len())])
}

/// KERN_PROCARGS2: argc, the executable path, NUL padding, the arguments, then the
/// environment. The environment is left unread: it often holds secrets.
pub fn parse_procargs(buf: &[u8]) -> Option<Vec<String>> {
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?);
    let rest = &buf[4..];
    let rest = &rest[rest.iter().position(|&b| b == 0)?..];
    let rest = &rest[rest.iter().position(|&b| b != 0)?..];
    Some(
        rest.split(|&b| b == 0)
            .take(argc.clamp(0, 4096) as usize)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect(),
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct Socket {
    /// "TCP", "UDP", "Unix" or the address family.
    pub proto: &'static str,
    pub local: String,
    pub remote: String,
    pub state: &'static str,
}

pub enum Fd {
    File(String),
    Socket(Socket),
    Other(&'static str),
}

/// Open files and sockets right now. None when the process is not yours to look into.
pub fn fds(pid: Pid) -> Option<Vec<Fd>> {
    let entry = mem::size_of::<libc::proc_fdinfo>();
    // SAFETY: each buffer is as long as the size passed with it.
    unsafe {
        let need = libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0);
        if need <= 0 {
            return None;
        }
        let mut list: Vec<libc::proc_fdinfo> = vec![mem::zeroed(); need as usize / entry + 16];
        let got = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            list.as_mut_ptr() as *mut c_void,
            (list.len() * entry) as libc::c_int,
        );
        if got <= 0 {
            return None;
        }
        list.truncate(got as usize / entry);
        Some(
            list.iter()
                .filter_map(|f| match f.proc_fdtype {
                    1 => vnode_path(pid, f.proc_fd).map(Fd::File),
                    2 => socket(pid, f.proc_fd).map(Fd::Socket),
                    3 => Some(Fd::Other("shared memory")),
                    4 => Some(Fd::Other("semaphore")),
                    5 => Some(Fd::Other("kqueue")),
                    6 => Some(Fd::Other("pipe")),
                    7 => Some(Fd::Other("fsevents")),
                    _ => Some(Fd::Other("other")),
                })
                .collect(),
        )
    }
}

fn vnode_path(pid: Pid, fd: i32) -> Option<String> {
    let mut buf = [0u8; VNODE_FDINFO_SIZE];
    // SAFETY: the buffer is as long as the size passed with it.
    let n = unsafe {
        libc::proc_pidfdinfo(
            pid,
            fd,
            PROC_PIDFDVNODEPATHINFO,
            buf.as_mut_ptr() as *mut c_void,
            VNODE_FDINFO_SIZE as libc::c_int,
        )
    };
    if n as usize != VNODE_FDINFO_SIZE {
        return None;
    }
    Some(bytes_text(&buf[VNODE_PATH_OFFSET..])).filter(|p| !p.is_empty())
}

fn socket(pid: Pid, fd: i32) -> Option<Socket> {
    let mut buf = [0u8; SOCKET_FDINFO_SIZE];
    // SAFETY: the buffer is as long as the size passed with it.
    let n = unsafe {
        libc::proc_pidfdinfo(
            pid,
            fd,
            PROC_PIDFDSOCKETINFO,
            buf.as_mut_ptr() as *mut c_void,
            SOCKET_FDINFO_SIZE as libc::c_int,
        )
    };
    (n as usize == SOCKET_FDINFO_SIZE).then(|| parse_socket(&buf))
}

/// Reads a `struct socket_fdinfo` by offset: libc has no binding for it and its unions make a
/// faithful Rust copy longer than the dozen fields wanted here.
fn parse_socket(b: &[u8; SOCKET_FDINFO_SIZE]) -> Socket {
    // socket_fdinfo.psi, then fields of socket_info, then the soi_proto union.
    const PSI: usize = 24;
    const PROTO: usize = PSI + 240;
    let int = |at: usize| i32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let (protocol, family, kind) = (int(PSI + 156), int(PSI + 160), int(PSI + 232));
    match kind {
        // SOCKINFO_IN and SOCKINFO_TCP: an in_sockinfo, for TCP followed by the state.
        1 | 2 => {
            // Ports are 16 bits in network order, stored in an int.
            let port = |at: usize| u16::from_be_bytes([b[at], b[at + 1]]);
            let v6 = b[PROTO + 24] & 0x2 != 0;
            let addr = |at: usize| -> IpAddr {
                if v6 {
                    let mut a = [0u8; 16];
                    a.copy_from_slice(&b[at..at + 16]);
                    let a = Ipv6Addr::from(a);
                    a.to_ipv4_mapped().map_or(IpAddr::V6(a), IpAddr::V4)
                } else {
                    // in4in6_addr: twelve bytes of padding, then the IPv4 address.
                    IpAddr::V4(Ipv4Addr::new(
                        b[at + 12],
                        b[at + 13],
                        b[at + 14],
                        b[at + 15],
                    ))
                }
            };
            let (fport, lport) = (port(PROTO), port(PROTO + 4));
            let (faddr, laddr) = (addr(PROTO + 32), addr(PROTO + 48));
            let tcp = kind == 2;
            Socket {
                proto: if tcp {
                    "TCP"
                } else if protocol == libc::IPPROTO_UDP {
                    "UDP"
                } else {
                    "IP"
                },
                local: endpoint(laddr, lport),
                remote: if fport == 0 && faddr.is_unspecified() {
                    String::new()
                } else {
                    endpoint(faddr, fport)
                },
                state: if tcp { tcp_state(int(PROTO + 80)) } else { "" },
            }
        }
        // SOCKINFO_UN: two sockaddr_un, ours and the peer's; the path follows len and family.
        3 => Socket {
            proto: "Unix",
            local: bytes_text(&b[PROTO + 18..PROTO + 18 + 104]),
            remote: bytes_text(&b[PROTO + 273..PROTO + 273 + 104]),
            state: "",
        },
        _ => Socket {
            proto: match family {
                libc::AF_SYSTEM => "System",
                libc::AF_ROUTE => "Route",
                libc::AF_NDRV => "Raw",
                _ => "Other",
            },
            local: String::new(),
            remote: String::new(),
            state: "",
        },
    }
}

fn endpoint(addr: IpAddr, port: u16) -> String {
    match addr {
        a if a.is_unspecified() => format!("*:{port}"),
        IpAddr::V4(a) => format!("{a}:{port}"),
        IpAddr::V6(a) => format!("[{a}]:{port}"),
    }
}

fn tcp_state(state: i32) -> &'static str {
    match state {
        0 => "closed",
        1 => "listening",
        2 | 3 => "connecting",
        4 => "connected",
        _ => "closing",
    }
}

#[derive(Clone)]
pub struct Thread {
    pub name: String,
    /// Percent of one core, as the scheduler last measured it.
    pub cpu: f32,
    pub state: &'static str,
    pub cpu_ns: u64,
}

fn thread_handles(pid: Pid, hint: usize) -> Option<Vec<u64>> {
    let mut handles = vec![0u64; hint * 2 + 64];
    // SAFETY: the buffer is as long as the size passed with it.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            PROC_PIDLISTTHREADS,
            0,
            handles.as_mut_ptr() as *mut c_void,
            (handles.len() * 8) as libc::c_int,
        )
    };
    if got <= 0 {
        return None;
    }
    handles.truncate(got as usize / 8);
    Some(handles)
}

fn thread_info(pid: Pid, handle: u64) -> Option<libc::proc_threadinfo> {
    // SAFETY: zeroed is a valid proc_threadinfo and the kernel writes at most `size` bytes.
    unsafe {
        let mut info: libc::proc_threadinfo = mem::zeroed();
        let size = mem::size_of::<libc::proc_threadinfo>() as libc::c_int;
        let n = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTHREADINFO,
            handle,
            &mut info as *mut _ as *mut c_void,
            size,
        );
        (n == size).then_some(info)
    }
}

/// `hint` is the expected number of threads. None when the process is not yours to look into.
pub fn threads(pid: Pid, hint: usize) -> Option<Vec<Thread>> {
    let handles = thread_handles(pid, hint)?;
    Some(
        handles
            .iter()
            .filter_map(|&h| thread_info(pid, h))
            .map(|t| Thread {
                name: text(&t.pth_name),
                // TH_USAGE_SCALE is 1000.
                cpu: t.pth_cpu_usage as f32 / 10.0,
                state: match t.pth_run_state {
                    1 => "running",
                    2 => "stopped",
                    3 => "waiting",
                    4 => "uninterruptible",
                    5 => "halted",
                    _ => "",
                },
                // Unlike rusage, thread times already are nanoseconds.
                cpu_ns: t.pth_user_time.saturating_add(t.pth_system_time),
            })
            .collect(),
    )
}

/// The distinct names a process gave its threads, for searching.
pub fn thread_names(pid: Pid, hint: usize) -> Vec<String> {
    let mut names: Vec<String> = thread_handles(pid, hint)
        .unwrap_or_default()
        .iter()
        .filter_map(|&h| thread_info(pid, h))
        .map(|t| text(&t.pth_name))
        .filter(|n| !n.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The app macOS holds responsible for a process: the browser for its XPC helpers, the
/// terminal for what runs in it. A private call, looked up at run time so that Redline still
/// starts (and falls back to the parent) should a release drop it.
pub fn responsible(pid: Pid) -> Option<Pid> {
    type Lookup = unsafe extern "C" fn(Pid) -> Pid;
    static LOOKUP: OnceLock<Option<Lookup>> = OnceLock::new();
    let lookup = (*LOOKUP.get_or_init(|| {
        // SAFETY: the name is NUL-terminated; when present the symbol has this signature.
        unsafe {
            let sym = libc::dlsym(
                libc::RTLD_DEFAULT,
                c"responsibility_get_pid_responsible_for_pid".as_ptr(),
            );
            (!sym.is_null()).then(|| mem::transmute::<*mut c_void, Lookup>(sym))
        }
    }))?;
    // SAFETY: takes any pid and returns a pid or -1.
    let r = unsafe { lookup(pid) };
    (r > 0 && r != pid).then_some(r)
}

fn host() -> libc::mach_port_t {
    // Every call to mach_host_self adds a port reference, so ask once.
    static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
    // SAFETY: no arguments, returns a port name.
    *HOST.get_or_init(|| unsafe { libc::mach_host_self() })
}

/// CPU ticks over all cores since boot: user, system, idle, nice. The counters are 32 bits
/// and wrap within weeks on a many-core Mac, so only differences mean anything.
pub fn cpu_ticks() -> Option<[u32; 4]> {
    // SAFETY: zeroed is a valid host_cpu_load_info and `count` is its length in integers.
    unsafe {
        let mut info: libc::host_cpu_load_info = mem::zeroed();
        let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
        let r = libc::host_statistics(
            host(),
            libc::HOST_CPU_LOAD_INFO,
            &mut info as *mut _ as libc::host_info_t,
            &mut count,
        );
        (r == 0).then_some(info.cpu_ticks)
    }
}

/// Percent of all cores that was busy between two readings of `cpu_ticks`. None when the
/// kernel has not advanced the counters in between.
pub fn cpu_busy(before: [u32; 4], after: [u32; 4]) -> Option<f32> {
    let [user, system, idle, nice] =
        std::array::from_fn(|i| after[i].wrapping_sub(before[i]) as u64);
    let busy = user + system + nice;
    (busy + idle > 0).then(|| busy as f32 / (busy + idle) as f32 * 100.0)
}

/// (used, total) bytes of memory, used counted the way Activity Monitor does: app memory,
/// wired and compressed.
pub fn memory() -> Option<(u64, u64)> {
    let mut total: u64 = 0;
    let mut len = mem::size_of::<u64>();
    // SAFETY: each out-parameter is as long as the length passed with it.
    let vm = unsafe {
        if libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            &mut total as *mut _ as *mut c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
        let mut vm: libc::vm_statistics64 = mem::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        let r = libc::host_statistics64(
            host(),
            libc::HOST_VM_INFO64,
            &mut vm as *mut _ as libc::host_info64_t,
            &mut count,
        );
        if r != 0 {
            return None;
        }
        vm
    };
    // SAFETY: no arguments beyond the constant.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(0) as u64;
    let pages = (vm.internal_page_count as u64).saturating_sub(vm.purgeable_count as u64)
        + vm.wire_count as u64
        + vm.compressor_page_count as u64;
    Some((pages * page, total))
}

pub fn my_uid() -> u32 {
    // SAFETY: no arguments, cannot fail.
    unsafe { libc::getuid() }
}

pub fn user_name(uid: u32) -> String {
    let mut buf = [0 as libc::c_char; 1024];
    // SAFETY: zeroed is a valid passwd; getpwuid_r points its strings into `buf`, which
    // outlives the read below.
    unsafe {
        let mut pw: libc::passwd = mem::zeroed();
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let r = libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut found);
        if r == 0 && !found.is_null() && !pw.pw_name.is_null() {
            return std::ffi::CStr::from_ptr(pw.pw_name)
                .to_string_lossy()
                .into_owned();
        }
    }
    uid.to_string()
}

/// "2026-12-11 14:03:55" in the local time zone.
pub fn local_time(secs: i64) -> String {
    let mut out = [0u8; 32];
    // SAFETY: zeroed is a valid tm; strftime writes at most `out.len()` bytes.
    let n = unsafe {
        let mut tm: libc::tm = mem::zeroed();
        let t = secs as libc::time_t;
        if libc::localtime_r(&t, &mut tm).is_null() {
            return String::new();
        }
        libc::strftime(
            out.as_mut_ptr() as *mut libc::c_char,
            out.len(),
            c"%Y-%m-%d %H:%M:%S".as_ptr(),
            &tm,
        )
    };
    String::from_utf8_lossy(&out[..n]).into_owned()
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

/// What `ps` knows about a process. macOS ships ps setuid root, so it can report usage for
/// processes of other users that libproc refuses to describe.
#[derive(Debug, PartialEq)]
pub struct PsRow {
    pub pid: Pid,
    pub ppid: Pid,
    pub uid: u32,
    pub mem: u64,
    pub cpu_ns: u64,
    pub command: String,
}

pub fn ps() -> Vec<PsRow> {
    std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,uid=,rss=,time=,comm="])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map(|o| parse_ps(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

pub fn parse_ps(out: &str) -> Vec<PsRow> {
    out.lines()
        .filter_map(|line| {
            let mut rest = line;
            let mut field = || {
                rest = rest.trim_start();
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                let (f, tail) = rest.split_at(end);
                rest = tail;
                f
            };
            let pid = field().parse().ok()?;
            let ppid = field().parse().ok()?;
            let uid = field().parse().ok()?;
            let rss_kib: u64 = field().parse().ok()?;
            let cpu_ns = parse_ps_time(field())?;
            Some(PsRow {
                pid,
                ppid,
                uid,
                mem: rss_kib * 1024,
                cpu_ns,
                // The command comes last because it may contain spaces.
                command: rest.trim().to_string(),
            })
        })
        .collect()
}

/// "87:48.76" (minutes), "1:02:03.50" (hours) or "2-01:02:03" (days) to nanoseconds.
fn parse_ps_time(s: &str) -> Option<u64> {
    let (days, clock) = match s.split_once('-') {
        Some((d, c)) => (d.parse::<f64>().ok()?, c),
        None => (0.0, s),
    };
    let mut secs = 0.0;
    for part in clock.split(':') {
        secs = secs * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(((days * 86400.0 + secs) * 1e9) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> Pid {
        std::process::id() as Pid
    }

    #[test]
    fn procargs_stop_before_the_environment() {
        let mut buf = 2i32.to_ne_bytes().to_vec();
        buf.extend_from_slice(b"/bin/echo\0\0\0\0echo\0hello world\0SECRET=1\0");
        assert_eq!(
            parse_procargs(&buf),
            Some(vec!["echo".to_string(), "hello world".to_string()])
        );
        assert_eq!(parse_procargs(&[1, 0]), None);
    }

    #[test]
    fn ps_rows_and_times() {
        assert_eq!(parse_ps_time("0:01.50"), Some(1_500_000_000));
        assert_eq!(parse_ps_time("87:48.76"), Some(5_268_760_000_000));
        assert_eq!(parse_ps_time("1:00:00.00"), Some(3_600_000_000_000));
        assert_eq!(parse_ps_time("x"), None);
        let rows = parse_ps(
            "    0     0     0  25696  87:48.76 kernel_task\n  378     1   501   9568   0:01.00 /Applications/My App.app/Contents/MacOS/My App\nnonsense\n",
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].command, "kernel_task");
        assert_eq!(rows[1].pid, 378);
        assert_eq!(rows[1].uid, 501);
        assert_eq!(rows[1].mem, 9568 * 1024);
        assert_eq!(
            rows[1].command,
            "/Applications/My App.app/Contents/MacOS/My App"
        );
    }

    #[test]
    fn this_process_is_described() {
        assert!(all_pids().contains(&me()));
        let b = bsd(me()).expect("own bsd info");
        assert_eq!(b.uid, my_uid());
        assert!(b.start > 1_600_000_000);
        assert!(path(me()).is_some_and(|p| p.starts_with('/')));
        assert!(cwd(me()).is_some_and(|p| p.starts_with('/')));
        let mut scratch = vec![0u8; arg_max()];
        assert!(args(me(), &mut scratch).is_some_and(|a| !a.is_empty()));
        assert!(thread_count(me()).is_some_and(|n| n >= 1));
        assert!(!user_name(my_uid()).is_empty());
        assert_eq!(local_time(0).len(), 19);
    }

    #[test]
    fn cpu_time_is_in_nanoseconds() {
        let before = usage(me()).expect("own usage").cpu_ns;
        let t = std::time::Instant::now();
        let mut x = 0u64;
        while t.elapsed().as_millis() < 200 {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
        }
        let burned = usage(me()).expect("own usage").cpu_ns - before;
        // Unconverted Mach ticks would read as about 5 ms on Apple silicon.
        assert!(burned > 150_000_000, "burned {burned} ns");
        assert!(burned < 5_000_000_000, "burned {burned} ns");
    }

    #[test]
    fn own_files_sockets_and_threads_are_listed() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let file = std::fs::File::open("Cargo.toml").unwrap();
        // The thread reports in once it runs: only then has it been given its name.
        let (up_tx, up_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let named = std::thread::Builder::new()
            .name("redline-test-thread".into())
            .spawn(move || {
                up_tx.send(()).unwrap();
                let _ = done_rx.recv();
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
        assert!(sockets.contains(&&Socket {
            proto: "TCP",
            local: format!("127.0.0.1:{port}"),
            remote: String::new(),
            state: "listening",
        }));
        assert!(sockets.iter().any(|s| s.proto == "TCP"
            && s.remote == format!("127.0.0.1:{port}")
            && s.state == "connected"));
        assert!(
            fds.iter()
                .any(|f| matches!(f, Fd::File(p) if p.ends_with("/Cargo.toml")))
        );

        let threads = threads(me(), 8).expect("own threads");
        assert!(threads.iter().any(|t| t.name == "redline-test-thread"));
        assert!(thread_names(me(), 8).contains(&"redline-test-thread".to_string()));
        drop(done_tx);
        named.join().unwrap();
        drop((client, file));
    }

    #[test]
    fn host_statistics_are_sane() {
        assert!(cpu_ticks().is_some());
        assert_eq!(cpu_busy([10, 10, 10, 0], [10, 10, 10, 0]), None);
        assert_eq!(cpu_busy([10, 10, 10, 0], [20, 15, 25, 0]), Some(50.0));
        // The user counter wrapped around.
        assert_eq!(cpu_busy([u32::MAX - 4, 0, 0, 0], [5, 0, 30, 0]), Some(25.0));
        let (used, total) = memory().expect("memory");
        assert!(used > 0 && used < total);
    }
}
