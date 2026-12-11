//! What a process on a Linux machine is: the kernel's own threads, the daemons found on
//! most servers, interpreters running a script, and where a program was installed from.

use super::{helper_role, script};

pub fn describe(name: &str, path: &str, args: &[String]) -> String {
    // Only the kernel's threads have neither a command line nor an executable. A zombie
    // has neither as well, so the name still has to be one of theirs.
    if path.is_empty()
        && args.is_empty()
        && let Some(text) = kernel_thread(name)
    {
        return text.to_string();
    }
    if let Some(text) = known(name) {
        // Servers that fork per task say which task in their title: "postgres:
        // checkpointer", "nginx: worker process", "sshd: deploy@pts/0".
        let role = args
            .first()
            .and_then(|a| a.split_once(": "))
            .map(|(_, role)| role.trim())
            .filter(|role| !role.is_empty());
        return match role {
            Some(role) => format!("{text} This one: {role}."),
            None => text.to_string(),
        };
    }
    if let Some(what) = helper_role(args, "its app") {
        return what;
    }
    // Without the path, which only the owner and root can read, the name stands in.
    if let Some(what) = script(if path.is_empty() { name } else { path }, args) {
        return what;
    }
    installed_from(path).to_string()
}

fn installed_from(path: &str) -> &'static str {
    const PLACES: [(&str, &str); 12] = [
        ("/snap/", "Installed as a snap."),
        ("/var/lib/snapd/", "Installed as a snap."),
        ("/var/lib/flatpak/", "Installed as a Flatpak."),
        ("/nix/store/", "Installed with Nix."),
        ("/home/linuxbrew/", "Installed with Homebrew."),
        (
            "/usr/local/",
            "Installed by hand or by a third-party installer, outside the system's packages.",
        ),
        (
            "/opt/",
            "Third-party software installed for all users of this machine.",
        ),
        ("/usr/", "Part of the system or one of its packages."),
        ("/bin/", "Part of the system or one of its packages."),
        ("/sbin/", "Part of the system or one of its packages."),
        ("/lib/", "Part of the system or one of its packages."),
        ("/lib64/", "Part of the system or one of its packages."),
    ];
    PLACES
        .iter()
        .find(|(place, _)| path.starts_with(place))
        .map_or("", |(_, what)| what)
}

/// By the start of the name: most carry a CPU number or a device after it, as in
/// "kworker/3:1-events" and "jbd2/sda1-8".
fn kernel_thread(name: &str) -> Option<&'static str> {
    const THREADS: [(&str, &str); 22] = [
        (
            "kworker/",
            "A kernel worker thread: runs deferred work for drivers, filesystems and the rest of the kernel. High CPU here is the kernel busy on behalf of something else.",
        ),
        ("kthreadd", "The parent of every kernel thread."),
        (
            "ksoftirqd/",
            "A kernel thread that handles interrupt work, mostly network packets and timers, when there is too much to do right away.",
        ),
        (
            "migration/",
            "A kernel thread that moves tasks between processor cores.",
        ),
        (
            "rcu_",
            "A kernel thread of RCU, the mechanism that lets the kernel free shared data once no reader uses it.",
        ),
        (
            "kswapd",
            "A kernel thread that frees memory when it runs short. High CPU here means the machine is low on memory.",
        ),
        (
            "khugepaged",
            "A kernel thread that merges small memory pages into huge ones.",
        ),
        ("kcompactd", "A kernel thread that defragments memory."),
        (
            "ksmd",
            "A kernel thread that merges identical memory pages, mostly between virtual machines.",
        ),
        (
            "oom_reaper",
            "A kernel thread that frees the memory of processes killed for running out of it.",
        ),
        (
            "jbd2/",
            "A kernel thread that writes the journal of an ext4 filesystem.",
        ),
        (
            "kdevtmpfs",
            "A kernel thread that keeps the device files in /dev.",
        ),
        ("kauditd", "A kernel thread that passes on audit records."),
        (
            "khungtaskd",
            "A kernel thread that reports tasks stuck for too long.",
        ),
        (
            "watchdog",
            "A kernel thread that checks a processor core is not stuck.",
        ),
        (
            "cpuhp/",
            "A kernel thread that brings a processor core up or down.",
        ),
        (
            "irq/",
            "A kernel thread that handles the interrupts of one device.",
        ),
        ("kblockd", "A kernel worker for disk requests."),
        (
            "writeback",
            "A kernel worker that writes changed file data to disk.",
        ),
        (
            "scsi_eh_",
            "A kernel thread that recovers from errors on a disk controller.",
        ),
        (
            "xfsaild/",
            "A kernel thread that writes the journal of an XFS filesystem.",
        ),
        ("btrfs-", "A kernel worker of a Btrfs filesystem."),
    ];
    THREADS
        .iter()
        .find(|(start, _)| name.starts_with(start))
        .map(|(_, what)| *what)
}

/// Daemons whose name says little. Names of 15 bytes are as the kernel cuts them, which is
/// all there is to go on for a process whose path cannot be read.
fn known(name: &str) -> Option<&'static str> {
    Some(match name {
        "systemd" | "init" => {
            "The first process, which starts and supervises every service; as a user's own, it does the same for that login."
        }
        "systemd-journald" | "systemd-journal" | "journald" => {
            "The system log: collects what services and the kernel write."
        }
        "systemd-logind" => "Keeps track of logins, seats and the power button.",
        "systemd-udevd" | "udevd" => {
            "Reacts to devices being plugged in and removed, and names them."
        }
        "systemd-resolved" | "systemd-resolve" => "Looks up host names (DNS) for the machine.",
        "systemd-networkd" | "systemd-network" => "Configures the network interfaces.",
        "systemd-timesyncd" | "systemd-timesyn" => "Keeps the clock in step with time servers.",
        "systemd-oomd" => "Stops services before the machine runs out of memory.",
        "(sd-pam)" => "Holds a login session open for systemd.",
        "dbus-daemon" | "dbus-broker" => {
            "The message bus over which services and desktop programs talk to each other."
        }
        "sshd" | "sshd-session" | "sshd-auth" => {
            "The SSH server: someone is, or can be, logged in remotely."
        }
        "cron" | "crond" => "Runs scheduled jobs (crontab).",
        "atd" => "Runs jobs scheduled for one later time.",
        "rsyslogd" | "syslog-ng" => "Writes system log messages to files or sends them on.",
        "agetty" | "getty" => "Waits for a login on a console.",
        "login" => "A login on a console.",
        "polkitd" => "Decides which users may do privileged things without being root.",
        "NetworkManager" => "Manages network connections.",
        "wpa_supplicant" => "Signs in to Wi-Fi networks.",
        "dhclient" | "dhcpcd" => "Asks the network for an address (DHCP).",
        "chronyd" | "ntpd" => "Keeps the clock in step with time servers.",
        "auditd" => "Writes the kernel's audit records to disk.",
        "irqbalance" => "Spreads device interrupts over the processor cores.",
        "snapd" => "Installs and updates snap packages.",
        "unattended-upgr" | "unattended-upgrade" => "Installs security updates on its own.",
        "packagekitd" => "Installs and updates packages for other programs.",
        "multipathd" => "Keeps several paths to the same storage device in use.",
        "udisksd" => "Mounts and manages disks for desktop sessions.",
        "fail2ban-server" => "Bans addresses that keep failing to log in.",
        "dockerd" => {
            "The Docker daemon: builds images and starts, stops and supervises containers."
        }
        "containerd" => {
            "The container runtime under Docker and Kubernetes: pulls images and runs containers."
        }
        "containerd-shim" | "containerd-shim-runc-v2" => {
            "Stands between the container runtime and one container, so the container survives a restart of the runtime."
        }
        "docker-proxy" => "Forwards a published port from the host into a Docker container.",
        "runc" | "crun" => "Starts a container, then hands it over.",
        "kubelet" => "The Kubernetes agent on a node: runs the pods assigned to it.",
        "kube-proxy" => "Routes Kubernetes service addresses to pods.",
        "kube-apiserver" => "The Kubernetes API: what kubectl and every component talk to.",
        "etcd" => "A consistent key-value store, where Kubernetes keeps its state.",
        "podman" | "conmon" => "Runs or watches over a Podman container.",
        "nginx" => "The nginx web server and reverse proxy.",
        "apache2" | "httpd" => "The Apache web server.",
        "caddy" => "The Caddy web server and reverse proxy.",
        "haproxy" => "The HAProxy load balancer.",
        "envoy" => "The Envoy proxy.",
        "traefik" => "The Traefik reverse proxy.",
        "postgres" | "postmaster" => "The PostgreSQL database server.",
        "mysqld" | "mariadbd" => "The MySQL or MariaDB database server.",
        "mongod" => "The MongoDB database server.",
        "redis-server" | "valkey-server" => "The Redis in-memory data store.",
        "memcached" => "The memcached in-memory cache.",
        "clickhouse-server" | "clickhouse-serv" => "The ClickHouse database server.",
        "rabbitmq-server" | "beam.smp" => {
            "The Erlang virtual machine, which runs RabbitMQ, Elixir and Erlang services."
        }
        "php-fpm" => "Runs PHP for a web server.",
        "gunicorn" => "A Python web application server.",
        "prometheus" => "The Prometheus monitoring server: collects metrics.",
        "node_exporter" => "Publishes this machine's metrics for Prometheus.",
        "grafana" | "grafana-server" => "The Grafana dashboard server.",
        "tailscaled" => "The Tailscale VPN daemon.",
        "qemu-system-x86" | "qemu-system-x86_64" | "qemu-system-aarch64" | "qemu-system-aar" => {
            "A virtual machine."
        }
        "libvirtd" => "Manages virtual machines.",
        "tmux: server" | "tmux" => "A tmux terminal session, kept alive in the background.",
        "screen" | "SCREEN" => "A screen terminal session, kept alive in the background.",
        "sudo" | "su" => "Runs a command as another user.",
        "redline" => "This program, or its agent.",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn kernel_threads() {
        assert!(describe("kworker/3:1-events", "", &[]).starts_with("A kernel worker thread"));
        assert!(describe("ksoftirqd/0", "", &[]).contains("interrupt work"));
        assert!(describe("kswapd0", "", &[]).contains("low on memory"));
        assert!(describe("jbd2/sda1-8", "", &[]).contains("ext4"));
        // A program may call itself anything; a kernel thread has no executable.
        assert_eq!(describe("kworker/evil", "/home/me/kworker", &[]), "");
        assert_eq!(describe("mystery", "", &[]), "");
    }

    #[test]
    fn daemons() {
        assert!(
            describe(
                "systemd",
                "/usr/lib/systemd/systemd",
                &args(&["/sbin/init"])
            )
            .starts_with("The first process")
        );
        // As a user without access to root's processes sees it: no path, the name cut short.
        assert!(
            describe(
                "systemd-journal",
                "",
                &args(&["/usr/lib/systemd/systemd-journald"])
            )
            .starts_with("The system log")
        );
        for (name, word) in [
            ("dockerd", "Docker"),
            ("containerd", "container runtime"),
            ("containerd-shim", "one container"),
            ("mysqld", "MySQL"),
            ("redis-server", "Redis"),
            ("cron", "scheduled"),
        ] {
            assert!(describe(name, "", &args(&[name])).contains(word), "{name}");
        }
        assert_eq!(
            describe(
                "sshd",
                "/usr/sbin/sshd",
                &args(&["sshd: /usr/sbin/sshd -D [listener] 0 of 10-100 startups"])
            ),
            "The SSH server: someone is, or can be, logged in remotely. This one: /usr/sbin/sshd -D [listener] 0 of 10-100 startups."
        );
        assert_eq!(
            describe("sshd", "", &args(&["sshd: deploy@pts/0"])),
            "The SSH server: someone is, or can be, logged in remotely. This one: deploy@pts/0."
        );
        assert_eq!(
            describe("postgres", "", &args(&["postgres: checkpointer "])),
            "The PostgreSQL database server. This one: checkpointer."
        );
        assert_eq!(
            describe(
                "postgres",
                "/usr/lib/postgresql/16/bin/postgres",
                &args(&[
                    "/usr/lib/postgresql/16/bin/postgres",
                    "-D",
                    "/var/lib/postgresql/16/main"
                ])
            ),
            "The PostgreSQL database server."
        );
        assert_eq!(
            describe(
                "nginx",
                "/usr/sbin/nginx",
                &args(&["nginx: worker process"])
            ),
            "The nginx web server and reverse proxy. This one: worker process."
        );
    }

    #[test]
    fn scripts_helpers_and_places() {
        assert_eq!(
            describe(
                "python3.12",
                "/usr/bin/python3.12",
                &args(&["python3", "-u", "/srv/app/worker.py"]),
            ),
            "Running worker.py with python3.12."
        );
        // Another user's process: the path is not readable, the arguments are.
        assert_eq!(
            describe("node", "", &args(&["node", "/srv/api/server.js"])),
            "Running server.js with node."
        );
        assert_eq!(
            describe("bash", "/usr/bin/bash", &args(&["-bash"])),
            "An interactive bash shell."
        );
        assert_eq!(
            describe(
                "chrome",
                "/opt/google/chrome/chrome",
                &args(&["chrome", "--type=renderer"])
            ),
            "Renders a tab, window or extension for its app."
        );
        assert_eq!(
            describe("rg", "/usr/bin/rg", &args(&["rg", "x"])),
            "Part of the system or one of its packages."
        );
        assert_eq!(
            describe("tool", "/usr/local/bin/tool", &[])
                .split(',')
                .next(),
            Some("Installed by hand or by a third-party installer")
        );
        assert_eq!(
            describe("code", "/snap/code/174/usr/share/code/code", &[]),
            "Installed as a snap."
        );
        assert_eq!(describe("thing", "/home/me/bin/thing", &[]), "");
    }

    #[test]
    fn no_signatures() {
        let sig = super::super::signature("/usr/bin/ssh");
        assert_eq!(sig.signer, super::super::Signer::Unknown);
        assert!(sig.identifier.is_empty() && sig.team.is_empty() && !sig.hardened);
    }
}
