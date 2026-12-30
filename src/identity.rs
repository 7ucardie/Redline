//! What a process is: a plain-language description from its name, path and arguments, the
//! app it belongs to, and who signed it.

#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

#[cfg(target_os = "linux")]
#[path = "identity_linux.rs"]
mod linux;

#[derive(Debug, PartialEq)]
pub struct Bundle {
    /// "Safari" for /Applications/Safari.app.
    pub name: String,
    pub path: String,
    /// The process is the app's own executable, not a helper inside it.
    pub main: bool,
}

/// The outermost .app a path lies in.
pub fn bundle(path: &str) -> Option<Bundle> {
    let end = path.find(".app/")? + 4;
    let bundle = &path[..end];
    let name = bundle.rsplit('/').next()?.strip_suffix(".app")?;
    let inside = &path[end + 1..];
    Some(Bundle {
        name: name.to_string(),
        path: bundle.to_string(),
        main: inside
            .strip_prefix("Contents/MacOS/")
            .is_some_and(|exe| !exe.contains('/')),
    })
}

/// One or two sentences on what this process is for; empty when nothing is known.
#[cfg(target_os = "linux")]
pub fn describe(name: &str, path: &str, args: &[String]) -> String {
    linux::describe(name, path, args)
}

/// One or two sentences on what this process is for; empty when nothing is known.
#[cfg(target_os = "macos")]
pub fn describe(name: &str, path: &str, args: &[String]) -> String {
    if let Some(text) = known(name) {
        return text.to_string();
    }
    let app = bundle(path);
    let owner = app.as_ref().map_or("its app", |b| b.name.as_str());
    if let Some(what) = helper_role(args, owner) {
        return what;
    }
    if let Some(what) = script(path, args) {
        return what;
    }
    if let Some(b) = &app {
        return if b.main {
            format!("The {} app.", b.name)
        } else if path.contains(".xpc/") {
            format!(
                "A service inside {}, started on demand and stopped when idle.",
                b.name
            )
        } else if path.contains(".appex/") {
            format!("An app extension of {}.", b.name)
        } else {
            format!("A helper inside {}.", b.name)
        };
    }
    if let Some(framework) = path
        .strip_prefix("/System/Library/")
        .and_then(|p| p.split('/').find_map(|c| c.strip_suffix(".framework")))
    {
        return format!("Part of macOS: the {framework} framework.");
    }
    const SYSTEM: [&str; 6] = [
        "/System/",
        "/usr/libexec/",
        "/usr/sbin/",
        "/usr/bin/",
        "/sbin/",
        "/bin/",
    ];
    if SYSTEM.iter().any(|p| path.starts_with(p)) {
        return "Part of macOS.".to_string();
    }
    if path.starts_with("/opt/homebrew/") || path.starts_with("/usr/local/Cellar/") {
        return "Installed with Homebrew.".to_string();
    }
    if path.starts_with("/Library/") {
        return "Third-party software installed for all users of this Mac.".to_string();
    }
    String::new()
}

/// Chromium and Electron apps run one process per role and say which on the command line.
fn helper_role(args: &[String], owner: &str) -> Option<String> {
    let role = args.iter().find_map(|a| a.strip_prefix("--type="))?;
    let service = args
        .iter()
        .find_map(|a| a.strip_prefix("--utility-sub-type="))
        .and_then(|s| s.rsplit('.').next());
    Some(match (role, service) {
        ("renderer", _) => format!("Renders a tab, window or extension for {owner}."),
        ("gpu-process", _) => format!("Draws graphics and decodes video for {owner}."),
        ("utility", Some(s)) => format!("{s} for {owner}."),
        ("utility", None) => format!("Background utility for {owner}."),
        (other, _) => format!("{other} helper for {owner}."),
    })
}

/// "Running build.py with python3" for interpreters given a script.
fn script(path: &str, args: &[String]) -> Option<String> {
    const INTERPRETERS: [&str; 12] = [
        "python", "node", "ruby", "perl", "php", "java", "deno", "bun", "bash", "zsh", "sh", "fish",
    ];
    let exe = path.rsplit('/').next()?;
    // python3.12 is python.
    let base = exe.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if !INTERPRETERS.contains(&base.to_lowercase().as_str()) {
        return None;
    }
    let shell = matches!(base, "bash" | "zsh" | "sh" | "fish");
    match args.iter().skip(1).find(|a| !a.starts_with('-')) {
        Some(file) if !(shell && args.iter().any(|a| a == "-c")) => Some(format!(
            "Running {} with {exe}.",
            file.rsplit('/').next().unwrap_or(file)
        )),
        Some(_) => Some(format!("Running a one-line command with {exe}.")),
        None if shell => Some(format!("An interactive {exe} shell.")),
        None => None,
    }
}

/// System processes whose name says little.
fn known(name: &str) -> Option<&'static str> {
    Some(match name {
        "kernel_task" => {
            "The macOS kernel. High CPU here is usually the system holding the processor back to manage heat, not real work."
        }
        "launchd" => "Starts and supervises every other process and background service.",
        "WindowServer" => "Draws everything on screen and routes keyboard and mouse input to apps.",
        "loginwindow" => "Manages your login session: log in, log out, restart and Force Quit.",
        "Dock" => "The Dock, Mission Control and Launchpad.",
        "SystemUIServer" => "Status items on the right of the menu bar.",
        "ControlCenter" => "Control Center and its menu bar icons.",
        "NotificationCenter" => "Notification Center and widgets.",
        "Spotlight" => "The Spotlight search window.",
        "WindowManager" => "Stage Manager and window tiling.",
        "mds" => "Spotlight's metadata server: tracks file changes and coordinates indexing.",
        "mds_stores" => "Spotlight: reads and writes the search index on disk.",
        "mdworker" | "mdworker_shared" => {
            "A Spotlight indexing worker: extracts searchable text and metadata from files."
        }
        "corespotlightd" => "Spotlight's index of app content such as mail and messages.",
        "fseventsd" => "Records file-system changes so apps and Spotlight can react to them.",
        "cfprefsd" => "Reads and writes app preferences on behalf of other processes.",
        "distnoted" => "Delivers notifications between processes.",
        "notifyd" => "Delivers system-wide event notifications between processes.",
        "logd" => "The unified logging system: collects log messages from every process.",
        "syslogd" => "The legacy system log.",
        "configd" => "Maintains network and system configuration and tells apps when it changes.",
        "mDNSResponder" => "DNS lookups and Bonjour discovery for the whole system.",
        "trustd" => "Evaluates certificate trust for secure connections and code signing.",
        "securityd" => "Keychain access and cryptographic operations.",
        "secd" => "Keychain storage and iCloud Keychain syncing.",
        "syspolicyd" => {
            "Gatekeeper: checks apps and downloads against security policy before they run."
        }
        "tccd" => {
            "Privacy permissions: decides which apps may use the camera, microphone, files and contacts."
        }
        "amfid" => "Verifies code signatures when programs start.",
        "sandboxd" => "Records App Sandbox violations.",
        "endpointsecurityd" => "Feeds system events to security software.",
        "opendirectoryd" => "User accounts, groups and directory lookups.",
        "coreaudiod" => "Core Audio: routes sound between apps and audio devices.",
        "bluetoothd" => "Bluetooth connections and devices.",
        "airportd" => "Wi-Fi: scanning, joining networks and roaming.",
        "locationd" => "Location Services.",
        "powerd" => "Power management: sleep, wake and battery state.",
        "diskarbitrationd" => "Mounts and unmounts disks and tells apps about them.",
        "timed" => "Keeps the system clock in sync.",
        "backupd" => "Time Machine backups.",
        "softwareupdated" => "Checks for and installs macOS updates.",
        "nsurlsessiond" => "Background downloads and uploads on behalf of apps.",
        "cloudd" => "CloudKit: syncs app data with iCloud.",
        "bird" => "iCloud Drive syncing.",
        "fileproviderd" => {
            "Cloud-storage folders in Finder, such as iCloud Drive, Dropbox and OneDrive."
        }
        "photoanalysisd" => "Photos: analyses your library for people, scenes and Memories.",
        "photolibraryd" => "The Photos library database and iCloud Photos syncing.",
        "mediaanalysisd" => "Analyses photos and videos for search, Live Text and Visual Look Up.",
        "apsd" => "The connection to Apple's push notification service.",
        "identityservicesd" => "iMessage and FaceTime account and device registration.",
        "imagent" => "The Messages background agent.",
        "sharingd" => "AirDrop, Handoff and other sharing features.",
        "rapportd" => "Communication with your nearby Apple devices for Continuity features.",
        "usernoted" => "Posts notifications from apps to Notification Center.",
        "runningboardd" => "Tracks app lifecycles and the resources apps are allowed to use.",
        "lsd" => "Launch Services: knows which app opens which file type and link.",
        "iconservicesagent" => "Generates and caches app and document icons.",
        "pboard" => "The clipboard.",
        "universalaccessd" => "Accessibility display and input features.",
        "coreduetd" => "Learns usage patterns to schedule background work.",
        "dasd" => "Decides when background tasks may run.",
        "suggestd" => "Siri Suggestions: finds contacts, events and more in your content.",
        "assistantd" => "Handles Siri requests.",
        "spindump" => "Captures stack samples when an app hangs or is force quit.",
        "ReportCrash" => "Writes crash reports.",
        "kernelmanagerd" => "Loads kernel and driver extensions.",
        "symptomsd" => "Collects network diagnostics and usage statistics.",
        "containermanagerd" => "Creates and manages the sandbox containers of apps.",
        "sysmond" => "Supplies process statistics to Activity Monitor.",
        "storagekitd" => "Disk management for Disk Utility and System Settings.",
        "CoreServicesUIAgent" => "Shows system dialogs such as Gatekeeper warnings.",
        "AirPlayXPCHelper" => "AirPlay discovery and streaming.",
        "CommCenter" => "Cellular and telephony services.",
        "VTDecoderXPCService" => "Hardware video decoding on behalf of another app.",
        "VTEncoderXPCService" => "Hardware video encoding on behalf of another app.",
        "QuickLookUIService" | "QuickLookSatellite" => "Quick Look previews.",
        "com.apple.WebKit.WebContent" => {
            "Renders web pages for Safari or another app that shows web content."
        }
        "com.apple.WebKit.Networking" => {
            "Network requests for Safari or another app that shows web content."
        }
        "com.apple.WebKit.GPU" => {
            "Graphics and media for Safari or another app that shows web content."
        }
        "sshd" | "sshd-session" => "The SSH server: someone is, or can be, logged in remotely.",
        "ssh-agent" => "Holds your SSH keys in memory for ssh.",
        "nettop" => "Apple's network sampler. Redline runs it to read traffic per process.",
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub enum Signer {
    /// Ships with macOS or is otherwise Apple's own.
    Apple,
    AppStore,
    /// A developer Apple has identified, by name.
    Developer(String),
    /// Signed without an identity: built locally or by a tool like Homebrew or cargo.
    AdHoc,
    Unsigned,
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Signature {
    pub signer: Signer,
    pub identifier: String,
    pub team: String,
    /// Hardened runtime: the system refuses to load unsigned code into it.
    pub hardened: bool,
}

/// Linux has no code signatures: every program reads as `Unknown`, with nothing filled in.
#[cfg(target_os = "linux")]
pub fn signature(_path: &str) -> Signature {
    Signature {
        signer: Signer::Unknown,
        identifier: String::new(),
        team: String::new(),
        hardened: false,
    }
}

/// Slow (tens of milliseconds, more for big apps): call off the UI thread.
#[cfg(target_os = "macos")]
pub fn signature(path: &str) -> Signature {
    let out = Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=2"])
        .arg(path)
        .stdin(Stdio::null())
        .output();
    match out {
        // codesign describes on stderr.
        Ok(o) => parse_codesign(&String::from_utf8_lossy(&o.stderr)),
        Err(_) => parse_codesign(""),
    }
}

fn parse_codesign(out: &str) -> Signature {
    let field = |key: &str| {
        out.lines()
            .find_map(|l| l.strip_prefix(key))
            .unwrap_or("")
            .to_string()
    };
    let authority = field("Authority=");
    let signer = if out.contains("not signed at all") {
        Signer::Unsigned
    } else if authority.ends_with("Software Signing") {
        Signer::Apple
    } else if authority == "Apple Mac OS Application Signing" {
        Signer::AppStore
    } else if let Some(who) = authority
        .strip_prefix("Developer ID Application: ")
        .or_else(|| authority.strip_prefix("Apple Development: "))
    {
        // "Google LLC (EQHXZ8M8AV)": the team is shown separately.
        Signer::Developer(who.rsplit_once(" (").map_or(who, |(n, _)| n).to_string())
    } else if field("Signature=") == "adhoc" {
        Signer::AdHoc
    } else {
        Signer::Unknown
    };
    let team = field("TeamIdentifier=");
    Signature {
        signer,
        identifier: field("Identifier="),
        team: if team == "not set" {
            String::new()
        } else {
            team
        },
        hardened: out
            .lines()
            .any(|l| l.starts_with("CodeDirectory") && l.contains("runtime")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn bundles() {
        assert_eq!(
            bundle("/Applications/Safari.app/Contents/MacOS/Safari"),
            Some(Bundle {
                name: "Safari".into(),
                path: "/Applications/Safari.app".into(),
                main: true,
            })
        );
        let helper = bundle(
            "/Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework/Versions/1/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper",
        )
        .unwrap();
        assert_eq!(helper.name, "Google Chrome");
        assert!(!helper.main);
        assert_eq!(bundle("/usr/bin/ssh"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn descriptions() {
        assert!(describe("mds_stores", "/System/x", &[]).starts_with("Spotlight"));
        assert_eq!(
            describe(
                "Code Helper (Renderer)",
                "/Applications/Visual Studio Code.app/Contents/Frameworks/Code Helper (Renderer).app/Contents/MacOS/Code Helper (Renderer)",
                &args(&["x", "--type=renderer"]),
            ),
            "Renders a tab, window or extension for Visual Studio Code."
        );
        assert_eq!(
            describe(
                "Google Chrome Helper",
                "/Applications/Google Chrome.app/Contents/Frameworks/x/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper",
                &args(&[
                    "x",
                    "--type=utility",
                    "--utility-sub-type=network.mojom.NetworkService"
                ]),
            ),
            "NetworkService for Google Chrome."
        );
        assert_eq!(
            describe(
                "python3.12",
                "/opt/homebrew/bin/python3.12",
                &args(&["python3", "-u", "/Users/me/build.py", "--fast"]),
            ),
            "Running build.py with python3.12."
        );
        assert_eq!(
            describe("zsh", "/bin/zsh", &args(&["-zsh"])),
            "An interactive zsh shell."
        );
        assert_eq!(
            describe("zsh", "/bin/zsh", &args(&["zsh", "-c", "sleep 5"])),
            "Running a one-line command with zsh."
        );
        assert_eq!(
            describe(
                "Safari",
                "/Applications/Safari.app/Contents/MacOS/Safari",
                &[]
            ),
            "The Safari app."
        );
        assert_eq!(
            describe(
                "SafariBookmarksSyncAgent",
                "/System/Library/CoreServices/SafariSupport.bundle/Contents/MacOS/SafariBookmarksSyncAgent",
                &[]
            ),
            "Part of macOS."
        );
        assert_eq!(
            describe(
                "hidd",
                "/System/Library/PrivateFrameworks/IOKit.framework/Versions/A/Resources/hidd",
                &[]
            ),
            "Part of macOS: the IOKit framework."
        );
        assert_eq!(
            describe("rg", "/opt/homebrew/bin/rg", &args(&["rg", "x"])),
            "Installed with Homebrew."
        );
        assert_eq!(describe("thing", "/Users/me/bin/thing", &[]), "");
    }

    #[test]
    fn signatures() {
        let apple = parse_codesign(
            "Executable=/sbin/launchd\nIdentifier=com.apple.xpc.launchd\nCodeDirectory v=20400 size=1646 flags=0x0(none) hashes=39+9 location=embedded\nSignature size=4202\nAuthority=macOS Software Signing\nAuthority=Apple Code Signing Certification Authority\nAuthority=Apple Root CA\nTeamIdentifier=not set\n",
        );
        assert_eq!(apple.signer, Signer::Apple);
        assert_eq!(apple.identifier, "com.apple.xpc.launchd");
        assert_eq!(apple.team, "");
        assert!(!apple.hardened);

        let dev = parse_codesign(
            "Identifier=com.google.Chrome\nCodeDirectory v=20500 size=1821 flags=0x12a00(kill,restrict,library-validation,runtime) hashes=46+7 location=embedded\nAuthority=Developer ID Application: Google LLC (EQHXZ8M8AV)\nAuthority=Developer ID Certification Authority\nTeamIdentifier=EQHXZ8M8AV\n",
        );
        assert_eq!(dev.signer, Signer::Developer("Google LLC".into()));
        assert_eq!(dev.team, "EQHXZ8M8AV");
        assert!(dev.hardened);

        let adhoc = parse_codesign(
            "Identifier=cargo-5555\nCodeDirectory v=20400 size=193287 flags=0x2(adhoc) hashes=6034+2 location=embedded\nSignature=adhoc\nTeamIdentifier=not set\n",
        );
        assert_eq!(adhoc.signer, Signer::AdHoc);
        assert_eq!(
            parse_codesign("/tmp/x: code object is not signed at all\n").signer,
            Signer::Unsigned
        );
        assert_eq!(parse_codesign("").signer, Signer::Unknown);
    }
}
