//! What a process is executing: runs Apple's `sample` on it and boils the report down to
//! where the time went.

use crate::sys::Pid;
use std::collections::HashMap;
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

pub const SECONDS: u32 = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub name: String,
    pub lib: String,
    pub count: u32,
}

pub struct ThreadStack {
    pub title: String,
    pub samples: u32,
    /// The call chain most samples were in, outermost first.
    pub path: Vec<Frame>,
}

impl ThreadStack {
    /// The name the thread or its dispatch queue was given, or "Thread 8024301" without one.
    pub fn label(&self) -> String {
        let rest = self.title.strip_prefix("Thread_").unwrap_or(&self.title);
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        match rest[digits..].trim_start_matches(':').trim() {
            "" => format!("Thread {}", &rest[..digits]),
            name => name.to_string(),
        }
    }
}

/// A function that was on top of the stack, with how often over all threads.
pub struct Hot {
    pub name: String,
    pub lib: String,
    pub count: u32,
    pub waiting: bool,
}

pub struct Report {
    pub threads: Vec<ThreadStack>,
    pub hot: Vec<Hot>,
    /// Samples over all threads.
    pub total: u32,
    /// The full report as `sample` wrote it.
    pub file: PathBuf,
}

impl Report {
    /// Share of samples spent blocked in the kernel waiting for something, 0 to 1.
    pub fn waiting(&self) -> f32 {
        let waiting: u32 = self.hot.iter().filter(|h| h.waiting).map(|h| h.count).sum();
        waiting as f32 / self.total.max(1) as f32
    }
}

/// Linux has no `sample`: stacks there take perf or gdb, which are rarely installed and
/// need their own permissions.
#[cfg(target_os = "linux")]
pub fn run(_pid: Pid) -> Result<Report, String> {
    Err("stack sampling needs perf or gdb, not supported on Linux yet".to_string())
}

/// Blocks for `SECONDS`. Only works on your own processes unless Redline runs as root.
#[cfg(target_os = "macos")]
pub fn run(pid: Pid) -> Result<Report, String> {
    let file = std::env::temp_dir().join(format!("redline-sample-{pid}.txt"));
    let out = Command::new("/usr/bin/sample")
        .arg(pid.to_string())
        .arg(SECONDS.to_string())
        .args(["-mayDie", "-file"])
        .arg(&file)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run sample: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("sample failed")
            .trim()
            .to_string());
    }
    let text = std::fs::read_to_string(&file).map_err(|e| format!("reading the report: {e}"))?;
    let mut report = parse(&text).ok_or("the report has no call graph")?;
    report.file = file;
    Ok(report)
}

struct Node {
    indent: usize,
    frame: Frame,
    children: Vec<usize>,
}

/// The "Call graph:" section is a tree per thread: each line a sample count and a frame,
/// nested by indentation, with `+ ! : |` drawn in to connect siblings.
pub fn parse(text: &str) -> Option<Report> {
    let mut lines = text.lines().skip_while(|l| !l.starts_with("Call graph:"));
    lines.next()?;
    let mut threads = Vec::new();
    let mut hot: HashMap<(String, String), u32> = HashMap::new();
    let mut title: Option<(String, u32)> = None;
    let mut nodes: Vec<Node> = Vec::new();
    let mut finish = |title: &mut Option<(String, u32)>, nodes: &mut Vec<Node>| {
        if let Some((title, samples)) = title.take() {
            tally(nodes, &mut hot);
            threads.push(ThreadStack {
                title,
                samples,
                path: heaviest(nodes),
            });
        }
        nodes.clear();
    };
    for line in lines {
        if line.starts_with("Total number in stack") || line.starts_with("Binary Images") {
            break;
        }
        let Some(indent) = line.find(|c: char| !" +!:|".contains(c)) else {
            continue;
        };
        let body = &line[indent..];
        let digits = body.bytes().take_while(u8::is_ascii_digit).count();
        let Ok(count) = body[..digits].parse::<u32>() else {
            continue;
        };
        let rest = body[digits..].trim();
        if rest.starts_with("Thread_") {
            finish(&mut title, &mut nodes);
            title = Some((rest.split_whitespace().collect::<Vec<_>>().join(" "), count));
            continue;
        }
        let (name, lib) = match rest.split_once("  (in ") {
            Some((name, tail)) => (name, tail.split(')').next().unwrap_or("")),
            None => (rest.split("  [").next().unwrap_or(rest), ""),
        };
        let parent = nodes.iter().rposition(|n| n.indent < indent);
        nodes.push(Node {
            indent,
            frame: Frame {
                name: name.trim().to_string(),
                lib: lib.to_string(),
                count,
            },
            children: Vec::new(),
        });
        if let Some(p) = parent {
            let me = nodes.len() - 1;
            nodes[p].children.push(me);
        }
    }
    finish(&mut title, &mut nodes);
    if threads.is_empty() {
        return None;
    }
    let mut hot: Vec<Hot> = hot
        .into_iter()
        .map(|((name, lib), count)| Hot {
            waiting: is_waiting(&name),
            name,
            lib,
            count,
        })
        .collect();
    hot.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    Some(Report {
        total: threads.iter().map(|t| t.samples).sum(),
        threads,
        hot,
        file: PathBuf::new(),
    })
}

/// Samples that ended in a frame itself, not in something it called, were on top of the stack
/// there.
fn tally(nodes: &[Node], hot: &mut HashMap<(String, String), u32>) {
    for n in nodes {
        let below: u32 = n.children.iter().map(|&c| nodes[c].frame.count).sum();
        let own = n.frame.count.saturating_sub(below);
        if own > 0 {
            *hot.entry((n.frame.name.clone(), n.frame.lib.clone()))
                .or_default() += own;
        }
    }
}

fn heaviest(nodes: &[Node]) -> Vec<Frame> {
    let mut path = Vec::new();
    // A node whose indent no earlier node undercuts has no parent: a root.
    let mut level: Vec<usize> = (0..nodes.len())
        .filter(|&i| !nodes[..i].iter().any(|n| n.indent < nodes[i].indent))
        .collect();
    while let Some(&top) = level.iter().max_by_key(|&&i| nodes[i].frame.count) {
        path.push(nodes[top].frame.clone());
        level = nodes[top].children.clone();
    }
    path
}

/// Kernel entry points a thread sits in while it has nothing to do.
fn is_waiting(name: &str) -> bool {
    const WAITS: &[&str] = &[
        "mach_msg2_trap",
        "mach_msg_trap",
        "mach_msg_overwrite_trap",
        "__psynch_cvwait",
        "__psynch_mutexwait",
        "__psynch_rw_rdlock",
        "__psynch_rw_wrlock",
        "__workq_kernreturn",
        "__semwait_signal",
        "__semwait_signal_nocancel",
        "semaphore_wait_trap",
        "semaphore_timedwait_trap",
        "__ulock_wait",
        "__ulock_wait2",
        "kevent",
        "kevent64",
        "kevent_id",
        "kevent_qos",
        "__select",
        "__select_nocancel",
        "poll",
        "__poll_nocancel",
        "__sigsuspend",
        "__sigsuspend_nocancel",
        "__sigwait",
        "__wait4",
        "__wait4_nocancel",
        "__accept",
        "__accept_nocancel",
        "__recvfrom",
        "__recvfrom_nocancel",
        "__recvmsg",
        "__read_nocancel",
        "read",
        "__bsdthread_ctl",
        "start_wqthread",
        "__channel_sync",
        "swtch_pri",
    ];
    WAITS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = "Analysis of sampling demo (pid 42) every 1 millisecond
Process:         demo [42]

Call graph:
    1000 Thread_8024301   DispatchQueue_1: com.apple.main-thread  (serial)
    + 1000 start  (in dyld) + 6076  [0x18a1e2b98]
    +   1000 main  (in demo) + 123  [0x100003f00]
    +     700 crunch  (in demo) + 40  [0x100004000]
    +     ! 650 hash_block  (in demo) + 8  [0x100004100]
    +     ! 30 ???  (in demo)  load address 0x100000000 + 0x4200  [0x100004200]
    +     300 wait_for_work  (in demo) + 16  [0x100004300]
    +       300 __psynch_cvwait  (in libsystem_kernel.dylib) + 8  [0x18a520000]
    1000 Thread_8024310: worker
      1000 start_wqthread  (in libsystem_pthread.dylib) + 8  [0x18a560000]
        1000 __workq_kernreturn  (in libsystem_kernel.dylib) + 8  [0x18a521000]

Total number in stack (recursive counted multiple, when >=5):
        5       crunch  (in demo) + 0  [0x100004000]

Sort by top of stack, same collapsed (when >= 5):
        __workq_kernreturn  (in libsystem_kernel.dylib)        1000

Binary Images:
       0x100000000 -        0x100007fff +demo (0) <UUID> /tmp/demo
";

    #[test]
    fn threads_and_their_heaviest_path() {
        let r = parse(REPORT).unwrap();
        assert_eq!(r.threads.len(), 2);
        assert_eq!(r.total, 2000);
        let main = &r.threads[0];
        assert_eq!(
            main.title,
            "Thread_8024301 DispatchQueue_1: com.apple.main-thread (serial)"
        );
        assert_eq!(main.samples, 1000);
        let names: Vec<&str> = main.path.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["start", "main", "crunch", "hash_block"]);
        assert_eq!(main.path[3].lib, "demo");
        assert_eq!(main.path[3].count, 650);
        assert_eq!(
            main.label(),
            "DispatchQueue_1: com.apple.main-thread (serial)"
        );
        assert_eq!(r.threads[1].title, "Thread_8024310: worker");
        assert_eq!(r.threads[1].label(), "worker");
        let unnamed = ThreadStack {
            title: "Thread_77".into(),
            samples: 1,
            path: Vec::new(),
        };
        assert_eq!(unnamed.label(), "Thread 77");
        assert_eq!(r.threads[1].path.len(), 2);
    }

    #[test]
    fn top_of_stack_counts_only_a_frames_own_samples() {
        let r = parse(REPORT).unwrap();
        let hot: Vec<(&str, u32, bool)> = r
            .hot
            .iter()
            .map(|h| (h.name.as_str(), h.count, h.waiting))
            .collect();
        assert_eq!(
            hot,
            [
                ("__workq_kernreturn", 1000, true),
                ("hash_block", 650, false),
                ("__psynch_cvwait", 300, true),
                ("???", 30, false),
                // 700 samples in crunch, 680 of them further down in what it called.
                ("crunch", 20, false),
            ]
        );
        assert!((r.waiting() - 0.65).abs() < 1e-6);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_says_why_there_is_no_sample() {
        let err = run(std::process::id() as Pid).err().expect("no sample");
        assert!(err.contains("not supported on Linux"), "{err}");
    }

    #[test]
    fn text_without_a_call_graph_is_no_report() {
        assert!(parse("sample cannot examine process 1").is_none());
        assert!(parse("Call graph:\n\nBinary Images:\n").is_none());
    }
}
