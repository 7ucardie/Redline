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

/// The AI coding agent this process is, by the program it runs: its name, the name it was
/// started under, or the script an interpreter was given. Claude Code's own binary is named
/// for its version, so its install folder counts too.
pub fn agent(name: &str, path: &str, args: &[String]) -> Option<&'static str> {
    const KNOWN: [(&str, &str); 4] = [
        ("claude", "Claude Code"),
        ("codex", "Codex"),
        ("opencode", "opencode"),
        ("gemini", "Gemini CLI"),
    ];
    let stem = |s: &str| {
        let file = s.rsplit('/').next().unwrap_or(s);
        file.split('.').next().unwrap_or(file).to_string()
    };
    let named = |s: &str| {
        KNOWN
            .iter()
            .find(|(bin, _)| *bin == s)
            .map(|(_, agent)| *agent)
    };
    named(&stem(name))
        .or_else(|| args.iter().take(2).find_map(|arg| named(&stem(arg))))
        .or_else(|| {
            let claude = |s: &str| s.contains("/claude/versions/") || s.contains("/claude-code/");
            (claude(path) || args.iter().take(2).any(|arg| claude(arg))).then_some("Claude Code")
        })
}

/// The `browser_url` in the file AgentsView keeps while it runs (`~/.agentsview/daemon.<pid>.json`):
/// where its page is. The file is another program's and the address goes to the browser, so only
/// an http address made of address characters is taken from it.
pub fn daemon_url(text: &str) -> Option<String> {
    let after = text.split_once("\"browser_url\"")?.1;
    let value = after.trim_start().strip_prefix(':')?.trim_start();
    let url = value.strip_prefix('"')?.split_once('"')?.0;
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let plain = |c: char| c.is_ascii_alphanumeric() || "-._:/[]".contains(c);
    (!rest.is_empty() && rest.chars().all(plain)).then(|| url.trim_end_matches('/').to_string())
}

#[cfg(test)]
mod agent_tests {
    use super::{agent, daemon_url};

    #[test]
    fn agentsview_address_is_taken_from_its_daemon_file_only_as_an_address() {
        // As AgentsView 0.52.0 wrote it on a Mac.
        let daemon = r#"{
  "pid": 5241,
  "address": "127.0.0.1:8080",
  "service": "agentsview",
  "metadata": {
    "api_version": "69",
    "browser_url": "http://127.0.0.1:9123",
    "port": "9123"
  }
}"#;
        assert_eq!(daemon_url(daemon).as_deref(), Some("http://127.0.0.1:9123"));
        let with = |url: &str| daemon_url(&format!(r#"{{"metadata":{{"browser_url":"{url}"}}}}"#));
        assert_eq!(
            with("https://views.example.com/agentsview/").as_deref(),
            Some("https://views.example.com/agentsview")
        );
        assert_eq!(with("javascript:alert(1)"), None);
        assert_eq!(with("file:///etc/passwd"), None);
        assert_eq!(with("http://127.0.0.1:8080/?next=evil"), None);
        assert_eq!(with("http://a b"), None);
        assert_eq!(with("http://"), None);
        assert_eq!(daemon_url("{}"), None);
        assert_eq!(daemon_url(r#"{"browser_url": 8080}"#), None);
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn an_agent_is_known_by_its_program_not_by_a_word_in_its_arguments() {
        assert_eq!(agent("claude", "", &[]), Some("Claude Code"));
        assert_eq!(
            agent("codex", "/opt/homebrew/bin/codex", &args(&["codex"])),
            Some("Codex")
        );
        // Run by an interpreter: the script it was given.
        assert_eq!(
            agent(
                "node",
                "/usr/local/bin/node",
                &args(&["node", "/opt/homebrew/bin/opencode"])
            ),
            Some("opencode")
        );
        assert_eq!(
            agent(
                "node",
                "",
                &args(&["node", "/lib/node_modules/@anthropic-ai/claude-code/cli.js"])
            ),
            Some("Claude Code")
        );
        assert_eq!(
            agent("node", "", &args(&["node", "/x/gemini.js", "--yolo"])),
            Some("Gemini CLI")
        );
        // Claude Code's own binary carries its version as its name.
        assert_eq!(
            agent(
                "2.1.9",
                "/Users/me/.local/share/claude/versions/2.1.9",
                &args(&["claude"])
            ),
            Some("Claude Code")
        );
        assert_eq!(
            agent("2.1.9", "/Users/me/.local/share/claude/versions/2.1.9", &[]),
            Some("Claude Code")
        );
        // As redline-cli saw them on a Mac: Claude Code 2.1.353 and opencode 1.19.6.
        assert_eq!(
            agent(
                "2.1.353",
                "/Users/runner/.local/share/claude/versions/2.1.353",
                &args(&["/Users/runner/.local/bin/claude"])
            ),
            Some("Claude Code")
        );
        assert_eq!(
            agent(
                "opencode.exe",
                "/opt/homebrew/lib/node_modules/opencode-ai/bin/opencode.exe",
                &args(&["/opt/homebrew/bin/opencode"])
            ),
            Some("opencode")
        );
        // Another user's process shows no arguments: the name has to do.
        assert_eq!(agent("opencode.exe", "", &[]), Some("opencode"));
        // A file or a search term that happens to be called claude is not the agent.
        assert_eq!(
            agent("vim", "/usr/bin/vim", &args(&["vim", "notes", "claude"])),
            None
        );
        assert_eq!(
            agent(
                "grep",
                "/usr/bin/grep",
                &args(&["grep", "-r", "codex", "."])
            ),
            None
        );
        assert_eq!(agent("claudette", "", &[]), None);
        assert_eq!(agent("node", "", &args(&["node", "server.js"])), None);
    }
}
