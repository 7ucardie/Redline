//! `redline --patina-module` as Patina starts it: it says hello, draws a first frame when
//! asked, asks for its file panels, and quits when told to or when Patina goes away. Both
//! Patinas are played: one of revision 1, which shows panels, and one of revision 0 (Patina
//! 0.2.0). The window and the module are macOS only, like the window.
#![cfg(target_os = "macos")]

use redline::module::{self, FromModule, ToModule};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn start() -> Child {
    Command::new(env!("CARGO_BIN_EXE_redline"))
        .arg(module::ARG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("redline starts")
}

fn send(child: &mut Child, message: &ToModule) {
    module::write_frame(child.stdin.as_mut().unwrap(), &module::encode(message)).unwrap();
}

/// The hello of a Patina of this revision, or of Patina 0.2.0, which names none.
fn hello(child: &mut Child, revision: bool) {
    let hello = ToModule::Hello {
        protocol: module::PROTOCOL,
        patina: "0.0.0-test".to_string(),
    };
    let bytes = if revision {
        module::encode_hello(&hello)
    } else {
        module::encode(&hello)
    };
    module::write_frame(child.stdin.as_mut().unwrap(), &bytes).unwrap();
}

/// The next output, or the next panel asked for.
fn output(child: &mut Child) -> Result<Box<module::Output>, module::Dialog> {
    loop {
        match next(child) {
            (_, FromModule::Output(output)) => return Ok(output),
            (_, FromModule::Dialog(dialog)) => return Err(dialog),
            (_, FromModule::Repaint { .. }) => {}
            (_, FromModule::Hello { .. }) => panic!("a second hello"),
        }
    }
}

fn next(child: &mut Child) -> (Vec<u8>, FromModule) {
    let bytes = module::read_frame(child.stdout.as_mut().unwrap())
        .unwrap()
        .expect("a message");
    let message = module::decode(&bytes).unwrap();
    (bytes, message)
}

fn ends_within(child: &mut Child, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if child.try_wait().unwrap().is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

fn frame(time: f64) -> ToModule {
    ToModule::Frame(Box::new(module::Frame {
        input: eframe::egui::RawInput {
            screen_rect: Some(eframe::egui::Rect::from_min_size(
                eframe::egui::Pos2::ZERO,
                eframe::egui::vec2(1400.0, 860.0),
            )),
            time: Some(time),
            ..Default::default()
        },
        pixels_per_point: 2.0,
        visuals: Some(eframe::egui::Visuals::dark()),
        active: true,
    }))
}

#[test]
fn answers_hello_and_draws_a_first_frame() {
    let mut child = start();
    hello(&mut child, true);
    let (bytes, hello) = next(&mut child);
    assert_eq!(module::hello_protocol(&bytes), Some(module::PROTOCOL));
    assert_eq!(
        module::hello_revision::<FromModule>(&bytes),
        module::REVISION
    );
    let FromModule::Hello { name, .. } = hello else {
        panic!("the first message is a hello")
    };
    assert_eq!(name, "Redline");

    let sent = Instant::now();
    send(&mut child, &frame(0.0));
    let (bytes, mut output) = loop {
        match next(&mut child) {
            (bytes, FromModule::Output(output)) => break (bytes, output),
            // Background work asking for frames may come first.
            (_, FromModule::Repaint { .. }) => {}
            (_, FromModule::Hello { .. }) => panic!("a second hello"),
            (_, FromModule::Dialog(_)) => panic!("a panel nobody asked for"),
        }
    };
    eprintln!(
        "first frame: {} bytes, {} meshes, round trip {:?}",
        bytes.len(),
        output.meshes.len(),
        sent.elapsed()
    );
    assert!(output.drawn);
    assert!(!output.meshes.is_empty());
    // The font atlas comes with the first frame.
    assert!(!output.textures.set.is_empty());
    let menus = output.menus.take().expect("menus with the first frame");
    let titles: Vec<&str> = menus.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(titles, ["File", "View", "Process"]);

    // A second frame with nothing new: no fonts again, no menus again.
    send(&mut child, &frame(0.1));
    let output = loop {
        if let (_, FromModule::Output(output)) = next(&mut child) {
            break output;
        }
    };
    assert!(output.menus.is_none());

    send(&mut child, &ToModule::Quit);
    assert!(ends_within(&mut child, Duration::from_secs(5)));
}

#[test]
fn open_recording_asks_patina_for_its_panel() {
    let mut child = start();
    hello(&mut child, true);
    let _ = next(&mut child);
    send(&mut child, &frame(0.0));
    assert!(output(&mut child).is_ok());
    send(
        &mut child,
        &ToModule::MenuAction("file.open_recording".to_string()),
    );
    send(&mut child, &frame(0.1));
    let dialog = loop {
        if let Err(dialog) = output(&mut child) {
            break dialog;
        }
        send(&mut child, &frame(0.2));
    };
    let module::DialogKind::Open { filters } = &dialog.kind else {
        panic!("not an open panel: {dialog:?}")
    };
    assert_eq!(filters[0].extensions, ["redline"]);
    // Cancelled, as Patina answers when the user closes the panel: nothing is opened.
    send(
        &mut child,
        &ToModule::DialogResult {
            id: dialog.id,
            path: None,
        },
    );
    send(&mut child, &frame(0.3));
    let drawn = output(&mut child).expect("a frame, not a second panel");
    assert!(drawn.drawn);
    send(&mut child, &ToModule::Quit);
    assert!(ends_within(&mut child, Duration::from_secs(5)));
}

#[test]
fn a_patina_without_panels_is_never_asked_for_one() {
    let mut child = start();
    // Patina 0.2.0 would stop a module that sent it a message it does not know.
    hello(&mut child, false);
    let _ = next(&mut child);
    send(&mut child, &frame(0.0));
    assert!(output(&mut child).is_ok());
    send(
        &mut child,
        &ToModule::MenuAction("file.open_recording".to_string()),
    );
    for i in 1..4 {
        send(&mut child, &frame(f64::from(i) * 0.1));
        assert!(output(&mut child).is_ok(), "a panel asked of Patina 0.2.0");
    }
    send(&mut child, &ToModule::Quit);
    assert!(ends_within(&mut child, Duration::from_secs(5)));
}

#[test]
fn quits_when_patina_goes_away() {
    let mut child = start();
    hello(&mut child, true);
    let _ = next(&mut child);
    drop(child.stdin.take());
    assert!(ends_within(&mut child, Duration::from_secs(5)));
}

#[test]
fn leaves_a_patina_of_another_protocol() {
    let mut child = start();
    send(
        &mut child,
        &ToModule::Hello {
            protocol: module::PROTOCOL + 1,
            patina: "99.0.0".to_string(),
        },
    );
    // It still says who it is, so that Patina can say which side needs an update.
    let (bytes, _) = next(&mut child);
    assert_eq!(module::hello_protocol(&bytes), Some(module::PROTOCOL));
    assert!(ends_within(&mut child, Duration::from_secs(5)));
}
