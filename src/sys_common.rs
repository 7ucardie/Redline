//! What both backends answer with, and the few POSIX calls that are the same on macOS and
//! Linux. Reached as `sys::name`: each backend re-exports this module.

use std::mem;
use std::net::IpAddr;

pub type Pid = i32;

pub struct Bsd {
    pub ppid: Pid,
    pub uid: u32,
    pub name: String,
    /// Seconds since the epoch.
    pub start: i64,
}

pub struct Usage {
    /// CPU time used since the process started.
    pub cpu_ns: u64,
    /// The memory the process itself holds. macOS: physical footprint, the number Activity
    /// Monitor shows as Memory. Linux: anonymous plus shared memory.
    pub mem: u64,
    pub disk_read: u64,
    pub disk_write: u64,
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

#[derive(Clone)]
pub struct Thread {
    pub name: String,
    /// Percent of one core. macOS: as the scheduler last measured it. Linux: since the
    /// previous reading of the same process.
    pub cpu: f32,
    pub state: &'static str,
    pub cpu_ns: u64,
}

/// What is known about a process that `bsd` or `usage` refuse to describe. macOS: from `ps`,
/// which ships setuid root. Linux: from the world-readable files in `/proc`.
#[derive(Debug, PartialEq)]
pub struct PsRow {
    pub pid: Pid,
    pub ppid: Pid,
    pub uid: u32,
    pub mem: u64,
    pub cpu_ns: u64,
    pub command: String,
}

pub(crate) fn endpoint(addr: IpAddr, port: u16) -> String {
    match addr {
        a if a.is_unspecified() => format!("*:{port}"),
        IpAddr::V4(a) => format!("{a}:{port}"),
        IpAddr::V6(a) => format!("[{a}]:{port}"),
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
