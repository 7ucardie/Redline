//! The window: toolbar with search and system meters, the process table, and the inspector
//! that says what the selected process is and what it is doing.

use crate::identity::{self, Signature, Signer};
use crate::menu::{self, Menu, MenuItem};
use crate::module;
use crate::recording::{self, End, Loaded, Options, Status, Target};
use crate::sample::{self, Report};
use crate::sampler::{self, Ctl, Detail, Msg, Proc, Snapshot};
use crate::sys::{self, Pid};
use eframe::egui;
use egui_extras::{Column, TableBuilder};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod playback;
use playback::{Banner, Playback, clock};

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// ⌘F
const SEARCH_KEY: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::F);
const ROW_HEIGHT: f32 = 22.0;
/// Seconds between samples the user can choose from.
const INTERVALS: [u64; 4] = [1, 2, 5, 10];
/// Samples kept for the sparklines.
const HISTORY: usize = 90;
const NOTICE_TIME: Duration = Duration::from_secs(6);
/// The ids of the file panels, which their answers come back with.
const RECORD_TO: &str = "file.record";
const OPEN_RECORDING: &str = "file.open_recording";
const EXPORT_CSV: &str = "file.export_csv";
const EXPORT_JSONL: &str = "file.export_jsonl";
/// How long a recording can be asked to run, in seconds. None: until stopped.
const LENGTHS: [(&str, Option<u64>); 5] = [
    ("1 min", Some(60)),
    ("5 min", Some(300)),
    ("15 min", Some(900)),
    ("1 hour", Some(3600)),
    ("Until I stop", None),
];

const GREEN: egui::Color32 = egui::Color32::from_rgb(0x3C, 0xB4, 0x6E);
const ORANGE: egui::Color32 = egui::Color32::from_rgb(0xE8, 0x9A, 0x3C);
const RED: egui::Color32 = egui::Color32::from_rgb(0xE0, 0x4E, 0x4E);
const BLUE: egui::Color32 = egui::Color32::from_rgb(0x4E, 0x9A, 0xE0);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Col {
    Name,
    Pid,
    Cpu,
    Mem,
    Threads,
    DiskRead,
    DiskWrite,
    NetIn,
    NetOut,
    User,
}

const COLS: [Col; 10] = [
    Col::Name,
    Col::Pid,
    Col::Cpu,
    Col::Mem,
    Col::Threads,
    Col::DiskRead,
    Col::DiskWrite,
    Col::NetIn,
    Col::NetOut,
    Col::User,
];

/// One number per metric column, in the order of `Col::metric`. None: not known.
type Vals = [Option<f64>; 7];

impl Col {
    fn label(self) -> &'static str {
        match self {
            Col::Name => "Process",
            Col::Pid => "PID",
            Col::Cpu => "CPU %",
            Col::Mem => "Memory",
            Col::Threads => "Threads",
            Col::DiskRead => "Disk read",
            Col::DiskWrite => "Disk write",
            Col::NetIn => "Net in",
            Col::NetOut => "Net out",
            Col::User => "User",
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Col::Cpu => "Percent of one core: 400 is four cores flat out",
            Col::Mem => "Physical footprint, as Activity Monitor counts it",
            Col::DiskRead | Col::DiskWrite => "Bytes per second",
            Col::NetIn | Col::NetOut => "Bytes per second, measured by nettop over two seconds",
            _ => "",
        }
    }

    /// The place of a summable column in `Vals`.
    fn metric(self) -> Option<usize> {
        Some(match self {
            Col::Cpu => 0,
            Col::Mem => 1,
            Col::Threads => 2,
            Col::DiskRead => 3,
            Col::DiskWrite => 4,
            Col::NetIn => 5,
            Col::NetOut => 6,
            Col::Name | Col::Pid | Col::User => return None,
        })
    }
}

fn own_vals(p: &Proc) -> Vals {
    [
        p.cpu.map(f64::from),
        p.mem.map(|m| m as f64),
        p.threads.map(f64::from),
        p.disk_read.map(f64::from),
        p.disk_write.map(f64::from),
        p.net_in.map(f64::from),
        p.net_out.map(f64::from),
    ]
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Sort {
    col: Col,
    desc: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    All,
    Mine,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Overview,
    Files,
    Network,
    Threads,
    Sample,
}

#[derive(Debug)]
struct Row {
    /// Index into the snapshot's processes.
    idx: usize,
    depth: u16,
    /// Processes nested under this one, at any depth.
    below: usize,
    open: bool,
    /// The process's own numbers, or those of its whole group while that is folded.
    vals: Vals,
    /// Why the row is listed when its name does not say: the thread the search matched, or
    /// how the process uses the folder being looked into.
    hit: Option<String>,
}

/// What decides which rows are shown and in what order.
/// Something Redline asks a sibling app of the Patina suite to show.
#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    /// Disk usage of this folder (RustDU).
    DiskUsage(PathBuf),
    /// The project this folder belongs to (Hangar).
    Project(PathBuf),
    /// This process, for Contain to act on: Contain asks before it does anything, so Redline
    /// still only reads.
    ContainProcess(i32),
}

struct View<'a> {
    /// Lower-case search words; all must match.
    tokens: &'a [String],
    /// Only this user's processes.
    uid: Option<u32>,
    grouped: bool,
    sort: Sort,
    open: &'a HashSet<Pid>,
    /// Only processes that use the folder being looked into.
    folder: bool,
}

enum Action {
    Select(Pid),
    Toggle(Pid),
    Reveal(String),
    Copy(String),
    Sign(String),
    Sample(Pid),
    OpenReport(PathBuf),
    RustDu(String),
    Hangar(String),
    /// The same two for a row that was right-clicked: its working folder is read then.
    RustDuCwd(Pid),
    HangarCwd(Pid),
    AgentsView,
    Contain(Pid),
    AskKill {
        pid: Pid,
        force: bool,
    },
}

enum Sampling {
    Idle,
    Running {
        pid: Pid,
        rx: Receiver<Result<Report, String>>,
    },
    Done {
        pid: Pid,
        report: Report,
    },
    Failed {
        pid: Pid,
        error: String,
    },
}

struct Kill {
    pid: Pid,
    start: i64,
    name: String,
    force: bool,
}

/// A recording under way, as far as the window knows: the sampler thread feeds it and the
/// writer thread reports back.
struct Recording {
    path: PathBuf,
    target: Target,
    began: Instant,
    limit: Option<Duration>,
    samples: u64,
    bytes: u64,
    /// Stop was asked for; the writer is finishing the file.
    stopping: bool,
    status: Receiver<Status>,
}

/// What the Record dialog holds while it is open.
struct RecordDialog {
    target: Target,
    /// Index into `LENGTHS`.
    length: usize,
    command_lines: bool,
}

/// What was typed after `redline`.
#[derive(Debug, PartialEq)]
enum Start {
    Pid(Pid),
    Recording(PathBuf),
    Folder(PathBuf),
    Search(String),
}

/// A number is a pid, a `.redline` file a recording to play back, a folder the folder whose
/// processes to list, and anything else a search.
fn parse_start(text: &str) -> Start {
    if let Ok(pid) = text.parse() {
        return Start::Pid(pid);
    }
    let path = Path::new(text);
    if is_recording(path) {
        Start::Recording(path.to_path_buf())
    } else if path.is_dir() {
        Start::Folder(path.to_path_buf())
    } else {
        Start::Search(text.to_string())
    }
}

fn is_recording(path: &Path) -> bool {
    let named = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(recording::EXTENSION));
    named && path.is_file()
}

/// What Patina asks the module to show, as on the command line: the protocol has no word for
/// a file, so a recording comes as a folder that is a `.redline` file.
fn request_start(request: module::Request) -> Start {
    match request {
        module::Request::Pid(pid) => Start::Pid(pid),
        module::Request::Search(text) => Start::Search(text),
        module::Request::Folder(path) if is_recording(&path) => Start::Recording(path),
        module::Request::Folder(folder) => Start::Folder(folder),
    }
}

pub struct App {
    /// To wake the window from the threads that work for it.
    ctx: egui::Context,
    /// Inside the Patina window: links go to the host instead of launching another app.
    embedded: bool,
    links: Vec<Link>,
    /// The section is the one on screen; sampling stops while it is not.
    active: bool,
    /// The folder whose processes are shown, resolved.
    folder: Option<String>,
    ctl: Sender<Ctl>,
    rx: Receiver<Msg>,
    snap: Option<Snapshot>,
    detail: Option<Detail>,
    rows: Vec<Row>,
    rows_dirty: bool,
    query: String,
    focus_search: bool,
    scope: Scope,
    grouped: bool,
    sort: Sort,
    /// Groups the user unfolded.
    open: HashSet<Pid>,
    selected: Option<Pid>,
    scroll_to: Option<usize>,
    pane: Pane,
    file_filter: String,
    interval: u64,
    paused: bool,
    host_cpu: VecDeque<f32>,
    host_net: VecDeque<f32>,
    cpu_history: HashMap<Pid, VecDeque<f32>>,
    /// Signature per executable path; None while codesign runs.
    sigs: HashMap<String, Option<Signature>>,
    sig_tx: Sender<(String, Signature)>,
    sig_rx: Receiver<(String, Signature)>,
    sampling: Sampling,
    confirm: Option<Kill>,
    notice: Option<(String, Instant)>,
    /// Like `notice`, for what went well.
    info: Option<(String, Instant)>,
    rustdu: Option<PathBuf>,
    recording: Option<Recording>,
    record_dialog: Option<RecordDialog>,
    /// What to record once the save panel answers, and the folder made for the panel to
    /// open in, removed again if nothing was saved there.
    record_to: Option<(RecordDialog, Option<PathBuf>)>,
    /// The recording that was last saved, and what to say about it.
    saved: Option<(PathBuf, String)>,
    /// The recording being played back instead of the live processes.
    play: Option<Playback>,
    /// An export under way: what to say when it is done.
    exporting: Option<Receiver<Result<String, String>>>,
}

/// The standalone window. `start` is what was typed after `redline`: a pid to open the
/// inspector on, a recording to play back, a folder to list the processes of, or anything
/// else to search for.
pub fn run(start: Option<String>) -> Result<(), Box<dyn std::error::Error>> {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Redline")
            .with_inner_size([1500.0, 900.0])
            .with_min_inner_size([900.0, 500.0])
            .with_app_id("redline")
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/redline.png"))
                    .expect("bundled icon is a valid png"),
            ),
        ..Default::default()
    };
    eframe::run_native(
        "Redline",
        opts,
        Box::new(move |cc| {
            let mut app = App::start(&cc.egui_ctx, false);
            match start.as_deref().map(parse_start) {
                Some(Start::Pid(pid)) => app.show_pid(pid),
                Some(Start::Recording(file)) => app.open_recording(file),
                Some(Start::Folder(folder)) => app.show_folder(folder),
                Some(Start::Search(text)) => app.show_search(&text),
                None => {}
            }
            let bar = menu::Native::new(&cc.egui_ctx);
            Ok(Box::new(Window(app, bar, Suite::default())))
        }),
    )?;
    Ok(())
}

/// The app as the only thing in its own window, with the way to the rest of the suite in the
/// application menu.
struct Window(App, menu::Native, Suite);

/// Whether the suite window is open, and the bundles found when it opened.
#[derive(Default)]
struct Suite {
    open: bool,
    found: Option<Vec<Option<std::path::PathBuf>>>,
}

impl eframe::App for Window {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        for id in self.1.clicked() {
            if id == crate::suite::MENU_ID {
                self.2.open = true;
            } else {
                self.0.menu_action(ctx, &id);
            }
        }
        self.0.logic(ctx, true);
        self.1.set(
            "Redline",
            &crate::suite::with_menu("Redline", self.0.menus()),
        );
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.0.ui(ui);
        let ctx = ui.ctx().clone();
        crate::suite::window(&ctx, &mut self.2.open, "Redline", &mut self.2.found);
    }
}

/// Redline as a module of the Patina window: this process samples and draws, Patina shows
/// what it drew. Returns when Patina says Quit or goes away.
pub fn serve_module() -> std::io::Result<()> {
    module::serve("Redline", VERSION, App::embedded)
}

impl module::Module for App {
    fn logic(&mut self, ctx: &egui::Context, active: bool) {
        App::logic(self, ctx, active);
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        App::ui(self, ui);
    }

    fn menus(&self) -> Vec<Menu> {
        App::menus(self)
    }

    fn menu_action(&mut self, ctx: &egui::Context, id: &str) {
        App::menu_action(self, ctx, id);
    }

    fn take_links(&mut self) -> Vec<module::Link> {
        App::take_links(self)
            .into_iter()
            .map(|link| match link {
                Link::DiskUsage(folder) => module::Link::DiskUsage(folder),
                Link::Project(folder) => module::Link::Project(folder),
                Link::ContainProcess(pid) => module::Link::ContainProcess(pid),
            })
            .collect()
    }

    fn open(&mut self, request: module::Request) {
        match request_start(request) {
            Start::Pid(pid) => self.show_pid(pid),
            Start::Recording(file) => self.open_recording(file),
            Start::Folder(folder) => self.show_folder(folder),
            Start::Search(text) => self.show_search(&text),
        }
    }
}

impl App {
    /// For use inside another window (the Patina suite): links to sibling apps are handed to
    /// the host through `take_links` instead of launching them, and sampling stops while the
    /// section is not on screen.
    pub fn embedded(ctx: &egui::Context) -> Self {
        Self::start(ctx, true)
    }

    fn start(ctx: &egui::Context, embedded: bool) -> Self {
        let wake = ctx.clone();
        let (ctl, rx) = sampler::spawn(move || wake.request_repaint());
        let mut app = App::new(ctl, rx);
        app.ctx = ctx.clone();
        app.embedded = embedded;
        app
    }

    /// Play this recording back instead of showing the processes running now, until it is
    /// closed. Refused while a recording is being made.
    pub fn open_recording(&mut self, path: PathBuf) {
        if self.recording.is_some() {
            self.note("Stop the recording before opening one".to_string());
            return;
        }
        self.close_recording();
        // Also tells the sampler to stop reading what the selected process holds open.
        self.select(None);
        self.confirm = None;
        self.record_dialog = None;
        let live = self.snap.take();
        self.rows.clear();
        self.host_cpu.clear();
        self.host_net.clear();
        self.play = Some(Playback::open(path, &self.ctx, live));
        self.sync_paused();
    }

    /// Back to the processes running now.
    fn close_recording(&mut self) {
        let Some(play) = self.play.take() else { return };
        self.snap = play.live;
        self.selected = None;
        self.detail = None;
        self.rows.clear();
        self.rows_dirty = true;
        self.sync_paused();
    }

    /// The table is frozen, off screen or showing a recording: no snapshots are wanted. A
    /// recording being made is sampled for all the same.
    fn sync_paused(&self) {
        let _ = self.ctl.send(Ctl::Paused(
            self.paused || !self.active || self.play.is_some(),
        ));
    }

    /// Open the inspector on this process.
    pub fn show_pid(&mut self, pid: Pid) {
        // A pid is asked about as it is now, not as it was in a recording.
        self.close_recording();
        self.select(Some(pid));
    }

    /// Search for this text.
    pub fn show_search(&mut self, text: &str) {
        self.query = text.to_string();
        let _ = self
            .ctl
            .send(Ctl::ThreadNames(!self.query.trim().is_empty()));
        self.rows_dirty = true;
    }

    /// List only the processes that run from this folder, work in it, or have a file in it
    /// open. None lists everything again.
    pub fn show_folder(&mut self, folder: impl Into<Option<PathBuf>>) {
        let folder = folder.into();
        if folder.is_some() {
            // Who uses a folder is asked about now, not about a recording.
            self.close_recording();
        }
        // Resolved, because the kernel reports resolved paths (/private/tmp, not /tmp).
        self.folder = folder.map(|f| {
            std::fs::canonicalize(&f)
                .unwrap_or(f)
                .to_string_lossy()
                .into_owned()
        });
        let _ = self.ctl.send(Ctl::Folder(self.folder.clone()));
        self.rows.clear();
        self.rows_dirty = true;
    }

    /// The menus for the state the app is in now: Redline shows them in the macOS menu bar,
    /// and so does Patina while this section is on screen.
    pub fn menus(&self) -> Vec<Menu> {
        let item = MenuItem::action;
        // A recording shows processes that may be gone: nothing is sampled or acted on.
        let live = self.play.is_none();
        let recording = self.recording.is_some();
        let export =
            self.play.as_ref().is_some_and(|p| p.index.is_some()) && self.exporting.is_none();
        let file = vec![
            item("file.record", "Record…").enabled(live && !recording),
            item("file.stop_recording", "Stop Recording").enabled(recording),
            MenuItem::Separator,
            item("file.open_recording", "Open Recording…").enabled(!recording),
            item("file.close_recording", "Close Recording").enabled(!live),
            MenuItem::Separator,
            item("file.export_csv", "Export as CSV…").enabled(export),
            item("file.export_jsonl", "Export as JSON Lines…").enabled(export),
        ];
        let mut view = vec![
            item("view.all", "All Processes").checked(self.scope == Scope::All),
            item("view.mine", "My Processes").checked(self.scope == Scope::Mine),
            MenuItem::Separator,
            item("view.grouped", "Group by App").checked(self.grouped),
            item("view.paused", "Pause")
                .checked(self.paused)
                .enabled(live),
            MenuItem::Submenu(Menu {
                title: "Update Every".to_string(),
                items: INTERVALS
                    .iter()
                    .map(|&secs| {
                        item(&format!("view.interval.{secs}"), &format!("{secs} s"))
                            .checked(self.interval == secs)
                            .enabled(live)
                    })
                    .collect(),
            }),
            MenuItem::Separator,
            item("view.find", "Find…").shortcut(SEARCH_KEY),
        ];
        if self.folder.is_some() {
            view.push(item("view.everything", "Show Every Folder Again"));
        }
        let process = process_items(self.chosen(), self.sibling_links(), live);
        vec![
            Menu {
                title: "File".to_string(),
                items: file,
            },
            Menu {
                title: "View".to_string(),
                items: view,
            },
            Menu {
                title: "Process".to_string(),
                items: process,
            },
        ]
    }

    /// Does what the menu item with this id does. Unknown ids are ignored.
    pub fn menu_action(&mut self, ctx: &egui::Context, id: &str) {
        let (links, live) = (self.sibling_links(), self.play.is_none());
        let process = self
            .chosen()
            .and_then(|p| process_action(id, p, links, live));
        let action = match (id, process) {
            ("file.record", _) => {
                self.ask_record();
                None
            }
            ("file.stop_recording", _) => {
                self.stop_recording();
                None
            }
            ("file.open_recording", _) => {
                self.ask_open();
                None
            }
            ("file.close_recording", _) => {
                self.close_recording();
                None
            }
            ("file.export_csv", _) => {
                self.ask_export(false);
                None
            }
            ("file.export_jsonl", _) => {
                self.ask_export(true);
                None
            }
            ("view.all", _) => {
                self.scope = Scope::All;
                self.rows_dirty = true;
                None
            }
            ("view.mine", _) => {
                self.scope = Scope::Mine;
                self.rows_dirty = true;
                None
            }
            ("view.grouped", _) => {
                self.grouped = !self.grouped;
                self.rows_dirty = true;
                None
            }
            ("view.paused", _) => {
                if self.play.is_none() {
                    self.paused = !self.paused;
                    self.sync_paused();
                }
                None
            }
            ("view.find", _) => {
                self.focus_search = true;
                None
            }
            ("view.everything", _) => {
                self.show_folder(None);
                None
            }
            (_, Some(action)) => Some(action),
            (other, _) => {
                if let Some(secs) = other
                    .strip_prefix("view.interval.")
                    .and_then(|s| s.parse().ok())
                    .filter(|secs| INTERVALS.contains(secs))
                {
                    self.interval = secs;
                    let _ = self.ctl.send(Ctl::Interval(Duration::from_secs(secs)));
                }
                None
            }
        };
        if let Some(action) = action {
            self.apply(action, ctx);
        }
    }

    /// Which sibling apps a process can be inspected in from here.
    fn sibling_links(&self) -> Links {
        Links {
            disk: self.embedded || self.rustdu.is_some(),
            project: self.embedded,
            // Contain takes no target from a command line, so on its own there is nothing to
            // send; a Patina older than revision 2 would drop the link.
            contain: self.embedded && module::revision(&self.ctx).is_none_or(|r| r >= 2),
            agents: agentsview(),
        }
    }

    fn chosen(&self) -> Option<&Proc> {
        let pid = self.selected?;
        self.snap.as_ref()?.procs.iter().find(|p| p.pid == pid)
    }

    /// The requests for sibling apps raised since the last call.
    pub fn take_links(&mut self) -> Vec<Link> {
        std::mem::take(&mut self.links)
    }

    /// Background work for every frame. Keyboard shortcuts are only handled when `active`:
    /// the section is the one on screen.
    pub fn logic(&mut self, ctx: &egui::Context, active: bool) {
        if active != self.active {
            self.active = active;
            self.sync_paused();
        }
        self.poll();
        self.answers(ctx);
        if active {
            self.keys(ctx);
        }
        if self.rows_dirty {
            self.rebuild_rows();
        }
        // Messages go away by themselves, and the time of a recording counts on.
        if self.notice.is_some() || self.info.is_some() || self.recording.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    /// Draws the whole app into `ui`.
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut actions: Vec<Action> = Vec::new();
        self.top_bar(ui);
        self.playback_banner(ui);
        self.status_bar(ui);
        self.inspector(ui, &mut actions);
        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(play) = &mut self.play {
                play.timeline(ui);
                ui.add_space(2.0);
            }
            self.table(ui, &mut actions)
        });
        for a in actions {
            self.apply(a, &ctx);
        }
        self.kill_dialog(&ctx);
        self.record_dialog(&ctx);
    }

    fn new(ctl: Sender<Ctl>, rx: Receiver<Msg>) -> Self {
        let (sig_tx, sig_rx) = mpsc::channel();
        App {
            ctx: egui::Context::default(),
            embedded: false,
            links: Vec::new(),
            active: true,
            folder: None,
            ctl,
            rx,
            snap: None,
            detail: None,
            rows: Vec::new(),
            rows_dirty: false,
            query: String::new(),
            focus_search: false,
            scope: Scope::All,
            grouped: true,
            sort: Sort {
                col: Col::Cpu,
                desc: true,
            },
            open: HashSet::new(),
            selected: None,
            scroll_to: None,
            pane: Pane::Overview,
            file_filter: String::new(),
            interval: 2,
            paused: false,
            host_cpu: VecDeque::new(),
            host_net: VecDeque::new(),
            cpu_history: HashMap::new(),
            sigs: HashMap::new(),
            sig_tx,
            sig_rx,
            sampling: Sampling::Idle,
            confirm: None,
            notice: None,
            info: None,
            rustdu: find_rustdu(),
            recording: None,
            record_dialog: None,
            record_to: None,
            saved: None,
            play: None,
            exporting: None,
        }
    }

    fn poll(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                // One that was under way when a recording was opened: kept for when the
                // recording is closed.
                Msg::Snapshot(snap) if self.play.is_some() => {
                    if let Some(play) = &mut self.play {
                        play.live = Some(snap);
                    }
                }
                Msg::Detail(_) if self.play.is_some() => {}
                Msg::Snapshot(snap) => {
                    if let Some(cpu) = snap.host.cpu {
                        push(&mut self.host_cpu, cpu);
                    }
                    push(&mut self.host_net, snap.host.net.map_or(0.0, |n| n.0 + n.1));
                    self.cpu_history
                        .retain(|pid, _| snap.procs.iter().any(|p| p.pid == *pid));
                    for p in &snap.procs {
                        if let Some(cpu) = p.cpu {
                            push(self.cpu_history.entry(p.pid).or_default(), cpu);
                        }
                    }
                    if let Some(pid) = self.selected
                        && !snap.procs.iter().any(|p| p.pid == pid)
                    {
                        self.note(format!("Process {pid} has exited"));
                        self.select(None);
                    }
                    self.snap = Some(snap);
                    self.rows_dirty = true;
                }
                Msg::Detail(d) => {
                    if self.selected == Some(d.pid) {
                        self.detail = Some(d);
                    }
                }
            }
        }
        while let Ok((path, sig)) = self.sig_rx.try_recv() {
            self.sigs.insert(path, Some(sig));
        }
        if let Sampling::Running { pid, rx } = &self.sampling
            && let Ok(result) = rx.try_recv()
        {
            let pid = *pid;
            self.sampling = match result {
                Ok(report) => Sampling::Done { pid, report },
                Err(error) => Sampling::Failed { pid, error },
            };
        }
        self.poll_recording();
        self.poll_playback();
        if let Some(rx) = &self.exporting
            && let Some(result) = match rx.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("it stopped half way".to_string())),
            }
        {
            self.exporting = None;
            match result {
                Ok(text) => self.tell(text),
                Err(e) => self.note(format!("Export failed: {e}")),
            }
        }
        for message in [&mut self.notice, &mut self.info] {
            if message
                .as_ref()
                .is_some_and(|(_, at)| at.elapsed() > NOTICE_TIME)
            {
                *message = None;
            }
        }
    }

    /// What the writer thread has to say about the recording under way.
    fn poll_recording(&mut self) {
        let Some(rec) = &mut self.recording else {
            return;
        };
        let mut over = None;
        loop {
            match rec.status.try_recv() {
                Ok(Status::Progress { samples, bytes }) => {
                    (rec.samples, rec.bytes) = (samples, bytes);
                }
                Ok(Status::Done {
                    samples,
                    bytes,
                    why,
                }) => {
                    (rec.samples, rec.bytes) = (samples, bytes);
                    over = Some(Ok(why));
                }
                Ok(Status::Failed(e)) => over = Some(Err(e)),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    over = over.or(Some(Err("the writer stopped".to_string())));
                    break;
                }
            }
        }
        let Some(result) = over else { return };
        let Some(rec) = self.recording.take() else {
            return;
        };
        match result {
            Ok(why) => {
                let file = rec.path.file_name().unwrap_or_default().to_string_lossy();
                let saved = format!(
                    "Saved {file}: {} samples, {}",
                    count(rec.samples),
                    size(rec.bytes)
                );
                let text = match (why, &rec.target) {
                    (End::TimeUp, _) => format!("Time is up. {saved}"),
                    (End::TargetGone, Target::Process { name, .. }) => {
                        format!("{name} and its children have exited. {saved}")
                    }
                    _ => saved,
                };
                self.saved = Some((rec.path, text));
            }
            Err(e) => {
                // The sampler finds out by itself with its next sample; this is sooner.
                let _ = self.ctl.send(Ctl::Record(None));
                self.note(format!("Recording stopped: {e}"));
            }
        }
    }

    /// What the reader thread has read of the recording being played back.
    fn poll_playback(&mut self) {
        let Some(play) = &mut self.play else { return };
        let mut failed = None;
        while let Ok(loaded) = play.loaded.try_recv() {
            match loaded {
                Loaded::Index(index) => play.begin(index),
                Loaded::Moment(moment) => {
                    // The selected process keeps its place if it is in this sample too.
                    self.selected = play
                        .process
                        .and_then(|id| moment.ids.iter().position(|&i| i == id))
                        .map(|at| moment.snap.procs[at].pid);
                    play.ids = moment.ids;
                    self.snap = Some(moment.snap);
                    self.rows_dirty = true;
                }
                Loaded::History(history) => {
                    if play.process == Some(history.process) {
                        play.history = Some(history);
                    }
                }
                Loaded::Failed(e) => failed = Some(e),
            }
        }
        if let Some(e) = failed {
            let opened = play.index.is_some();
            self.note(e);
            if !opened {
                self.close_recording();
            }
        }
    }

    fn note(&mut self, text: String) {
        self.notice = Some((text, Instant::now()));
    }

    /// A message about something that went well.
    fn tell(&mut self, text: String) {
        self.info = Some((text, Instant::now()));
    }

    fn select(&mut self, pid: Option<Pid>) {
        if let Some(play) = &mut self.play {
            // In a recording a pid names a process at one moment only: the inspector follows
            // the process by its row in the file, and nothing is asked about the pid.
            let process = pid.and_then(|pid| {
                let at = self
                    .snap
                    .as_ref()?
                    .procs
                    .iter()
                    .position(|p| p.pid == pid)?;
                play.ids.get(at).copied()
            });
            self.selected = pid.filter(|_| process.is_some());
            play.select(process);
            return;
        }
        if self.selected != pid {
            self.selected = pid;
            self.detail = None;
            self.file_filter.clear();
            let _ = self.ctl.send(Ctl::Select(pid));
        }
    }

    fn rebuild_rows(&mut self) {
        self.rows_dirty = false;
        let Some(snap) = &self.snap else { return };
        let tokens: Vec<String> = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.rows = build_rows(
            &snap.procs,
            &View {
                tokens: &tokens,
                uid: (self.scope == Scope::Mine).then(sys::my_uid),
                grouped: self.grouped,
                sort: self.sort,
                open: &self.open,
                folder: self.folder_view(),
            },
        );
    }

    /// Only the users of a folder are listed. Not in a recording: what used the folder was
    /// decided when it was made.
    fn folder_view(&self) -> bool {
        self.folder.is_some() && self.play.is_none()
    }

    fn click_sort(&mut self, col: Col) {
        self.sort = if self.sort.col == col {
            Sort {
                col,
                desc: !self.sort.desc,
            }
        } else {
            // Numbers start with the biggest, names with A.
            Sort {
                col,
                desc: col.metric().is_some(),
            }
        };
        self.rows_dirty = true;
    }

    fn move_selection(&mut self, down: bool) {
        let Some(snap) = &self.snap else { return };
        if self.rows.is_empty() {
            return;
        }
        let at = self
            .selected
            .and_then(|pid| self.rows.iter().position(|r| snap.procs[r.idx].pid == pid));
        let next = match (at, down) {
            (None, _) => 0,
            (Some(i), true) => (i + 1).min(self.rows.len() - 1),
            (Some(i), false) => i.saturating_sub(1),
        };
        let pid = snap.procs[self.rows[next].idx].pid;
        self.scroll_to = Some(next);
        self.select(Some(pid));
    }

    fn apply(&mut self, action: Action, ctx: &egui::Context) {
        // A process in a recording may be gone and its pid another program by now: nothing
        // that reads or signals a live process is done from one.
        if self.play.is_some()
            && matches!(
                action,
                Action::Sample(_)
                    | Action::AskKill { .. }
                    | Action::RustDuCwd(_)
                    | Action::HangarCwd(_)
                    | Action::Sign(_)
            )
        {
            return;
        }
        match action {
            Action::Select(pid) => self.select(Some(pid)),
            Action::Toggle(pid) => {
                if !self.open.remove(&pid) {
                    self.open.insert(pid);
                }
                self.rows_dirty = true;
            }
            Action::Reveal(path) => {
                spawn_quiet(Command::new("/usr/bin/open").arg("-R").arg(path));
            }
            Action::Copy(text) => ctx.copy_text(text),
            Action::Sign(path) => {
                if !self.sigs.contains_key(&path) {
                    self.sigs.insert(path.clone(), None);
                    let (tx, ctx) = (self.sig_tx.clone(), ctx.clone());
                    std::thread::spawn(move || {
                        let sig = identity::signature(&path);
                        let _ = tx.send((path, sig));
                        ctx.request_repaint();
                    });
                }
            }
            Action::Sample(pid) => {
                if !matches!(self.sampling, Sampling::Running { .. }) {
                    let (tx, rx) = mpsc::channel();
                    let ctx = ctx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(sample::run(pid));
                        ctx.request_repaint();
                    });
                    self.sampling = Sampling::Running { pid, rx };
                    self.select(Some(pid));
                    self.pane = Pane::Sample;
                }
            }
            Action::OpenReport(file) => {
                spawn_quiet(Command::new("/usr/bin/open").arg("-t").arg(file));
            }
            Action::Hangar(folder) => self.links.push(Link::Project(folder.into())),
            Action::Contain(pid) => self.links.push(Link::ContainProcess(pid)),
            Action::AgentsView => {
                let url = std::env::var_os("HOME")
                    .and_then(|home| agentsview_url(Path::new(&home)))
                    .unwrap_or_else(|| AGENTSVIEW_URL.to_string());
                spawn_quiet(Command::new("/usr/bin/open").arg(url));
            }
            Action::RustDuCwd(pid) | Action::HangarCwd(pid) => {
                // The whole disk is not what anyone means by this.
                match sys::cwd(pid).filter(|cwd| cwd != "/") {
                    Some(cwd) if matches!(action, Action::HangarCwd(_)) => {
                        self.apply(Action::Hangar(cwd), ctx)
                    }
                    Some(cwd) => self.apply(Action::RustDu(cwd), ctx),
                    None => {
                        self.notice = Some((
                            "That process has no working folder to inspect".to_string(),
                            Instant::now(),
                        ));
                    }
                }
            }
            Action::RustDu(folder) if self.embedded => {
                self.links.push(Link::DiskUsage(folder.into()));
            }
            Action::RustDu(folder) => {
                if let Some(app) = &self.rustdu {
                    // -n: a RustDU that is already open would ignore the folder.
                    spawn_quiet(
                        Command::new("/usr/bin/open")
                            .arg("-n")
                            .arg("-a")
                            .arg(app)
                            .arg("--args")
                            .arg(folder),
                    );
                }
            }
            Action::AskKill { pid, force } => {
                if let Some(p) = self
                    .snap
                    .as_ref()
                    .and_then(|s| s.procs.iter().find(|p| p.pid == pid))
                {
                    self.confirm = Some(Kill {
                        pid,
                        start: p.start,
                        name: p.name.clone(),
                        force,
                    });
                }
            }
        }
    }
}

impl App {
    fn keys(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_shortcut(&SEARCH_KEY)) {
            self.focus_search = true;
        }
        if self.confirm.is_some() || self.record_dialog.is_some() {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.query.is_empty() {
                self.select(None);
            } else {
                self.show_search("");
            }
        }
        if ctx.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
            self.move_selection(true);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
            self.move_selection(false);
        }
    }
}

// MARK: panels

impl App {
    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let hint = format!(
            "Search processes and threads  {}",
            ui.ctx().format_shortcut(&SEARCH_KEY)
        );
        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                let search = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text(hint)
                        .desired_width(230.0),
                )
                .on_hover_text("Name, PID, path, arguments, user or thread name; every word must match");
                if std::mem::take(&mut self.focus_search) {
                    search.request_focus();
                }
                if search.changed() {
                    // Thread names cost a few thousand system calls per sample, so they are
                    // only read while there is something to match them against.
                    let _ = self
                        .ctl
                        .send(Ctl::ThreadNames(!self.query.trim().is_empty()));
                    self.rows_dirty = true;
                }
                if let Some(folder) = self.folder.clone().filter(|_| self.play.is_none()) {
                    let name = folder.rsplit('/').next().unwrap_or(&folder);
                    if ui
                        .selectable_label(true, format!("In {name}  ×"))
                        .on_hover_text(format!(
                            "Only processes that run from, work in or have a file open in\n{folder}\nClick to list everything again."
                        ))
                        .clicked()
                    {
                        self.show_folder(None);
                    }
                }
                ui.separator();
                let scope = self.scope;
                ui.selectable_value(&mut self.scope, Scope::All, "All processes");
                ui.selectable_value(&mut self.scope, Scope::Mine, "Mine");
                ui.separator();
                let grouped = self.grouped;
                ui.toggle_value(&mut self.grouped, "Group by app")
                    .on_hover_text(
                        "Nest helpers and child processes under the app responsible for them; a folded group shows the total of everything in it",
                    );
                if scope != self.scope || grouped != self.grouped {
                    self.rows_dirty = true;
                }
                // A recording being played back is not sampled: nothing to time or record.
                if self.play.is_none() {
                    ui.separator();
                    let before = self.interval;
                    egui::ComboBox::from_id_salt("interval")
                        .selected_text(format!("Every {} s", self.interval))
                        .width(90.0)
                        .show_ui(ui, |ui| {
                            for secs in INTERVALS {
                                ui.selectable_value(&mut self.interval, secs, format!("Every {secs} s"));
                            }
                        });
                    if before != self.interval {
                        let _ = self
                            .ctl
                            .send(Ctl::Interval(Duration::from_secs(self.interval)));
                    }
                    if ui
                        .toggle_value(&mut self.paused, "Pause")
                        .on_hover_text("Freeze the table to read it. A recording goes on.")
                        .changed()
                    {
                        self.sync_paused();
                    }
                    ui.separator();
                    self.record_control(ui);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let Some(host) = self.snap.as_ref().map(|s| &s.host) else {
                        return;
                    };
                    // Right to left: the last one added is the leftmost. In a narrow window
                    // the network meter gives way first, then memory.
                    let room = ui.available_width();
                    if let Some((down, up)) = host.net.filter(|_| room > 700.0) {
                        let peak = self.host_net.iter().copied().fold(1024.0, f32::max);
                        ui.monospace(format!("↓ {}  ↑ {}", rate(down as f64), rate(up as f64)));
                        sparkline(ui, egui::vec2(56.0, 18.0), &self.host_net, peak, BLUE);
                        ui.weak("Network");
                        ui.separator();
                    }
                    if host.mem_total > 0 && room > 400.0 {
                        let frac = host.mem_used as f32 / host.mem_total as f32;
                        ui.monospace(format!(
                            "{} of {}",
                            mem_size(host.mem_used),
                            mem_size(host.mem_total)
                        ));
                        level_bar(ui, egui::vec2(56.0, 8.0), frac, level_color(frac));
                        ui.weak("Memory");
                        ui.separator();
                    }
                    if let Some(cpu) = host.cpu.filter(|_| room > 160.0) {
                        ui.monospace(format!("{cpu:3.0} %"))
                            .on_hover_text(format!("Of all {} cores together", host.cores));
                        sparkline(
                            ui,
                            egui::vec2(56.0, 18.0),
                            &self.host_cpu,
                            100.0,
                            level_color(cpu / 100.0),
                        );
                        ui.weak("CPU");
                    }
                });
            });
            ui.add_space(5.0);
        });
    }

    /// Record…, or while recording the red dot, the time and Stop.
    fn record_control(&mut self, ui: &mut egui::Ui) {
        let dot = |ui: &mut egui::Ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().circle_filled(rect.center(), 4.5, RED);
        };
        let Some(rec) = &self.recording else {
            dot(ui);
            if ui
                .button("Record…")
                .on_hover_text(
                    "Save what processes do over a stretch of time in a file to play back",
                )
                .clicked()
            {
                self.ask_record();
            }
            return;
        };
        dot(ui);
        let elapsed = rec.began.elapsed().as_secs() as i64;
        ui.monospace(match rec.limit.map(|l| l.as_secs() as i64) {
            // The last sample is still being written when the time is up.
            Some(limit) => format!("{} of {}", clock(elapsed.min(limit)), clock(limit)),
            None => clock(elapsed),
        })
        .on_hover_text(format!(
            "Recording {}\nto {}",
            rec.target.label(),
            rec.path.display()
        ));
        if ui
            .add_enabled(!rec.stopping, egui::Button::new("Stop"))
            .on_hover_text("End the recording and keep the file")
            .clicked()
        {
            self.stop_recording();
        }
    }

    fn playback_banner(&mut self, ui: &mut egui::Ui) {
        let Some(play) = &self.play else { return };
        let clicked = egui::Panel::top("playback")
            .show(ui, |ui| {
                ui.add_space(3.0);
                let clicked = play.banner(ui);
                ui.add_space(3.0);
                clicked
            })
            .inner;
        match clicked {
            Some(Banner::Close) => self.close_recording(),
            Some(Banner::ExportCsv) => self.ask_export(false),
            Some(Banner::ExportJsonl) => self.ask_export(true),
            None => {}
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let (mut open, mut forget) = (None, false);
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(snap) = &self.snap {
                    let threads: u32 = snap.procs.iter().filter_map(|p| p.threads).sum();
                    let limited = snap.procs.iter().filter(|p| p.limited).count();
                    ui.label(format!(
                        "{} processes · {} threads · {} rows",
                        count(snap.procs.len() as u64),
                        count(threads as u64),
                        count(self.rows.len() as u64),
                    ));
                    if limited > 0 {
                        ui.weak(format!(
                            "· {limited} belong to other users: CPU and memory only"
                        ))
                        .on_hover_text(
                            "macOS shows the files, connections, threads and disk use of another user's processes only to root. Start Redline with sudo to see everything.",
                        );
                    }
                    if snap.host.net.is_none() {
                        ui.weak("· waiting for network figures");
                    }
                }
                if self.paused && self.play.is_none() {
                    ui.colored_label(ORANGE, "· paused");
                }
                if let Some(rec) = &self.recording {
                    ui.colored_label(
                        RED,
                        format!(
                            "· recording {}: {} samples, {}",
                            rec.target.label(),
                            count(rec.samples),
                            size(rec.bytes)
                        ),
                    )
                    .on_hover_text(rec.path.display().to_string());
                }
                if let Some((file, text)) = &self.saved {
                    ui.label(format!("· {text}"))
                        .on_hover_text(file.display().to_string());
                    if self.play.is_none() && ui.small_button("Open").clicked() {
                        open = Some(file.clone());
                    }
                    forget = ui.small_button("×").on_hover_text("Dismiss").clicked();
                }
                if self.exporting.is_some() {
                    ui.weak("· exporting…");
                }
                if let Some((text, _)) = &self.info {
                    ui.label(format!("· {text}"));
                }
                if let Some((text, _)) = &self.notice {
                    ui.colored_label(RED, format!("· {text}"));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak(format!("Redline {VERSION}"));
                });
            });
        });
        if forget || open.is_some() {
            self.saved = None;
        }
        if let Some(file) = open {
            self.open_recording(file);
        }
    }

    fn table(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let links = self.sibling_links();
        let live = self.play.is_none();
        let Some(snap) = &self.snap else {
            let empty = self
                .play
                .as_ref()
                .and_then(|p| p.index.as_ref())
                .is_some_and(|i| i.samples.is_empty());
            ui.centered_and_justified(|ui| {
                ui.weak(if live {
                    "Reading processes…"
                } else if empty {
                    "This recording holds no samples"
                } else {
                    "Reading the recording…"
                });
            });
            return;
        };
        if self.rows.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.weak(if snap.procs.is_empty() {
                    "No recorded process was running at this moment"
                } else if self.folder_view() && self.query.trim().is_empty() {
                    "No process is using this folder"
                } else {
                    "No process matches the search"
                });
            });
            return;
        }
        let (procs, rows, sort, selected) = (&snap.procs, &self.rows, self.sort, self.selected);
        // Room for the fold arrow only where rows can have one.
        let nested = self.grouped && self.query.trim().is_empty() && !self.folder_view();
        let mut header_clicks: Vec<Col> = Vec::new();
        // A selectable label takes a click as the start of a text selection, so a click or
        // right-click on a name would not reach its row.
        ui.style_mut().interaction.selectable_labels = false;
        let mut table = TableBuilder::new(ui)
            .id_salt("procs")
            .striped(true)
            .resizable(true)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::initial(320.0).at_least(160.0).clip(true))
            .column(Column::initial(64.0).at_least(48.0))
            .column(Column::initial(124.0).at_least(96.0))
            .column(Column::initial(90.0).at_least(72.0))
            .column(Column::initial(70.0).at_least(56.0))
            .column(Column::initial(96.0).at_least(76.0))
            .column(Column::initial(96.0).at_least(76.0))
            .column(Column::initial(96.0).at_least(76.0))
            .column(Column::initial(96.0).at_least(76.0))
            .column(Column::remainder().at_least(70.0).clip(true))
            .min_scrolled_height(0.0);
        if let Some(row) = self.scroll_to.take() {
            table = table.scroll_to_row(row, None);
        }
        table
            .header(24.0, |mut h| {
                for col in COLS {
                    h.col(|ui| {
                        if header_button(ui, col, sort).clicked() {
                            header_clicks.push(col);
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(ROW_HEIGHT, rows.len(), |mut row| {
                    let r = &rows[row.index()];
                    let p = &procs[r.idx];
                    row.set_selected(selected == Some(p.pid));
                    row.col(|ui| {
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        ui.add_space(r.depth as f32 * 16.0);
                        if r.below > 0 {
                            let arrow = if r.open { "▾" } else { "▸" };
                            if ui
                                .add(egui::Button::new(arrow).frame(false).small())
                                .clicked()
                            {
                                actions.push(Action::Toggle(p.pid));
                            }
                        } else if nested {
                            ui.add_space(22.0);
                        }
                        let name = ui.label(&p.name);
                        if !p.path.is_empty() {
                            name.on_hover_text(&*p.path);
                        }
                        if r.below > 0 && !r.open {
                            ui.weak(format!("+{}", r.below)).on_hover_text(format!(
                                "The numbers on this row include {} processes inside",
                                r.below
                            ));
                        }
                        if let Some(hit) = &r.hit {
                            ui.weak(hit);
                        }
                    });
                    row.col(|ui| number(ui, p.pid.to_string(), true));
                    row.col(|ui| cpu_cell(ui, r.vals[0]));
                    row.col(|ui| {
                        number(
                            ui,
                            r.vals[1].map_or(String::new(), |m| mem_size(m as u64)),
                            false,
                        )
                    });
                    row.col(|ui| {
                        number(
                            ui,
                            r.vals[2].map_or(String::new(), |t| count(t as u64)),
                            true,
                        )
                    });
                    for v in &r.vals[3..] {
                        row.col(|ui| number(ui, v.map_or(String::new(), quiet_rate), false));
                    }
                    row.col(|ui| {
                        ui.add(egui::Label::new(egui::RichText::new(&*p.user).weak()).truncate());
                    });
                    let resp = row.response();
                    if resp.clicked() || resp.secondary_clicked() {
                        actions.push(Action::Select(p.pid));
                    }
                    if resp.double_clicked() && r.below > 0 {
                        actions.push(Action::Toggle(p.pid));
                    }
                    resp.context_menu(|ui| {
                        if let Some(id) = show_items(ui, &process_items(Some(p), links, live))
                            && let Some(action) = process_action(&id, p, links, live)
                        {
                            actions.push(action);
                        }
                    });
                });
            });
        for col in header_clicks {
            self.click_sort(col);
        }
    }

    fn inspector(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        // A recorded process has no files, sockets, threads or stacks to read now: its
        // inspector shows what the recording holds.
        if let Some(play) = &mut self.play {
            play.inspector(ui, actions);
            return;
        }
        let links = self.sibling_links();
        let Self {
            snap,
            selected,
            detail,
            pane,
            sigs,
            sampling,
            file_filter,
            cpu_history,
            ..
        } = self;
        let (Some(pid), Some(snap)) = (*selected, snap.as_ref()) else {
            return;
        };
        let Some(p) = snap.procs.iter().find(|p| p.pid == pid) else {
            return;
        };
        let detail = detail.as_ref().filter(|d| d.pid == pid);
        let sig = sigs.get(&*p.path);
        if sig.is_none() && !p.path.is_empty() {
            actions.push(Action::Sign(p.path.to_string()));
        }
        let sig = sig.and_then(Option::as_ref);
        egui::Panel::right("inspector")
            .resizable(true)
            .default_size(440.0)
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.add(egui::Label::new(egui::RichText::new(&p.name).heading()).truncate());
                ui.horizontal_wrapped(|ui| {
                    ui.weak(format!("PID {}", p.pid));
                    badge(ui, &p.user, if p.uid == 0 { ORANGE } else { BLUE });
                    if let Some(sig) = sig {
                        let (text, color) = signer_badge(&sig.signer);
                        badge(ui, &text, color);
                    }
                });
                let what = identity::describe(&p.name, &p.path, &p.args);
                if !what.is_empty() {
                    ui.add_space(2.0);
                    ui.label(what);
                }
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let n = |n: Option<usize>| n.map_or(String::new(), |n| format!(" {n}"));
                    ui.selectable_value(pane, Pane::Overview, "Overview");
                    ui.selectable_value(
                        pane,
                        Pane::Files,
                        format!("Files{}", n(detail.map(|d| d.files.len()))),
                    );
                    ui.selectable_value(
                        pane,
                        Pane::Network,
                        format!("Network{}", n(detail.map(|d| d.sockets.len()))),
                    );
                    ui.selectable_value(
                        pane,
                        Pane::Threads,
                        format!("Threads{}", n(detail.map(|d| d.threads.len()))),
                    );
                    ui.selectable_value(pane, Pane::Sample, "Sample");
                });
                ui.separator();
                match *pane {
                    Pane::Overview => {
                        let extra = Overview {
                            sig,
                            cpu: cpu_history.get(&pid),
                            links,
                        };
                        overview_pane(ui, p, snap, detail, &extra, actions);
                    }
                    Pane::Files => files_pane(ui, p, detail, file_filter, actions),
                    Pane::Network => network_pane(ui, p, detail),
                    Pane::Threads => threads_pane(ui, p, detail),
                    Pane::Sample => sample_pane(ui, p, sampling, actions),
                }
            });
    }

    /// What can be recorded now: everything, the selected process with its children, and
    /// the users of the folder being looked into.
    fn record_targets(&self) -> Vec<Target> {
        let mut targets = vec![Target::All];
        if let Some(p) = self.chosen() {
            targets.push(Target::Process {
                pid: p.pid,
                start: p.start,
                name: p.name.clone(),
            });
        }
        if let Some(folder) = &self.folder {
            targets.push(Target::Folder(folder.clone()));
        }
        targets
    }

    fn ask_record(&mut self) {
        if self.recording.is_some() || self.play.is_some() {
            return;
        }
        // What is selected or looked into is the likely subject.
        let target = self.record_targets().into_iter().nth(1);
        self.record_dialog = Some(RecordDialog {
            target: target.unwrap_or(Target::All),
            length: 1,
            command_lines: false,
        });
    }

    fn record_dialog(&mut self, ctx: &egui::Context) {
        if self.record_dialog.is_none() {
            return;
        }
        let targets = self.record_targets();
        let Some(dialog) = &mut self.record_dialog else {
            return;
        };
        // The process exited while the dialog was open.
        if !targets.contains(&dialog.target) {
            dialog.target = Target::All;
        }
        let (mut go, mut cancel) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("record")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("Record");
            ui.label("Saves what processes do over a stretch of time in a file that Redline plays back, and that you can share or query.");
            ui.add_space(8.0);
            ui.weak("What");
            for target in &targets {
                let label = match target {
                    Target::All => "Everything".to_string(),
                    Target::Process { name, pid, .. } => {
                        format!("{name} (PID {pid}) and its children")
                    }
                    Target::Folder(folder) => format!("Processes using {folder}"),
                };
                ui.radio_value(&mut dialog.target, target.clone(), label);
            }
            ui.add_space(6.0);
            ui.weak("For");
            ui.horizontal_wrapped(|ui| {
                for (i, (label, _)) in LENGTHS.iter().enumerate() {
                    ui.selectable_value(&mut dialog.length, i, *label);
                }
            });
            ui.add_space(6.0);
            ui.checkbox(&mut dialog.command_lines, "Include command lines")
                .on_hover_text("Command lines often carry tokens and passwords. Leave this off for a recording you will share.");
            ui.add_space(4.0);
            ui.weak(match &dialog.target {
                Target::Process { .. } => {
                    "Recorded with every sample: CPU, memory, threads, disk and network of each process, and the files and sockets they open and close. It ends by itself when they have all exited."
                }
                _ => {
                    "Recorded with every sample: CPU, memory, threads, disk and network of each process, and which start and exit. Files and sockets are only recorded for a process and its children."
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
                if ui.button("Choose File and Record…").clicked() {
                    go = true;
                }
            });
        });
        if modal.should_close() {
            cancel = true;
        }
        if go {
            if let Some(dialog) = self.record_dialog.take() {
                self.save_recording_as(dialog);
            }
        } else if cancel {
            self.record_dialog = None;
        }
    }

    /// Asks where to save, and starts recording there.
    fn save_recording_as(&mut self, dialog: RecordDialog) {
        let name = recording::default_file_name(&dialog.target, &sys::local_time(now()));
        let dir = std::env::var_os("HOME").map(|home| recording::default_dir(Path::new(&home)));
        // The save dialog can only start in a folder that exists. One made for nothing is
        // removed again: removing only works on an empty folder.
        let made = dir
            .clone()
            .filter(|dir| !dir.exists() && std::fs::create_dir_all(dir).is_ok());
        let mut ask = module::Dialog::save(RECORD_TO, "Save the recording as", &name)
            .filter("Redline recording", &[recording::EXTENSION]);
        if let Some(dir) = dir {
            ask = ask.directory(dir);
        }
        self.record_to = Some((dialog, made));
        module::ask(&self.ctx, ask);
    }

    /// The answers of the file panels: at once in Redline's own window, a frame or more
    /// later from Patina's.
    fn answers(&mut self, ctx: &egui::Context) {
        if let Some(picked) = module::answer(ctx, RECORD_TO)
            && let Some((dialog, made)) = self.record_to.take()
        {
            if let Some(made) = made {
                let _ = std::fs::remove_dir(made);
            }
            if let Some(path) = picked {
                self.record_into(path, dialog);
            }
        }
        if let Some(Some(file)) = module::answer(ctx, OPEN_RECORDING) {
            self.open_recording(file);
        }
        for (id, jsonl) in [(EXPORT_CSV, false), (EXPORT_JSONL, true)] {
            if let Some(Some(out)) = module::answer(ctx, id) {
                self.export_to(out, jsonl);
            }
        }
    }

    fn record_into(&mut self, mut path: PathBuf, dialog: RecordDialog) {
        let named = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(recording::EXTENSION));
        if !named {
            path.as_mut_os_string()
                .push(format!(".{}", recording::EXTENSION));
        }
        self.start_recording(Options {
            path,
            target: dialog.target,
            limit: LENGTHS[dialog.length].1.map(Duration::from_secs),
            command_lines: dialog.command_lines,
            interval: Duration::from_secs(self.interval),
        });
    }

    /// The file is written by a thread of its own, fed by the sampler thread: the window
    /// only hears how it goes.
    fn start_recording(&mut self, opts: Options) {
        if self.recording.is_some() || self.play.is_some() {
            return;
        }
        let ctx = self.ctx.clone();
        let (recorder, status) = recording::start(opts.clone(), move || ctx.request_repaint());
        let _ = self.ctl.send(Ctl::Record(Some(Box::new(recorder))));
        self.saved = None;
        self.recording = Some(Recording {
            path: opts.path,
            target: opts.target,
            began: Instant::now(),
            limit: opts.limit,
            samples: 0,
            bytes: 0,
            stopping: false,
            status,
        });
    }

    fn stop_recording(&mut self) {
        if let Some(rec) = &mut self.recording {
            rec.stopping = true;
            // The writer says when the file is whole: only then is the recording over.
            let _ = self.ctl.send(Ctl::Record(None));
        }
    }

    fn ask_open(&mut self) {
        if self.recording.is_some() {
            return;
        }
        let mut ask = module::Dialog::open(OPEN_RECORDING, "Open a recording")
            .filter("Redline recording", &[recording::EXTENSION]);
        let dir = std::env::var_os("HOME").map(|home| recording::default_dir(Path::new(&home)));
        if let Some(dir) = dir.filter(|dir| dir.is_dir()) {
            ask = ask.directory(dir);
        }
        module::ask(&self.ctx, ask);
    }

    /// Asks where to, and exports the recording being played back.
    fn ask_export(&mut self, jsonl: bool) {
        let Some(play) = &self.play else { return };
        if play.index.is_none() || self.exporting.is_some() {
            return;
        }
        let (kind, extension) = if jsonl {
            ("JSON Lines", "jsonl")
        } else {
            ("CSV", "csv")
        };
        let stem = play.path.file_stem().unwrap_or_default().to_string_lossy();
        let id = if jsonl { EXPORT_JSONL } else { EXPORT_CSV };
        let title = format!("Export the recording as {kind}");
        let mut ask = module::Dialog::save(id, &title, &format!("{stem}.{extension}"))
            .filter(kind, &[extension]);
        if let Some(dir) = play.path.parent() {
            ask = ask.directory(dir);
        }
        module::ask(&self.ctx, ask);
    }

    fn export_to(&mut self, out: PathBuf, jsonl: bool) {
        let Some(play) = &self.play else { return };
        if out == play.path {
            self.note("That is the recording itself: choose another file".to_string());
            return;
        }
        let (tx, rx) = mpsc::channel();
        let (from, ctx) = (play.path.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let result = if jsonl {
                recording::export_jsonl(&from, &out)
                    .map(|n| format!("Exported {} lines to {}", count(n), out.display()))
            } else {
                recording::export_csv(&from, &out)
                    .map(|n| format!("Exported {} rows to {}", count(n), out.display()))
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.exporting = Some(rx);
    }

    fn kill_dialog(&mut self, ctx: &egui::Context) {
        let Some(k) = &self.confirm else { return };
        let (mut go, mut cancel) = (false, false);
        let modal = egui::Modal::new(egui::Id::unique("kill")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.heading(if k.force {
                format!("Force quit {}?", k.name)
            } else {
                format!("Quit {}?", k.name)
            });
            ui.label(if k.force {
                "The process is stopped at once and gets no chance to save: unsaved changes are lost."
            } else {
                "The process is asked to quit and can save its work first. It may refuse."
            });
            ui.weak(format!("PID {}", k.pid));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
                let label = if k.force { "Force Quit" } else { "Quit" };
                let button =
                    egui::Button::new(egui::RichText::new(label).color(egui::Color32::WHITE))
                        .fill(egui::Color32::from_rgb(0xC9, 0x3C, 0x3C));
                if ui.add(button).clicked() {
                    go = true;
                }
            });
        });
        if modal.should_close() {
            cancel = true;
        }
        if go {
            let (pid, start, force, name) = (k.pid, k.start, k.force, k.name.clone());
            self.confirm = None;
            // The pid may have been handed to another program while the dialog was open.
            let same = sys::bsd(pid).map_or(start == 0, |b| b.start == start);
            if !same {
                self.note(format!("{name} had already exited"));
            } else if let Err(e) = sys::signal(pid, force) {
                self.note(format!("Could not quit {name}: {e}"));
            }
        } else if cancel {
            self.confirm = None;
        }
    }
}

// MARK: rows

/// The rows of the table: a flat sorted list, or with `grouped` and no search a tree in
/// which every folded group carries the sum of what is inside it.
fn build_rows(procs: &[Proc], view: &View) -> Vec<Row> {
    let scoped: Vec<usize> = (0..procs.len())
        .filter(|&i| view.uid.is_none_or(|uid| procs[i].uid == uid))
        .filter(|&i| !view.folder || procs[i].in_folder.is_some())
        .collect();
    if !view.grouped || !view.tokens.is_empty() || view.folder {
        let pick = |fuzzy: bool| -> Vec<Row> {
            scoped
                .iter()
                .filter_map(|&idx| {
                    let hit = matches(&procs[idx], view.tokens, fuzzy)?
                        .map(|thread| format!("thread: {thread}"))
                        .or_else(|| procs[idx].in_folder.clone().filter(|_| view.folder));
                    Some(Row {
                        idx,
                        depth: 0,
                        below: 0,
                        open: false,
                        vals: own_vals(&procs[idx]),
                        hit,
                    })
                })
                .collect()
        };
        let mut rows = pick(false);
        // Loose matching only when nothing matches as typed: with hundreds of processes it
        // would otherwise bury the exact hits.
        if rows.is_empty() && !view.tokens.is_empty() {
            rows = pick(true);
        }
        rows.sort_by(|a, b| compare(procs, (a.idx, &a.vals), (b.idx, &b.vals), view.sort));
        return rows;
    }

    // From here on positions are into `scoped`.
    let n = scoped.len();
    let pos_of: HashMap<Pid, usize> = scoped
        .iter()
        .enumerate()
        .map(|(pos, &i)| (procs[i].pid, pos))
        .collect();
    // A process nests under its parent. Nothing nests under launchd (pid 1): nearly every
    // process is its child, so that level would say nothing. What launchd started on behalf
    // of an app, such as its XPC services, nests under that app instead.
    let mut parent: Vec<Option<usize>> = scoped
        .iter()
        .enumerate()
        .map(|(pos, &i)| {
            [procs[i].ppid, procs[i].owner]
                .into_iter()
                .filter(|&pid| pid > 1)
                .find_map(|pid| pos_of.get(&pid).copied())
                .filter(|&up| up != pos)
        })
        .collect();
    // Responsibility and parentage come from different sources and could form a loop.
    for pos in 0..n {
        let (mut up, mut steps) = (parent[pos], 0);
        while let Some(u) = up {
            if u == pos || steps > 64 {
                parent[pos] = None;
                break;
            }
            up = parent[u];
            steps += 1;
        }
    }
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut roots = Vec::new();
    for (pos, up) in parent.iter().enumerate() {
        match up {
            Some(up) => children[*up].push(pos),
            None => roots.push(pos),
        }
    }
    // Parents before children, so that walking it backwards sums from the leaves up.
    let mut order = Vec::with_capacity(n);
    let mut stack = roots.clone();
    while let Some(pos) = stack.pop() {
        order.push(pos);
        stack.extend(&children[pos]);
    }
    let mut total: Vec<Vals> = scoped.iter().map(|&i| own_vals(&procs[i])).collect();
    let mut below = vec![0usize; n];
    for &pos in order.iter().rev() {
        if let Some(up) = parent[pos] {
            let add = total[pos];
            for (sum, v) in total[up].iter_mut().zip(add) {
                if let Some(v) = v {
                    *sum = Some(sum.unwrap_or(0.0) + v);
                }
            }
            below[up] += below[pos] + 1;
        }
    }

    // Groups are ordered by their totals, also when unfolded.
    let by = |a: &usize, b: &usize| {
        compare(
            procs,
            (scoped[*a], &total[*a]),
            (scoped[*b], &total[*b]),
            view.sort,
        )
    };
    let mut rows = Vec::with_capacity(roots.len());
    roots.sort_by(by);
    let mut stack: Vec<(usize, u16)> = roots.into_iter().rev().map(|pos| (pos, 0)).collect();
    while let Some((pos, depth)) = stack.pop() {
        let p = &procs[scoped[pos]];
        let open = below[pos] > 0 && view.open.contains(&p.pid);
        rows.push(Row {
            idx: scoped[pos],
            depth,
            below: below[pos],
            open,
            vals: if open { own_vals(p) } else { total[pos] },
            hit: None,
        });
        if open {
            let mut kids = children[pos].clone();
            kids.sort_by(by);
            stack.extend(kids.into_iter().rev().map(|k| (k, depth + 1)));
        }
    }
    rows
}

fn compare(procs: &[Proc], a: (usize, &Vals), b: (usize, &Vals), sort: Sort) -> Ordering {
    let (pa, pb) = (&procs[a.0], &procs[b.0]);
    let ord = match sort.col.metric() {
        // Unknown sorts below zero.
        Some(m) => a.1[m].unwrap_or(-1.0).total_cmp(&b.1[m].unwrap_or(-1.0)),
        None => match sort.col {
            Col::Pid => pa.pid.cmp(&pb.pid),
            Col::User => pa.user.cmp(&pb.user),
            _ => pa.name.to_lowercase().cmp(&pb.name.to_lowercase()),
        },
    };
    let ord = if sort.desc { ord.reverse() } else { ord };
    ord.then_with(|| pa.pid.cmp(&pb.pid))
}

/// None: no match. Some(None): the process matches. Some(Some(name)): it matches through
/// this thread. Every word has to be found somewhere; `fuzzy` also accepts a word whose
/// letters appear in the name in order ("gchr" for Google Chrome).
fn matches(p: &Proc, tokens: &[String], fuzzy: bool) -> Option<Option<String>> {
    let mut hit = None;
    if tokens.is_empty() {
        return Some(hit);
    }
    let name = p.name.to_lowercase();
    for t in tokens {
        if name.contains(t)
            || p.pid.to_string().starts_with(t)
            || p.path.to_lowercase().contains(t)
            || p.args.iter().any(|a| a.to_lowercase().contains(t))
            || *p.user == **t
        {
            continue;
        }
        if let Some(thread) = p.thread_names.iter().find(|n| n.to_lowercase().contains(t)) {
            hit = Some(thread.clone());
            continue;
        }
        if fuzzy && subsequence(&name, t) {
            continue;
        }
        return None;
    }
    Some(hit)
}

fn subsequence(hay: &str, needle: &str) -> bool {
    let mut hay = hay.chars();
    needle.chars().all(|c| hay.any(|h| h == c))
}

/// Which sibling apps a process can be inspected in, or sent to.
#[derive(Clone, Copy)]
struct Links {
    disk: bool,
    project: bool,
    contain: bool,
    /// AgentsView is set up for this user: an agent's process can be opened there.
    agents: bool,
}

/// Where AgentsView serves its page unless told otherwise.
const AGENTSVIEW_URL: &str = "http://127.0.0.1:8080";

/// Where AgentsView's page is now: the newest `daemon.<pid>.json` in its folder names it while
/// AgentsView runs. None when it is not running or the file says nothing usable.
fn agentsview_url(home: &Path) -> Option<String> {
    let newest = std::fs::read_dir(home.join(".agentsview"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with("daemon.") && name.ends_with(".json")
        })
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())?;
    sys::daemon_url(&std::fs::read_to_string(newest.path()).ok()?)
}

/// AgentsView keeps its settings in `~/.agentsview`: the folder is there once it has run.
fn agentsview_set_up(home: &Path) -> bool {
    home.join(".agentsview").is_dir()
}

/// Looked up once: the menus are built every frame.
fn agentsview() -> bool {
    // What a test expects of the menus must not depend on what this machine has installed.
    if cfg!(test) {
        return false;
    }
    static SET_UP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SET_UP.get_or_init(|| {
        std::env::var_os("HOME").is_some_and(|home| agentsview_set_up(Path::new(&home)))
    })
}

// MARK: inspector panes

struct Overview<'a> {
    sig: Option<&'a Signature>,
    cpu: Option<&'a VecDeque<f32>>,
    /// The sibling apps that can be asked about it.
    links: Links,
}

fn overview_pane(
    ui: &mut egui::Ui,
    p: &Proc,
    snap: &Snapshot,
    detail: Option<&Detail>,
    extra: &Overview,
    actions: &mut Vec<Action>,
) {
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            if let Some(history) = extra.cpu {
                // Scaled to its own peak: most processes never come near a whole core.
                let peak = history.iter().copied().fold(5.0, f32::max);
                let width = ui.available_width();
                sparkline(ui, egui::vec2(width, 44.0), history, peak, RED).on_hover_text(format!(
                    "CPU over the last {} samples, up to {peak:.0} %",
                    history.len()
                ));
            }
            egui::Grid::new("now")
                .num_columns(2)
                .spacing([16.0, 4.0])
                .show(ui, |ui| {
                    let stat = |ui: &mut egui::Ui, label: &str, value: String| {
                        ui.weak(label);
                        ui.monospace(value);
                        ui.end_row();
                    };
                    if let Some(cpu) = p.cpu {
                        stat(ui, "CPU", format!("{cpu:.1} %"));
                    }
                    if let Some(mem) = p.mem {
                        stat(ui, "Memory", mem_size(mem));
                    }
                    if let Some(t) = p.threads {
                        stat(ui, "Threads", t.to_string());
                    }
                    if let (Some(r), Some(w)) = (p.disk_read, p.disk_write) {
                        stat(
                            ui,
                            "Disk",
                            format!("{} read, {} written", rate(r as f64), rate(w as f64)),
                        );
                    }
                    if let (Some(i), Some(o)) = (p.net_in, p.net_out) {
                        stat(
                            ui,
                            "Network",
                            format!("↓ {}  ↑ {}", rate(i as f64), rate(o as f64)),
                        );
                    }
                });
            ui.add_space(6.0);

            // The buttons are the Process menu's items for what a process is: where it lives,
            // the apps that can say more about it or act on it, and quitting it.
            let links = extra.links;
            let cwd = detail.and_then(|d| d.cwd.clone()).filter(|c| c != "/");
            ui.horizontal_wrapped(|ui| {
                for item in process_items(Some(p), links, true) {
                    let MenuItem::Action {
                        id, label, enabled, ..
                    } = item
                    else {
                        continue;
                    };
                    if !INSPECTOR_ITEMS.contains(&id.as_str()) {
                        continue;
                    }
                    // Most processes are no agent: a button that never applies is noise here.
                    if id == "process.agentsview" && !enabled {
                        continue;
                    }
                    // RustDU can be asked about the app or about where it works: both, when
                    // both are known.
                    if id == "process.rustdu"
                        && enabled
                        && let (Some(app), Some(cwd)) = (identity::bundle(&p.path), &cwd)
                    {
                        ui.menu_button(label, |ui| {
                            if ui.button("The app itself").clicked() {
                                actions.push(Action::RustDu(app.path));
                                ui.close();
                            }
                            if ui.button("Its working folder").clicked() {
                                actions.push(Action::RustDu(cwd.clone()));
                                ui.close();
                            }
                        });
                        continue;
                    }
                    if ui.add_enabled(enabled, egui::Button::new(label)).clicked()
                        && let Some(action) = process_action(&id, p, links, true)
                    {
                        actions.push(action);
                    }
                }
            });
            ui.add_space(6.0);

            ui.weak("Started by");
            ui.horizontal_wrapped(|ui| {
                let chain = ancestors(&snap.procs, p);
                if chain.is_empty() {
                    ui.monospace("—");
                }
                for (i, up) in chain.iter().rev().enumerate() {
                    if i > 0 {
                        ui.weak("›");
                    }
                    if ui
                        .link(&up.name)
                        .on_hover_text(format!("PID {}", up.pid))
                        .clicked()
                    {
                        actions.push(Action::Select(up.pid));
                    }
                }
            });
            if p.owner != p.ppid
                && let Some(owner) = snap.procs.iter().find(|o| o.pid == p.owner)
            {
                ui.weak("On behalf of");
                if ui
                    .link(&owner.name)
                    .on_hover_text("The app macOS holds responsible for this process")
                    .clicked()
                {
                    actions.push(Action::Select(owner.pid));
                }
            }
            ui.add_space(4.0);
            if p.start > 0 {
                field(
                    ui,
                    "Started",
                    &format!("{}  ({})", sys::local_time(p.start), ago(p.start, now())),
                );
            }
            field(ui, "Path", if p.path.is_empty() { "—" } else { &p.path });
            if !p.args.is_empty() {
                field(ui, "Command line", &p.args.join(" "));
            }
            if let Some(cwd) = detail.and_then(|d| d.cwd.as_deref()) {
                field(ui, "Working folder", cwd);
            }
            match extra.sig {
                Some(sig) => {
                    field(ui, "Signed by", &signer_text(sig));
                    if !sig.identifier.is_empty() {
                        field(ui, "Identifier", &sig.identifier);
                    }
                    if !sig.team.is_empty() {
                        field(ui, "Team", &sig.team);
                    }
                }
                None if !p.path.is_empty() => field(ui, "Signed by", "checking…"),
                None => {}
            }
            if p.limited {
                ui.add_space(6.0);
                locked_note(ui, p);
            }
        });
}

fn files_pane(
    ui: &mut egui::Ui,
    p: &Proc,
    detail: Option<&Detail>,
    filter: &mut String,
    actions: &mut Vec<Action>,
) {
    let Some(d) = readable(ui, p, detail) else {
        return;
    };
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(filter)
                .hint_text("Filter files")
                .desired_width(200.0),
        );
        if !d.other.is_empty() {
            let other: Vec<String> = d.other.iter().map(|(k, n)| format!("{n} {k}")).collect();
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("Also open: {}", other.join(", "))).weak(),
                )
                .truncate(),
            );
        }
    });
    let needle = filter.to_lowercase();
    let files: Vec<&String> = d
        .files
        .iter()
        .filter(|f| needle.is_empty() || f.to_lowercase().contains(&needle))
        .collect();
    if files.is_empty() {
        ui.weak(if d.files.is_empty() {
            "No files open"
        } else {
            "No file matches the filter"
        });
        return;
    }
    let home = std::env::var("HOME").unwrap_or_default();
    egui::ScrollArea::vertical().auto_shrink(false).show_rows(
        ui,
        ROW_HEIGHT - 4.0,
        files.len(),
        |ui, range| {
            for file in &files[range] {
                let short = match file.strip_prefix(&home) {
                    Some(rest) if !home.is_empty() => format!("~{rest}"),
                    _ => file.to_string(),
                };
                // The file name first: it is what tells files apart, and the end of a long
                // path is what gets cut off.
                let (dir, name) = short.rsplit_once('/').unwrap_or(("", &short));
                let r = ui
                    .horizontal(|ui| {
                        let name = egui::RichText::new(if name.is_empty() { "/" } else { name });
                        let dir = egui::RichText::new(if dir.is_empty() { "/" } else { dir });
                        ui.add(
                            egui::Label::new(name.monospace())
                                .truncate()
                                .sense(egui::Sense::click()),
                        )
                        .union(
                            ui.add(
                                egui::Label::new(dir.weak())
                                    .truncate()
                                    .sense(egui::Sense::click()),
                            ),
                        )
                    })
                    .inner
                    .on_hover_text(file.as_str());
                if r.double_clicked() {
                    actions.push(Action::Reveal(file.to_string()));
                }
                r.context_menu(|ui| {
                    if ui.button("Reveal in Finder").clicked() {
                        actions.push(Action::Reveal(file.to_string()));
                        ui.close();
                    }
                    if ui.button("Copy Path").clicked() {
                        actions.push(Action::Copy(file.to_string()));
                        ui.close();
                    }
                });
            }
        },
    );
}

fn network_pane(ui: &mut egui::Ui, p: &Proc, detail: Option<&Detail>) {
    if let (Some(i), Some(o)) = (p.net_in, p.net_out) {
        ui.horizontal(|ui| {
            ui.weak("Now");
            ui.monospace(format!("↓ {}  ↑ {}", rate(i as f64), rate(o as f64)));
        });
    }
    let Some(d) = readable(ui, p, detail) else {
        return;
    };
    if d.sockets.is_empty() {
        ui.weak("No sockets open");
        return;
    }
    // Live connections first, then what it listens on, then the rest.
    let rank = |s: &sys::Socket| match (s.proto, s.state) {
        (_, "connected") => 0,
        (_, "listening") => 1,
        ("TCP" | "UDP", _) => 2,
        ("Unix", _) => 3,
        _ => 4,
    };
    let mut sockets: Vec<&sys::Socket> = d.sockets.iter().collect();
    sockets.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.remote.cmp(&b.remote))
            .then_with(|| a.local.cmp(&b.local))
    });
    TableBuilder::new(ui)
        .id_salt("sockets")
        .striped(true)
        .resizable(true)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::initial(52.0).at_least(44.0))
        .column(Column::initial(150.0).at_least(80.0).clip(true))
        .column(Column::initial(150.0).at_least(80.0).clip(true))
        .column(Column::remainder().at_least(60.0).clip(true))
        .min_scrolled_height(0.0)
        .header(22.0, |mut h| {
            for label in ["Type", "Local", "Remote", "State"] {
                h.col(|ui| {
                    ui.label(egui::RichText::new(label).strong());
                });
            }
        })
        .body(|body| {
            body.rows(ROW_HEIGHT, sockets.len(), |mut row| {
                let s = sockets[row.index()];
                row.col(|ui| {
                    ui.label(s.proto);
                });
                for text in [&s.local, &s.remote] {
                    row.col(|ui| {
                        ui.add(egui::Label::new(egui::RichText::new(text).monospace()).truncate())
                            .on_hover_text(text);
                    });
                }
                row.col(|ui| match s.state {
                    "connected" => {
                        ui.colored_label(GREEN, s.state);
                    }
                    "listening" => {
                        ui.colored_label(BLUE, s.state);
                    }
                    other => {
                        ui.weak(other);
                    }
                });
            });
        });
}

fn threads_pane(ui: &mut egui::Ui, p: &Proc, detail: Option<&Detail>) {
    let Some(d) = readable(ui, p, detail) else {
        return;
    };
    TableBuilder::new(ui)
        .id_salt("threads")
        .striped(true)
        .resizable(true)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::initial(220.0).at_least(100.0).clip(true))
        .column(Column::initial(70.0).at_least(56.0))
        .column(Column::remainder().at_least(70.0).clip(true))
        .min_scrolled_height(0.0)
        .header(22.0, |mut h| {
            for label in ["Thread", "CPU %", "State"] {
                h.col(|ui| {
                    ui.label(egui::RichText::new(label).strong());
                });
            }
        })
        .body(|body| {
            body.rows(ROW_HEIGHT, d.threads.len(), |mut row| {
                let t = &d.threads[row.index()];
                row.col(|ui| {
                    if t.name.is_empty() {
                        ui.weak("unnamed");
                    } else {
                        ui.add(egui::Label::new(&t.name).truncate());
                    }
                });
                row.col(|ui| number(ui, format!("{:.1}", t.cpu), t.cpu < 0.05));
                row.col(|ui| {
                    if t.state == "running" {
                        ui.colored_label(GREEN, t.state);
                    } else {
                        ui.weak(t.state);
                    }
                });
            });
        });
}

fn sample_pane(ui: &mut egui::Ui, p: &Proc, sampling: &Sampling, actions: &mut Vec<Action>) {
    let button = |ui: &mut egui::Ui, label: &str, actions: &mut Vec<Action>| {
        if ui.button(label).clicked() {
            actions.push(Action::Sample(p.pid));
        }
    };
    match sampling {
        Sampling::Running { pid, .. } if *pid == p.pid => {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(format!(
                    "Watching what {} executes for {} seconds, then reading the result: a large app takes a while longer…",
                    p.name,
                    sample::SECONDS
                ));
            });
        }
        Sampling::Running { .. } => {
            ui.weak("Another process is being sampled.");
        }
        Sampling::Failed { pid, error } if *pid == p.pid => {
            ui.colored_label(RED, error);
            if p.limited {
                locked_note(ui, p);
            }
            button(ui, "Try again", actions);
        }
        Sampling::Done { pid, report } if *pid == p.pid => {
            ui.horizontal(|ui| {
                button(ui, "Sample again", actions);
                if ui.button("Open full report").clicked() {
                    actions.push(Action::OpenReport(report.file.clone()));
                }
            });
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| report_view(ui, report));
        }
        _ => {
            ui.label(format!(
                "Take a stack sample to see what {} is executing: where its threads spend their time, and whether they are working or waiting.",
                p.name
            ));
            ui.add_space(4.0);
            button(
                ui,
                &format!("Sample for {} seconds", sample::SECONDS),
                actions,
            );
        }
    }
}

fn report_view(ui: &mut egui::Ui, report: &Report) {
    let total = report.total.max(1) as f32;
    let waiting = report.waiting();
    let busiest = report.hot.iter().find(|h| !h.waiting);
    ui.add_space(4.0);
    let place = |h: &sample::Hot| {
        if h.lib.is_empty() {
            h.name.clone()
        } else {
            format!("{} ({})", h.name, h.lib)
        }
    };
    ui.label(match busiest {
        Some(h) if waiting < 0.005 => {
            format!("It was busy the whole time, mostly in {}.", place(h))
        }
        Some(h) if waiting < 0.995 => format!(
            "Its threads were working {:.0} % of the time, mostly in {}, and waiting for something to do the rest.",
            (1.0 - waiting) * 100.0,
            place(h)
        ),
        _ => "It was idle: every thread was waiting for something to do the whole time."
            .to_string(),
    });
    ui.add_space(6.0);
    // Symbol names run long: cut them off instead of pushing the panel wider.
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
    ui.label(egui::RichText::new("Where the time went").strong());
    for h in report.hot.iter().take(14) {
        let frac = h.count as f32 / total;
        ui.horizontal(|ui| {
            level_bar(
                ui,
                egui::vec2(60.0, 7.0),
                frac,
                if h.waiting {
                    ui.visuals().weak_text_color()
                } else {
                    RED
                },
            );
            ui.monospace(format!("{:5.1} %", frac * 100.0));
            if h.waiting {
                ui.weak(&h.name).on_hover_text("Waiting, not working");
            } else {
                ui.label(&h.name);
            }
            ui.weak(&h.lib);
        });
    }
    ui.add_space(6.0);
    ui.label(egui::RichText::new("Threads").strong());
    // Threads that did something before the ones that only waited.
    let mut threads: Vec<(usize, bool)> = report
        .threads
        .iter()
        .enumerate()
        .map(|(i, t)| (i, t.path.last().is_none_or(|f| is_wait_frame(report, f))))
        .collect();
    threads.sort_by_key(|&(i, idle)| (idle, std::cmp::Reverse(report.threads[i].samples)));
    for (i, idle) in threads {
        let t = &report.threads[i];
        let leaf = t.path.last().map_or("", |f| f.name.as_str());
        let title = format!(
            "{}  ·  {}{leaf}",
            t.label(),
            if idle { "waiting in " } else { "mostly in " }
        );
        let text = if idle {
            egui::RichText::new(title).weak()
        } else {
            egui::RichText::new(title)
        };
        // Not a CollapsingHeader: that never truncates its title, and one long queue name
        // would stretch the whole panel.
        let id = ui.make_persistent_id(("thread", i));
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
            .show_header(ui, |ui| {
                ui.add(egui::Label::new(text).truncate());
            })
            .body(|ui| {
                for (depth, f) in t.path.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.add_space((depth.min(24) * 6) as f32);
                        ui.monospace(&f.name);
                        ui.weak(&f.lib);
                    });
                }
            });
    }
}

fn is_wait_frame(report: &Report, frame: &sample::Frame) -> bool {
    report
        .hot
        .iter()
        .any(|h| h.waiting && h.name == frame.name && h.lib == frame.lib)
}

/// The detail of a process, or a line saying why there is none.
fn readable<'a>(ui: &mut egui::Ui, p: &Proc, detail: Option<&'a Detail>) -> Option<&'a Detail> {
    match detail {
        Some(d) if d.readable => Some(d),
        Some(_) => {
            locked_note(ui, p);
            None
        }
        None => {
            ui.weak("Reading…");
            None
        }
    }
}

fn locked_note(ui: &mut egui::Ui, p: &Proc) {
    ui.label(
        egui::RichText::new(format!(
            "This process belongs to {}. macOS shows its files, connections, threads and stacks only to root: start Redline with sudo to look inside.",
            p.user
        ))
        .color(ORANGE),
    );
}

/// The chain of parents, nearest first.
fn ancestors<'a>(procs: &'a [Proc], p: &Proc) -> Vec<&'a Proc> {
    let mut chain: Vec<&Proc> = Vec::new();
    let mut ppid = p.ppid;
    while let Some(up) = procs.iter().find(|x| x.pid == ppid) {
        if up.pid == p.pid || chain.iter().any(|c| c.pid == up.pid) {
            break;
        }
        chain.push(up);
        ppid = up.ppid;
    }
    chain
}

/// The Process menu's items the inspector shows as buttons; the rest are in its tabs or a
/// right-click away.
const INSPECTOR_ITEMS: [&str; 8] = [
    "process.reveal",
    "process.copy_path",
    "process.rustdu",
    "process.hangar",
    "process.agentsview",
    "process.contain",
    "process.quit",
    "process.force_quit",
];

/// What can be done to one process. The Process menu in the menu bar, a row's right-click menu
/// and the inspector's buttons are all this list, so they cannot drift apart. `live` is false
/// for a process in a recording: it may be gone, so only what the recording itself knows is
/// enabled.
fn process_items(p: Option<&Proc>, links: Links, live: bool) -> Vec<MenuItem> {
    let item = MenuItem::action;
    let has = p.is_some();
    let path = p.is_some_and(|p| !p.path.is_empty());
    let args = p.is_some_and(|p| !p.args.is_empty());
    let app = p.is_some_and(|p| identity::bundle(&p.path).is_some());
    // Another user's working folder cannot be read, so only its app can be inspected.
    let cwd = p.is_some_and(|p| !p.limited);
    let mut items = vec![
        item("process.sample", "Sample").enabled(has && live),
        MenuItem::Separator,
        item("process.reveal", "Reveal in Finder").enabled(path && live),
        item("process.copy_path", "Copy Path").enabled(path),
        item("process.copy_command", "Copy Command Line").enabled(args),
        item("process.copy_pid", "Copy PID").enabled(has),
    ];
    if links.disk || links.project || links.agents {
        items.push(MenuItem::Separator);
    }
    if links.disk {
        items.push(item("process.rustdu", "Inspect in RustDU").enabled(live && (app || cwd)));
    }
    if links.project {
        items.push(item("process.hangar", "Inspect in Hangar").enabled(live && cwd));
    }
    if links.agents {
        // What the agent said and ran is in its transcript, which AgentsView reads.
        let agent = p.is_some_and(|p| sys::agent(&p.name, &p.path, &p.args).is_some());
        items.push(item("process.agentsview", "Open in AgentsView").enabled(agent));
    }
    if links.contain {
        // A recorded pid may be another program by now: only a live process is sent.
        items.extend([
            MenuItem::Separator,
            item("process.contain", "Contain…").enabled(has && live),
        ]);
    }
    items.extend([
        MenuItem::Separator,
        item("process.quit", "Quit Process…").enabled(has && live),
        item("process.force_quit", "Force Quit Process…").enabled(has && live),
    ]);
    items
}

/// What the item of `process_items` with this id does to that process; None when the item
/// is not enabled for it. Quitting asks first, wherever it was chosen.
fn process_action(id: &str, p: &Proc, links: Links, live: bool) -> Option<Action> {
    let enabled = process_items(Some(p), links, live)
        .iter()
        .any(|item| matches!(item, MenuItem::Action { id: have, enabled: true, .. } if have == id));
    if !enabled {
        return None;
    }
    Some(match id {
        "process.sample" => Action::Sample(p.pid),
        "process.reveal" => Action::Reveal(p.path.to_string()),
        "process.copy_path" => Action::Copy(p.path.to_string()),
        "process.copy_command" => Action::Copy(p.args.join(" ")),
        "process.copy_pid" => Action::Copy(p.pid.to_string()),
        "process.rustdu" => match identity::bundle(&p.path) {
            Some(app) => Action::RustDu(app.path),
            None => Action::RustDuCwd(p.pid),
        },
        "process.hangar" => Action::HangarCwd(p.pid),
        "process.agentsview" => Action::AgentsView,
        "process.contain" => Action::Contain(p.pid),
        "process.quit" => Action::AskKill {
            pid: p.pid,
            force: false,
        },
        "process.force_quit" => Action::AskKill {
            pid: p.pid,
            force: true,
        },
        _ => return None,
    })
}

/// Menu items drawn by egui, as a right-click menu: disabled ones show disabled, as in the
/// menu bar. Returns the id of the item clicked.
fn show_items(ui: &mut egui::Ui, items: &[MenuItem]) -> Option<String> {
    let mut clicked = None;
    for item in items {
        match item {
            MenuItem::Action {
                id, label, enabled, ..
            } => {
                if ui.add_enabled(*enabled, egui::Button::new(label)).clicked() {
                    clicked = Some(id.clone());
                    ui.close();
                }
            }
            MenuItem::Submenu(menu) => {
                ui.menu_button(&menu.title, |ui| {
                    if let Some(id) = show_items(ui, &menu.items) {
                        clicked = Some(id);
                    }
                });
            }
            MenuItem::Separator => {
                ui.separator();
            }
        }
    }
    clicked
}

// MARK: cells and widgets

fn header_button(ui: &mut egui::Ui, col: Col, sort: Sort) -> egui::Response {
    let text = if sort.col == col {
        format!("{} {}", col.label(), if sort.desc { "▼" } else { "▲" })
    } else {
        col.label().to_string()
    };
    let r = ui.add(egui::Button::new(egui::RichText::new(text).strong()).frame(false));
    if col.tip().is_empty() {
        r
    } else {
        r.on_hover_text(col.tip())
    }
}

fn number(ui: &mut egui::Ui, text: String, weak: bool) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let text = egui::RichText::new(text).monospace();
        ui.label(if weak { text.weak() } else { text });
    });
}

fn cpu_cell(ui: &mut egui::Ui, cpu: Option<f64>) {
    let Some(cpu) = cpu else { return };
    // The bar is full at one core; the number goes on beyond it.
    let frac = (cpu / 100.0) as f32;
    let color = if cpu >= 90.0 {
        RED
    } else if cpu >= 30.0 {
        ORANGE
    } else {
        GREEN
    };
    level_bar(ui, egui::vec2(46.0, 7.0), frac, color);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let text = egui::RichText::new(format!("{cpu:.1}")).monospace();
        ui.label(if cpu < 0.05 {
            text.weak()
        } else if cpu >= 90.0 {
            text.color(RED)
        } else {
            text
        });
    });
}

fn level_bar(ui: &mut egui::Ui, size: egui::Vec2, fraction: f32, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter();
    let radius = egui::CornerRadius::same(3);
    painter.rect_filled(
        rect,
        radius,
        ui.visuals().faint_bg_color.gamma_multiply(1.5),
    );
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction > 0.0 {
        let w = (rect.width() * fraction).max(2.0);
        painter.rect_filled(
            egui::Rect::from_min_size(rect.min, egui::vec2(w, rect.height())),
            radius,
            color,
        );
    }
}

/// Green while there is room, orange from 70 %, red from 90 %.
fn level_color(fraction: f32) -> egui::Color32 {
    if fraction >= 0.9 {
        RED
    } else if fraction >= 0.7 {
        ORANGE
    } else {
        GREEN
    }
}

/// The newest value at the right edge; the line grows in from there.
fn sparkline(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    values: &VecDeque<f32>,
    max: f32,
    color: egui::Color32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        egui::CornerRadius::same(3),
        ui.visuals().faint_bg_color.gamma_multiply(1.5),
    );
    if values.len() >= 2 && max > 0.0 {
        let step = rect.width() / (HISTORY - 1) as f32;
        let left = rect.right() - step * (values.len() - 1) as f32;
        let points: Vec<egui::Pos2> = values
            .iter()
            .enumerate()
            .map(|(i, v)| {
                egui::pos2(
                    left + step * i as f32,
                    rect.bottom() - 1.0 - (v / max).clamp(0.0, 1.0) * (rect.height() - 2.0),
                )
            })
            .collect();
        painter.add(egui::Shape::line(points, egui::Stroke::new(1.5, color)));
    }
    resp
}

fn badge(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.2))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).small().color(color));
        });
}

/// A weak label with its value underneath, wrapped: paths and command lines get long.
fn field(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.weak(label);
    ui.add(egui::Label::new(egui::RichText::new(value).monospace()).wrap());
    ui.add_space(4.0);
}

fn signer_badge(signer: &Signer) -> (String, egui::Color32) {
    match signer {
        Signer::Apple => ("Apple".to_string(), GREEN),
        Signer::AppStore => ("App Store".to_string(), GREEN),
        Signer::Developer(name) => (name.clone(), BLUE),
        Signer::AdHoc => ("ad hoc signature".to_string(), ORANGE),
        Signer::Unsigned => ("unsigned".to_string(), RED),
        Signer::Unknown => ("signature unknown".to_string(), ORANGE),
    }
}

fn signer_text(sig: &Signature) -> String {
    let who = match &sig.signer {
        Signer::Apple => "Apple: part of macOS or an Apple app".to_string(),
        Signer::AppStore => "Apple, for the Mac App Store".to_string(),
        Signer::Developer(name) => format!("{name}, a developer identified by Apple"),
        Signer::AdHoc => {
            "Nobody in particular (ad hoc): built on this Mac or by a tool such as Homebrew"
                .to_string()
        }
        Signer::Unsigned => "Not signed".to_string(),
        Signer::Unknown => "Could not be read".to_string(),
    };
    if sig.hardened {
        format!("{who}; hardened runtime")
    } else {
        who
    }
}

// MARK: helpers

fn push(history: &mut VecDeque<f32>, value: f32) {
    if history.len() == HISTORY {
        history.pop_front();
    }
    history.push_back(value);
}

fn spawn_quiet(cmd: &mut Command) {
    let _ = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn find_rustdu() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    [
        Some(PathBuf::from("/Applications/RustDU.app")),
        home.map(|h| h.join("Applications/RustDU.app")),
    ]
    .into_iter()
    .flatten()
    .find(|p| p.is_dir())
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// "812 MB", "1.4 GB": decimal units, for bytes on disk and on the wire.
fn size(bytes: u64) -> String {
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

/// Memory in binary units under decimal names, the way Activity Monitor and "48 GB of RAM"
/// count it.
fn mem_size(bytes: u64) -> String {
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

/// "1.2 MB/s"
fn rate(bytes_per_sec: f64) -> String {
    format!("{}/s", size(bytes_per_sec.max(0.0) as u64))
}

/// A rate for the table: nothing at all for a trickle, so that real traffic stands out.
fn quiet_rate(bytes_per_sec: f64) -> String {
    if bytes_per_sec < 1.0 {
        String::new()
    } else {
        rate(bytes_per_sec)
    }
}

/// "12,345"
fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "3 h ago"
fn ago(secs: i64, now: i64) -> String {
    let d = (now - secs).max(0);
    match d {
        0..60 => "just now".to_string(),
        60..3600 => format!("{} min ago", d / 60),
        3600..86400 => format!("{} h ago", d / 3600),
        _ => format!("{} d ago", d / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn proc(pid: Pid, ppid: Pid, owner: Pid, name: &str, cpu: f32) -> Proc {
        Proc {
            pid,
            ppid,
            owner,
            uid: if pid < 100 { 0 } else { 501 },
            user: if pid < 100 { "root" } else { "me" }.into(),
            name: name.to_string(),
            path: format!("/Applications/{name}").into(),
            args: Arc::default(),
            start: 1,
            cpu: Some(cpu),
            mem: Some(1000),
            threads: Some(2),
            disk_read: None,
            disk_write: None,
            net_in: None,
            net_out: None,
            limited: false,
            thread_names: Arc::default(),
            in_folder: None,
        }
    }

    fn sample() -> Vec<Proc> {
        let mut procs = vec![
            proc(1, 0, 0, "launchd", 0.5),
            proc(50, 1, 1, "mds", 3.0),
            proc(200, 1, 1, "Browser", 10.0),
            proc(201, 200, 200, "Browser Helper", 40.0),
            // Started by launchd, but on the browser's account.
            proc(202, 1, 200, "WebContent", 25.0),
            proc(300, 1, 1, "Terminal", 1.0),
            proc(301, 300, 300, "zsh", 0.0),
            proc(302, 301, 300, "cargo", 60.0),
        ];
        procs[4].thread_names = vec!["JavaScriptCore libpas scavenger".to_string()].into();
        procs
    }

    fn rows(
        procs: &[Proc],
        query: &str,
        grouped: bool,
        open: &[Pid],
        uid: Option<u32>,
    ) -> Vec<Row> {
        let tokens: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        build_rows(
            procs,
            &View {
                tokens: &tokens,
                uid,
                grouped,
                sort: Sort {
                    col: Col::Cpu,
                    desc: true,
                },
                open: &open.iter().copied().collect(),
                folder: false,
            },
        )
    }

    fn names<'a>(procs: &'a [Proc], rows: &[Row]) -> Vec<&'a str> {
        rows.iter().map(|r| procs[r.idx].name.as_str()).collect()
    }

    #[test]
    fn flat_list_sorts_by_the_column() {
        let procs = sample();
        let r = rows(&procs, "", false, &[], None);
        assert_eq!(r.len(), procs.len());
        assert_eq!(
            names(&procs, &r)[..3],
            ["cargo", "Browser Helper", "WebContent"]
        );
        assert!(r.iter().all(|r| r.depth == 0 && r.below == 0));
    }

    #[test]
    fn folded_groups_carry_the_total_of_what_is_inside() {
        let procs = sample();
        let r = rows(&procs, "", true, &[], None);
        // Browser 10 + 40 + 25, Terminal 1 + 0 + 60; nothing nests under launchd.
        assert_eq!(names(&procs, &r), ["Browser", "Terminal", "mds", "launchd"]);
        assert_eq!(r[0].vals[0], Some(75.0));
        assert_eq!(r[0].below, 2);
        assert_eq!(r[0].vals[1], Some(3000.0));
        assert_eq!(r[1].vals[0], Some(61.0));
        assert_eq!(r[1].below, 2);
        assert_eq!(r[3].below, 0);
    }

    #[test]
    fn an_unfolded_group_shows_its_own_numbers_and_its_children() {
        let procs = sample();
        let r = rows(&procs, "", true, &[200, 300], None);
        assert_eq!(
            names(&procs, &r),
            [
                "Browser",
                "Browser Helper",
                "WebContent",
                "Terminal",
                "zsh",
                "mds",
                "launchd"
            ]
        );
        assert_eq!(r[0].vals[0], Some(10.0));
        assert!(r[0].open);
        assert_eq!(r[1].depth, 1);
        // zsh stays folded and stands for cargo too.
        assert_eq!(r[4].vals[0], Some(60.0));
        assert_eq!(r[4].below, 1);
    }

    #[test]
    fn scope_keeps_groups_whose_parent_is_out_of_sight() {
        let procs = sample();
        let r = rows(&procs, "", true, &[], Some(501));
        assert_eq!(names(&procs, &r), ["Browser", "Terminal"]);
    }

    #[test]
    fn search_is_flat_and_finds_names_pids_paths_and_threads() {
        let procs = sample();
        assert_eq!(
            names(&procs, &rows(&procs, "browser", true, &[], None)),
            ["Browser Helper", "Browser"]
        );
        assert_eq!(
            names(&procs, &rows(&procs, "browser help", true, &[], None)),
            ["Browser Helper"]
        );
        assert_eq!(
            names(&procs, &rows(&procs, "302", true, &[], None)),
            ["cargo"]
        );
        assert_eq!(
            names(&procs, &rows(&procs, "root", true, &[], None)),
            ["mds", "launchd"]
        );
        let by_thread = rows(&procs, "scavenger", true, &[], None);
        assert_eq!(names(&procs, &by_thread), ["WebContent"]);
        assert_eq!(
            by_thread[0].hit.as_deref(),
            Some("thread: JavaScriptCore libpas scavenger")
        );
        assert!(rows(&procs, "zzzz", true, &[], None).is_empty());
    }

    #[test]
    fn a_folder_lists_only_what_uses_it_and_says_how() {
        let mut procs = sample();
        procs[6].in_folder = Some("working folder".to_string());
        procs[7].in_folder = Some("has main.rs open".to_string());
        let r = build_rows(
            &procs,
            &View {
                tokens: &[],
                uid: None,
                grouped: true,
                sort: Sort {
                    col: Col::Cpu,
                    desc: true,
                },
                open: &HashSet::new(),
                folder: true,
            },
        );
        assert_eq!(names(&procs, &r), ["cargo", "zsh"]);
        assert_eq!(r[0].hit.as_deref(), Some("has main.rs open"));
        assert!(r.iter().all(|r| r.depth == 0));
    }

    #[test]
    fn every_menu_item_has_its_own_id_and_is_acted_on() {
        let (ctl, _ctl_rx) = mpsc::channel();
        let (_tx, rx) = mpsc::channel();
        let mut app = App::new(ctl, rx);
        let menus = app.menus();
        let ids: Vec<String> = menu::ids(&menus).iter().map(|s| s.to_string()).collect();
        let unique: HashSet<&String> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len());
        assert!(!ids.contains(&"view.everything".to_string()));

        let ctx = egui::Context::default();
        app.menu_action(&ctx, "view.mine");
        app.menu_action(&ctx, "view.grouped");
        app.menu_action(&ctx, "view.interval.5");
        app.menu_action(&ctx, "view.interval.7");
        app.menu_action(&ctx, "no.such.item");
        // Nothing is selected: the process items do nothing rather than guess.
        app.menu_action(&ctx, "process.force_quit");
        assert!(app.scope == Scope::Mine && !app.grouped && app.interval == 5);
        assert!(app.confirm.is_none());
        let ticked = |menus: &[Menu], id: &str| {
            menus.iter().flat_map(|m| &m.items).any(|i| {
                matches!(i, MenuItem::Action { id: have, checked: Some(true), .. } if have == id)
            })
        };
        assert!(ticked(&app.menus(), "view.mine") && !ticked(&app.menus(), "view.all"));
    }

    #[test]
    fn what_is_typed_after_redline() {
        let tmp = recording::tests::Temp::new("run.redline");
        let dir = tmp.0.parent().unwrap().to_path_buf();
        std::fs::write(&tmp.0, "").unwrap();
        let text = |p: &Path| p.to_string_lossy().into_owned();
        assert_eq!(parse_start("1234"), Start::Pid(1234));
        assert_eq!(parse_start(&text(&tmp.0)), Start::Recording(tmp.0.clone()));
        assert_eq!(
            parse_start(&text(&tmp.0).replace(".redline", ".REDLINE")),
            // The file system decides whether that is the same file.
            match tmp.0.with_extension("REDLINE") {
                upper if upper.is_file() => Start::Recording(upper),
                upper => Start::Search(text(&upper)),
            }
        );
        assert_eq!(parse_start(&text(&dir)), Start::Folder(dir.clone()));
        // A recording that is not there is not opened, and neither is a folder named like
        // one or a file of another kind.
        let missing = text(&dir.join("missing.redline"));
        assert_eq!(parse_start(&missing), Start::Search(missing.clone()));
        let folder = dir.join("folder.redline");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(parse_start(&text(&folder)), Start::Folder(folder));
        let other = dir.join("notes.txt");
        std::fs::write(&other, "").unwrap();
        assert_eq!(parse_start(&text(&other)), Start::Search(text(&other)));
        assert_eq!(parse_start("chrome"), Start::Search("chrome".to_string()));
    }

    #[test]
    fn what_patina_asks_the_module_for() {
        use module::Request;
        let tmp = recording::tests::Temp::new("asked.redline");
        let dir = tmp.0.parent().unwrap().to_path_buf();
        std::fs::write(&tmp.0, "").unwrap();
        assert_eq!(request_start(Request::Pid(77)), Start::Pid(77));
        assert_eq!(
            request_start(Request::Search("chrome".to_string())),
            Start::Search("chrome".to_string())
        );
        assert_eq!(
            request_start(Request::Folder(dir.clone())),
            Start::Folder(dir.clone())
        );
        assert_eq!(
            request_start(Request::Folder(tmp.0.clone())),
            Start::Recording(tmp.0.clone())
        );
        // A recording that is not there is not played: Redline lists who uses that path.
        let missing = dir.join("missing.redline");
        assert_eq!(
            request_start(Request::Folder(missing.clone())),
            Start::Folder(missing)
        );
    }

    #[test]
    fn a_module_shows_what_patina_asks_for_and_hands_links_on() {
        use module::{Link as Wire, Module, Request};
        let (ctl, ctl_rx) = mpsc::channel();
        let (_tx, rx) = mpsc::channel();
        let mut app = App::new(ctl, rx);
        Module::open(&mut app, Request::Search("chrome".to_string()));
        assert_eq!(app.query, "chrome");
        Module::open(&mut app, Request::Pid(77));
        assert_eq!(app.selected, Some(77));
        let dir = std::env::temp_dir();
        Module::open(&mut app, Request::Folder(dir.clone()));
        let resolved = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(app.folder.as_deref(), resolved.to_str());
        assert!(
            ctl_rx
                .try_iter()
                .any(|c| matches!(c, Ctl::Folder(Some(f)) if Path::new(&f) == resolved))
        );

        app.links = vec![
            Link::DiskUsage(PathBuf::from("/a")),
            Link::Project(PathBuf::from("/b")),
        ];
        assert_eq!(
            Module::take_links(&mut app),
            [
                Wire::DiskUsage(PathBuf::from("/a")),
                Wire::Project(PathBuf::from("/b"))
            ]
        );
        assert!(app.links.is_empty());
    }

    fn enabled(menus: &[Menu], id: &str) -> bool {
        menus
            .iter()
            .flat_map(|m| &m.items)
            .any(|i| matches!(i, MenuItem::Action { id: have, enabled: true, .. } if have == id))
    }

    /// Runs the app's background work until `done`, as frames would.
    fn wait(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
        let ctx = egui::Context::default();
        let began = Instant::now();
        while !done(app) {
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "waiting for {what}"
            );
            app.logic(&ctx, true);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_file_menu_comes_first_and_follows_what_is_going_on() {
        let (ctl, _ctl_rx) = mpsc::channel();
        let (_tx, rx) = mpsc::channel();
        let mut app = App::new(ctl, rx);
        let menus = app.menus();
        assert_eq!(menus[0].title, "File");
        assert_eq!(
            menu::ids(&menus[..1]),
            [
                "file.record",
                "file.stop_recording",
                "file.open_recording",
                "file.close_recording",
                "file.export_csv",
                "file.export_jsonl"
            ]
        );
        let on: Vec<&str> = menu::ids(&menus[..1])
            .into_iter()
            .filter(|id| enabled(&menus, id))
            .collect();
        assert_eq!(on, ["file.record", "file.open_recording"]);

        let ctx = egui::Context::default();
        app.menu_action(&ctx, "file.record");
        let dialog = app.record_dialog.as_ref().expect("the dialog opens");
        // Nothing is selected and no folder is looked into: everything, and never command
        // lines unless asked.
        assert!(dialog.target == Target::All && !dialog.command_lines);
        assert_eq!(app.record_targets(), [Target::All]);
        // Without a recording these do nothing.
        app.menu_action(&ctx, "file.stop_recording");
        app.menu_action(&ctx, "file.close_recording");
        app.menu_action(&ctx, "file.export_csv");
        assert!(app.recording.is_none() && app.play.is_none() && app.exporting.is_none());
    }

    fn ids(items: &[MenuItem]) -> Vec<(String, bool)> {
        items
            .iter()
            .map(|i| match i {
                MenuItem::Action { id, enabled, .. } => (id.clone(), *enabled),
                _ => ("-".to_string(), false),
            })
            .collect()
    }

    #[test]
    fn a_rows_right_click_menu_is_the_process_menu() {
        let (ctl, _ctl_rx) = mpsc::channel();
        let (_tx, rx) = mpsc::channel();
        let mut app = App::new(ctl, rx);
        // In Patina both sibling apps can be asked, so every item is there.
        app.embedded = true;
        app.snap = Some(recording::tests::snapshot(sample()));
        app.selected = Some(200);
        let menus = app.menus();
        let bar = &menus.iter().find(|m| m.title == "Process").unwrap().items;
        let p = app.chosen().unwrap();
        // What the table hands to the right-click menu of that row.
        let row = process_items(Some(p), app.sibling_links(), true);
        assert_eq!(ids(bar), ids(&row));
        let all: Vec<String> = ids(&row).into_iter().map(|(id, _)| id).collect();
        assert_eq!(
            all,
            [
                "process.sample",
                "-",
                "process.reveal",
                "process.copy_path",
                "process.copy_command",
                "process.copy_pid",
                "-",
                "process.rustdu",
                "process.hangar",
                "-",
                "process.contain",
                "-",
                "process.quit",
                "process.force_quit"
            ]
        );
        // Every button of the inspector is one of them, or the one for AgentsView.
        assert!(
            INSPECTOR_ITEMS
                .iter()
                .all(|i| *i == "process.agentsview" || all.iter().any(|a| a == i))
        );
        // An enabled item acts, a disabled one does nothing: this process has no command line.
        assert!(matches!(
            process_action("process.quit", p, app.sibling_links(), true),
            Some(Action::AskKill {
                pid: 200,
                force: false
            })
        ));
        assert!(process_action("process.copy_command", p, app.sibling_links(), true).is_none());
        // A recorded process may be gone: only what the recording knows is offered.
        let recorded = ids(&process_items(Some(p), app.sibling_links(), false));
        let on: Vec<&str> = recorded
            .iter()
            .filter(|(_, enabled)| *enabled)
            .map(|(id, _)| id.as_str())
            .collect();
        assert_eq!(on, ["process.copy_path", "process.copy_pid"]);
        // Standalone without RustDU or Hangar there is nothing to inspect in.
        let alone = Links {
            disk: false,
            project: false,
            contain: false,
            agents: false,
        };
        let alone: Vec<String> = ids(&process_items(Some(p), alone, true))
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert!(!alone.iter().any(|id| {
            id == "process.rustdu" || id == "process.hangar" || id == "process.contain"
        }));
    }

    #[test]
    fn agentsview_is_offered_where_it_has_run_and_only_for_an_agent() {
        let home = std::env::temp_dir().join("redline-agentsview-test");
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        assert!(!agentsview_set_up(&home));
        std::fs::create_dir(home.join(".agentsview")).unwrap();
        assert!(agentsview_set_up(&home));
        // Not running: no daemon file, so no address of its own.
        assert_eq!(agentsview_url(&home), None);
        std::fs::write(
            home.join(".agentsview/daemon.5241.json"),
            r#"{"metadata": {"browser_url": "http://127.0.0.1:9123"}}"#,
        )
        .unwrap();
        std::fs::write(home.join(".agentsview/config.toml"), "").unwrap();
        assert_eq!(
            agentsview_url(&home).as_deref(),
            Some("http://127.0.0.1:9123")
        );
        std::fs::remove_dir_all(&home).unwrap();

        let mut snap = recording::tests::snapshot(sample());
        let links = |agents| Links {
            disk: false,
            project: false,
            contain: false,
            agents,
        };
        let offered = |p: &Proc, agents| {
            ids(&process_items(Some(p), links(agents), true))
                .into_iter()
                .find(|(id, _)| id == "process.agentsview")
                .map(|(_, enabled)| enabled)
        };
        let p = snap.procs.iter_mut().find(|p| p.pid == 200).unwrap();
        // Without AgentsView the item is not there at all.
        assert_eq!(offered(p, false), None);
        // With it: there, and disabled for a process that is no agent.
        assert_eq!(offered(p, true), Some(false));
        assert!(process_action("process.agentsview", p, links(true), true).is_none());
        p.name = "claude".to_string();
        assert_eq!(offered(p, true), Some(true));
        assert!(matches!(
            process_action("process.agentsview", p, links(true), true),
            Some(Action::AgentsView)
        ));
        // The transcript outlives the process: a recorded agent can be opened there too.
        assert!(matches!(
            process_action("process.agentsview", p, links(true), false),
            Some(Action::AgentsView)
        ));
    }

    #[test]
    fn contain_is_offered_only_where_the_link_arrives() {
        use module::{Link as Wire, Module};
        let (ctl, _ctl_rx) = mpsc::channel();
        let (_tx, rx) = mpsc::channel();
        let mut app = App::new(ctl, rx);
        app.snap = Some(recording::tests::snapshot(sample()));
        app.selected = Some(200);
        let has = |app: &App| menu::ids(&app.menus()).contains(&"process.contain");
        // On its own there is nothing to launch Contain with.
        assert!(!has(&app));
        let ctx = egui::Context::default();
        app.menu_action(&ctx, "process.contain");
        assert!(app.links.is_empty());

        // Compiled into Patina: not served, so every link is read.
        app.embedded = true;
        assert!(has(&app));
        assert!(enabled(&app.menus(), "process.contain"));
        app.menu_action(&ctx, "process.contain");
        assert_eq!(Module::take_links(&mut app), [Wire::ContainProcess(200)]);

        // Served by a Patina of revision 1, which would drop the link; revision 2 reads it.
        let served = |r: u32| {
            app.ctx
                .data_mut(|d| d.insert_temp(egui::Id::unique("patina.module.revision"), r))
        };
        served(1);
        assert_eq!(module::revision(&app.ctx), Some(1));
        assert!(!has(&app));
        served(2);
        assert!(has(&app));
    }

    #[test]
    fn the_selected_process_and_the_folder_can_be_recorded() {
        let (ctl, _ctl_rx) = mpsc::channel();
        let (_tx, rx) = mpsc::channel();
        let mut app = App::new(ctl, rx);
        app.snap = Some(recording::tests::snapshot(sample()));
        app.folder = Some("/code".to_string());
        app.selected = Some(200);
        let browser = Target::Process {
            pid: 200,
            start: 1,
            name: "Browser".to_string(),
        };
        assert_eq!(
            app.record_targets(),
            [
                Target::All,
                browser.clone(),
                Target::Folder("/code".to_string())
            ]
        );
        app.ask_record();
        assert!(
            app.record_dialog
                .as_ref()
                .is_some_and(|d| d.target == browser)
        );
    }

    #[test]
    fn a_recording_is_made_through_the_sampler_and_played_back() {
        let tmp = recording::tests::Temp::new("app.redline");
        let (ctl, ctl_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let mut app = App::new(ctl, rx);
        let ctx = egui::Context::default();
        let live = || recording::tests::snapshot(vec![proc(900, 1, 1, "live", 1.0)]);
        tx.send(Msg::Snapshot(live())).unwrap();
        app.logic(&ctx, true);

        // Recording: the window hands the recorder to the sampler and only hears the count.
        app.start_recording(Options {
            path: tmp.0.clone(),
            target: Target::All,
            limit: None,
            command_lines: false,
            interval: Duration::from_secs(2),
        });
        let mut recorder = ctl_rx
            .try_iter()
            .find_map(|c| match c {
                Ctl::Record(Some(recorder)) => Some(recorder),
                _ => None,
            })
            .expect("the sampler is given the recorder");
        assert!(enabled(&app.menus(), "file.stop_recording"));
        assert!(!enabled(&app.menus(), "file.record"));
        assert!(!enabled(&app.menus(), "file.open_recording"));
        let mut procs = sample();
        assert!(recorder.feed(&recording::tests::snapshot(sample()), |_| false));
        procs.retain(|p| p.pid != 302);
        procs[2].cpu = Some(77.0);
        assert!(recorder.feed(&recording::tests::snapshot(procs), |_| false));
        wait(&mut app, "two samples", |a| {
            a.recording
                .as_ref()
                .is_some_and(|r| r.samples == 2 && r.bytes > 0)
        });
        // Another recording cannot be opened over the one being made.
        app.open_recording(tmp.0.clone());
        assert!(app.play.is_none() && app.notice.is_some());

        app.menu_action(&ctx, "file.stop_recording");
        assert!(matches!(ctl_rx.try_iter().last(), Some(Ctl::Record(None))));
        drop(recorder);
        wait(&mut app, "the file", |a| a.recording.is_none());
        let (file, text) = app.saved.clone().expect("it says where it went");
        assert_eq!(file, tmp.0);
        assert!(text.starts_with("Saved app.redline: 2 samples"), "{text}");

        // Playback: the table is built from the file, and the sampler is told to stop.
        app.selected = Some(900);
        app.open_recording(tmp.0.clone());
        wait(&mut app, "the first sample", |a| {
            a.play.as_ref().is_some_and(|p| p.index.is_some()) && a.snap.is_some()
        });
        let told: Vec<Ctl> = ctl_rx.try_iter().collect();
        assert!(matches!(told.last(), Some(Ctl::Paused(true))));
        assert!(told.iter().any(|c| matches!(c, Ctl::Select(None))));
        assert_eq!(app.snap.as_ref().unwrap().procs.len(), 8);
        app.grouped = false;
        app.rebuild_rows();
        let shown = |app: &App| -> Vec<String> {
            let procs = &app.snap.as_ref().unwrap().procs;
            names(procs, &app.rows)
                .iter()
                .map(|n| n.to_string())
                .collect()
        };
        assert_eq!(shown(&app)[..2], ["cargo", "Browser Helper"]);
        assert!(enabled(&app.menus(), "file.close_recording"));
        assert!(enabled(&app.menus(), "file.export_csv"));
        assert!(!enabled(&app.menus(), "file.record"));

        // A recorded process is inspected from the file and never acted on.
        app.apply(Action::Select(200), &ctx);
        assert_eq!(app.selected, Some(200));
        wait(&mut app, "the history", |a| {
            a.play.as_ref().is_some_and(|p| p.history.is_some())
        });
        let menus = app.menus();
        assert!(enabled(&menus, "process.copy_pid"));
        for id in [
            "process.sample",
            "process.quit",
            "process.force_quit",
            "view.paused",
        ] {
            assert!(!enabled(&menus, id), "{id}");
            app.menu_action(&ctx, id);
        }
        app.apply(
            Action::AskKill {
                pid: 200,
                force: true,
            },
            &ctx,
        );
        app.apply(Action::Sample(200), &ctx);
        assert!(app.confirm.is_none() && matches!(app.sampling, Sampling::Idle));
        assert!(!app.paused);
        assert!(
            ctl_rx
                .try_iter()
                .all(|c| !matches!(c, Ctl::Select(Some(_)))),
            "nothing is asked about a pid from a recording"
        );
        // A snapshot that was under way is not shown over the recording.
        tx.send(Msg::Snapshot(live())).unwrap();
        app.logic(&ctx, true);
        assert_eq!(app.snap.as_ref().unwrap().procs.len(), 8);

        // The cursor moves: the table shows that sample, the selection stays.
        app.play.as_mut().unwrap().seek(99);
        assert_eq!(app.play.as_ref().unwrap().cursor, 1);
        wait(&mut app, "the second sample", |a| {
            a.snap.as_ref().is_some_and(|s| s.procs.len() == 7)
        });
        app.rebuild_rows();
        assert_eq!(shown(&app)[0], "Browser");
        assert_eq!(app.selected, Some(200));
        let history = app.play.as_ref().unwrap().history.as_ref().unwrap();
        assert_eq!(history.points.len(), 2);

        // Export runs on its own thread and says how it went.
        let csv = tmp.0.with_extension("csv");
        app.export_to(csv.clone(), false);
        assert!(!enabled(&app.menus(), "file.export_csv"));
        wait(&mut app, "the export", |a| a.exporting.is_none());
        assert!(
            app.info
                .as_ref()
                .is_some_and(|(t, _)| t.starts_with("Exported 15 rows"))
        );
        assert_eq!(std::fs::read_to_string(&csv).unwrap().lines().count(), 16);
        app.export_to(tmp.0.clone(), true);
        assert!(app.exporting.is_none() && app.notice.is_some());

        // Closing brings the live processes back.
        app.menu_action(&ctx, "file.close_recording");
        assert!(app.play.is_none() && app.selected.is_none());
        assert_eq!(app.snap.as_ref().unwrap().procs[0].name, "live");
        assert!(matches!(ctl_rx.try_iter().last(), Some(Ctl::Paused(false))));
        assert!(enabled(&app.menus(), "file.record"));
    }

    #[test]
    fn a_file_that_is_not_a_recording_says_so_and_stays_live() {
        let tmp = recording::tests::Temp::new("not.redline");
        std::fs::write(
            &tmp.0,
            "not a database, however long this text may be made to be",
        )
        .unwrap();
        let (ctl, _ctl_rx) = mpsc::channel();
        let (_tx, rx) = mpsc::channel();
        let mut app = App::new(ctl, rx);
        app.open_recording(tmp.0.clone());
        assert!(app.play.is_some());
        wait(&mut app, "the refusal", |a| a.play.is_none());
        assert!(
            app.notice
                .as_ref()
                .is_some_and(|(t, _)| t.contains("not a Redline recording"))
        );
    }

    #[test]
    fn loose_matching_only_when_nothing_matches_as_typed() {
        let procs = sample();
        // "trml" is in no name, path or argument, but its letters are in Terminal, in order.
        assert_eq!(
            names(&procs, &rows(&procs, "trml", true, &[], None)),
            ["Terminal"]
        );
        // "car" matches cargo as typed, so nothing else is let in.
        assert_eq!(
            names(&procs, &rows(&procs, "car", true, &[], None)),
            ["cargo"]
        );
    }

    #[test]
    fn a_loop_in_ownership_does_not_hang_or_lose_rows() {
        let procs = vec![proc(200, 201, 201, "a", 1.0), proc(201, 200, 200, "b", 2.0)];
        let r = rows(&procs, "", true, &[200, 201], None);
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn formatting() {
        assert_eq!(size(999), "999 B");
        assert_eq!(size(812_000_000), "812.0 MB");
        assert_eq!(size(1_400_000_000), "1.40 GB");
        assert_eq!(rate(1_200_000.0), "1.2 MB/s");
        assert_eq!(mem_size(48 << 30), "48.00 GB");
        assert_eq!(mem_size(3 << 19), "1.5 MB");
        assert_eq!(quiet_rate(0.4), "");
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(count(12), "12");
        assert_eq!(ago(100, 100 + 7200), "2 h ago");
        assert_eq!(ago(100, 130), "just now");
    }
}
