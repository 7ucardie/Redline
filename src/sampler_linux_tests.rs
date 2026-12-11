//! The sampler against a real Linux `/proc`: the counterparts of the tests in sampler.rs
//! that expect launchd and a macOS layout.

use super::*;

fn me() -> Pid {
    std::process::id() as Pid
}

fn spin(ms: u128) {
    let t = Instant::now();
    let mut x = 0u64;
    while t.elapsed().as_millis() < ms {
        x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
    }
}

#[test]
fn two_samples_give_rates_for_this_process() {
    let mut s = Sampler::new();
    let first = s.sample();
    let mine = first.procs.iter().find(|p| p.pid == me()).expect("listed");
    assert!(mine.cpu.is_none(), "no rate from a single sample");
    assert!(!mine.limited);
    assert!(mine.path.starts_with('/'));
    // The kernel keeps 15 bytes of a name; the sampler completes it from the path.
    assert!(mine.name.len() > 15, "name {}", mine.name);
    assert!(mine.path.ends_with(&mine.name));
    assert_eq!(mine.args[..], std::env::args().collect::<Vec<_>>()[..]);
    assert!(mine.mem.is_some_and(|m| m > 0));
    assert!(mine.start > 1_600_000_000);
    assert_eq!(mine.owner, mine.ppid);
    assert!(mine.threads.is_some_and(|n| n >= 1));
    assert!(mine.net_in.is_none() && first.host.net.is_none());

    spin(400);
    let second = s.sample();
    let mine = second.procs.iter().find(|p| p.pid == me()).expect("listed");
    let cpu = mine.cpu.expect("a rate from two samples");
    // At least this thread spinning, and the other tests' threads with it: the rate is of
    // the whole process, so only the cores bound it.
    let cores = second.host.cores as f32;
    assert!(cpu > 10.0 && cpu < cores * 120.0, "cpu {cpu}");
    assert!(mine.disk_read.is_some() && mine.disk_write.is_some());
    let host = second.host.cpu.expect("ticks advanced while spinning");
    assert!(host > 0.0 && host <= 100.0, "host {host}");
    assert!(second.host.mem_total > second.host.mem_used && second.host.mem_used > 0);
    // Whatever runs as pid 1 here (systemd, or a container's command) is listed by name.
    assert!(
        second
            .procs
            .iter()
            .any(|p| p.pid == 1 && !p.name.is_empty())
    );
}

#[test]
fn another_users_process_is_listed_as_limited() {
    let mut s = Sampler::new();
    s.sample();
    spin(300);
    let snap = s.sample();
    let uid = sys::my_uid();
    // Root is refused only in a container without CAP_SYS_PTRACE; a limited process of
    // another user is then the same sight as for anyone else.
    let Some(other) = snap
        .procs
        .iter()
        .find(|p| p.uid != uid && p.limited && p.cpu.is_some())
    else {
        if uid == 0 {
            eprintln!("running as root: nothing here is limited");
            return;
        }
        assert!(
            snap.procs.iter().all(|p| p.uid == uid || p.limited),
            "a process of another user is not limited"
        );
        eprintln!("no process of another user here: nothing to check");
        return;
    };
    eprintln!(
        "limited row: pid {} {} uid {} cpu {:?} mem {:?} threads {:?} disk {:?} path {:?} args {:?}",
        other.pid,
        other.name,
        other.uid,
        other.cpu,
        other.mem,
        other.threads,
        other.disk_read,
        other.path,
        other.args
    );
    assert!(other.limited);
    assert!(!other.name.is_empty());
    assert!(other.start > 1_600_000_000);
    assert!(other.cpu.is_some() && other.mem.is_some());
    assert!(other.threads.is_none() && other.disk_read.is_none() && other.disk_write.is_none());
    assert!(other.path.is_empty());
    let d = detail(other.pid);
    assert!(!d.readable && d.cwd.is_none() && d.files.is_empty() && d.threads.is_empty());
}

#[test]
fn a_process_is_found_by_the_folder_it_uses() {
    let exe = sys::path(me()).unwrap();
    let bin = exe.rsplit_once('/').unwrap().0.to_string();
    let mut s = Sampler::new();
    s.folder = Some(bin);
    let snap = s.sample();
    let mine = snap.procs.iter().find(|p| p.pid == me()).unwrap();
    assert_eq!(mine.in_folder.as_deref(), Some("runs from here"));
    assert!(snap.procs.iter().any(|p| p.in_folder.is_none()));

    let cwd = sys::cwd(me()).unwrap();
    // Reached only when the binary is built outside the folder the tests run in.
    if !under(&exe, &cwd) {
        assert_eq!(
            folder_use(&cwd, me(), &exe, &[], false).as_deref(),
            Some("working folder")
        );
    }

    let folder = std::env::temp_dir().join(format!("redline-test-{}", me()));
    std::fs::create_dir_all(&folder).unwrap();
    // The real path: the kernel reports open files without symlinks.
    let folder = folder.canonicalize().unwrap();
    let file = std::fs::File::create(folder.join("held.txt")).unwrap();
    assert_eq!(
        folder_use(&folder.to_string_lossy(), me(), &exe, &[], false).as_deref(),
        Some("has held.txt open")
    );
    drop(file);
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(
        folder_use("/nonexistent-folder", me(), "/bin/x", &[], false),
        None
    );
}

#[test]
fn detail_lists_what_this_process_holds() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let file = std::fs::File::open("Cargo.toml").unwrap();
    let d = detail(me());
    assert!(d.readable);
    assert!(d.cwd.is_some());
    assert!(d.files.iter().any(|f| f.ends_with("/Cargo.toml")));
    assert!(
        d.sockets
            .iter()
            .any(|s| s.local == format!("127.0.0.1:{port}") && s.state == "listening")
    );
    assert!(!d.threads.is_empty());
    drop((listener, file));
}
