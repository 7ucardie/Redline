//! The Patina suite, as an app on its own shows it: the other apps and Patina, which runs them all in
//! one window. The same file in every app of the suite, copied verbatim; change it in all of them at
//! once. Embedded in Patina none of this is shown: Patina already is the suite.

use crate::menu::{Menu, MenuItem};
use eframe::egui;
use std::path::{Path, PathBuf};

/// The id of the menu item that opens the suite window, where the app has a menu bar of its own.
pub const MENU_ID: &str = "suite.about";
pub const MENU_LABEL: &str = "The Patina Suite…";

pub struct SuiteApp {
    pub name: &'static str,
    /// What it shows, in a few words.
    pub what: &'static str,
    /// owner/name on GitHub.
    pub repo: &'static str,
}

/// Patina first, then the apps in the order of Patina's rail, then Contain, which acts.
pub const APPS: &[SuiteApp] = &[
    SuiteApp {
        name: "Patina",
        what: "All of these in one window",
        repo: "7ucardie/Patina",
    },
    SuiteApp {
        name: "Redline",
        what: "Processes: what is running and what it is doing",
        repo: "7ucardie/Redline",
    },
    SuiteApp {
        name: "RustDU",
        what: "Disk: where the space went",
        repo: "7ucardie/RustDU",
    },
    SuiteApp {
        name: "Hangar",
        what: "Projects: every AI coding project on this machine",
        repo: "evandervecht/hangar",
    },
    SuiteApp {
        name: "Ignition",
        what: "Startup: everything that starts by itself",
        repo: "7ucardie/Ignition",
    },
    SuiteApp {
        name: "Spare",
        what: "Backups: what would be lost if this disk died",
        repo: "7ucardie/Spare",
    },
    SuiteApp {
        name: "Relay",
        what: "Network: every connection and listening port, by process",
        repo: "7ucardie/Relay",
    },
    SuiteApp {
        name: "Scout",
        what: "What stands out across the other apps",
        repo: "7ucardie/Scout",
    },
    SuiteApp {
        name: "Lookout",
        what: "Your other computers and clusters, many at once",
        repo: "7ucardie/Lookout",
    },
    SuiteApp {
        name: "Contain",
        what: "Act: pause, end, quarantine or block, each after asking",
        repo: "7ucardie/Contain",
    },
];

/// Every app of the suite but this one.
pub fn others(me: &str) -> impl Iterator<Item = &'static SuiteApp> + use<'_> {
    APPS.iter()
        .filter(move |a| !a.name.eq_ignore_ascii_case(me))
}

/// The menus with the suite item added to the application menu, which the menu bar takes from the
/// menu titled like the app.
pub fn with_menu(app_name: &str, mut menus: Vec<Menu>) -> Vec<Menu> {
    let item = MenuItem::action(MENU_ID, MENU_LABEL);
    match menus.iter_mut().find(|m| m.title == app_name) {
        Some(menu) => {
            menu.items.push(MenuItem::Separator);
            menu.items.push(item);
        }
        None => menus.insert(
            0,
            Menu {
                title: app_name.to_string(),
                items: vec![item],
            },
        ),
    }
    menus
}

/// Where to download it: the release page, which lists the downloads for every system.
pub fn download_url(app: &SuiteApp) -> String {
    format!("https://github.com/{}/releases/latest", app.repo)
}

/// The places an app bundle is looked for, in order.
pub fn candidates(name: &str, home: Option<&Path>) -> Vec<PathBuf> {
    let bundle = format!("{name}.app");
    let mut out = vec![Path::new("/Applications").join(&bundle)];
    if let Some(home) = home {
        out.push(home.join("Applications").join(&bundle));
    }
    out
}

/// The installed bundle of an app, on macOS; elsewhere apps are not bundles, so None.
#[cfg(target_os = "macos")]
pub fn installed(name: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    candidates(name, home.as_deref())
        .into_iter()
        .find(|p| p.is_dir())
}

#[cfg(not(target_os = "macos"))]
pub fn installed(_name: &str) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "macos")]
fn launch(bundle: &Path) {
    // Not waited for: the window never waits on a subprocess.
    if let Ok(mut child) = std::process::Command::new("/usr/bin/open")
        .arg("-a")
        .arg(bundle)
        .spawn()
    {
        std::thread::spawn(move || child.wait());
    }
}

#[cfg(not(target_os = "macos"))]
fn launch(_bundle: &Path) {}

/// A small link for an app without a menu bar of its own, at the bottom of its window.
pub fn strip(ui: &mut egui::Ui, open: &mut bool) {
    egui::Panel::bottom("patina-suite-strip").show(ui, |ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Part of the Patina suite").clicked() {
                *open = true;
            }
        });
    });
}

/// The suite window, while `open`. Bundles are looked for once each time it opens.
pub fn window(
    ctx: &egui::Context,
    open: &mut bool,
    me: &str,
    found: &mut Option<Vec<Option<PathBuf>>>,
) {
    if !*open {
        *found = None;
        return;
    }
    let found = found.get_or_insert_with(|| others(me).map(|a| installed(a.name)).collect());
    let response = egui::Modal::new(egui::Id::unique("patina-suite")).show(ctx, |ui| {
        ui.set_max_width(520.0);
        ui.heading(format!("{me} is part of the Patina suite"));
        ui.label(format!(
            "Each app works on its own. Patina runs them in one window, where {me} links to the others: \
             open a process from one in another, with one menu bar and one look."
        ));
        ui.add_space(8.0);
        egui::Grid::new("patina-suite-apps").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
            for (app, bundle) in others(me).zip(found.iter()) {
                ui.strong(app.name);
                ui.label(app.what);
                match bundle {
                    Some(path) => {
                        if ui.button("Open").clicked() {
                            launch(path);
                        }
                    }
                    None => {
                        ui.hyperlink_to("Download", download_url(app));
                    }
                }
                ui.end_row();
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.hyperlink_to("About the suite", "https://7ucardie.github.io/Patina/");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    ui.close();
                }
            });
        });
    });
    if response.should_close() {
        *open = false;
    }
}

#[cfg(test)]
mod suite_tests {
    use super::*;

    #[test]
    fn others_leave_out_this_app_only() {
        let names: Vec<_> = others("relay").map(|a| a.name).collect();
        assert_eq!(names.len(), APPS.len() - 1);
        assert!(!names.contains(&"Relay"));
        assert_eq!(names[0], "Patina");
        assert_eq!(others("Patina").count(), APPS.len() - 1);
    }

    #[test]
    fn every_app_has_a_repository_and_words() {
        for a in APPS {
            assert_eq!(a.repo.split('/').count(), 2, "{}", a.name);
            assert!(!a.what.is_empty() && !a.what.ends_with('.'), "{}", a.name);
        }
        assert_eq!(
            download_url(&APPS[1]),
            "https://github.com/7ucardie/Redline/releases/latest"
        );
    }

    #[test]
    fn the_item_goes_in_the_application_menu() {
        let view = Menu {
            title: "View".to_string(),
            items: vec![MenuItem::action("view.a", "A")],
        };
        let menus = with_menu("Relay", vec![view.clone()]);
        assert_eq!(menus.len(), 2);
        assert_eq!(menus[0].title, "Relay");
        assert_eq!(menus[0].items, [MenuItem::action(MENU_ID, MENU_LABEL)]);
        assert_eq!(menus[1], view);
        let own = Menu {
            title: "Relay".to_string(),
            items: vec![MenuItem::action("relay.x", "X")],
        };
        let menus = with_menu("Relay", vec![own]);
        assert_eq!(menus.len(), 1);
        assert_eq!(menus[0].items.len(), 3);
        assert_eq!(menus[0].items[2], MenuItem::action(MENU_ID, MENU_LABEL));
    }

    #[test]
    fn bundles_are_looked_for_in_both_applications_folders() {
        assert_eq!(
            candidates("Spare", Some(Path::new("/Users/me"))),
            [
                PathBuf::from("/Applications/Spare.app"),
                PathBuf::from("/Users/me/Applications/Spare.app")
            ]
        );
        assert_eq!(
            candidates("Spare", None),
            [PathBuf::from("/Applications/Spare.app")]
        );
    }
}
