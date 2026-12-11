//! The menus as data, and the macOS menu bar built from them. The same description is used
//! by Redline on its own and by the Patina suite, which shows the menus of whichever app is
//! on screen.

use eframe::egui;
use muda::accelerator::{Accelerator, Code, Modifiers};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, channel};

#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    pub title: String,
    pub items: Vec<MenuItem>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MenuItem {
    Action {
        /// Handed back to `App::menu_action`.
        id: String,
        label: String,
        enabled: bool,
        /// Some for an item that shows a tick.
        checked: Option<bool>,
        shortcut: Option<egui::KeyboardShortcut>,
    },
    Submenu(Menu),
    Separator,
}

impl MenuItem {
    pub fn action(id: &str, label: &str) -> MenuItem {
        MenuItem::Action {
            id: id.to_string(),
            label: label.to_string(),
            enabled: true,
            checked: None,
            shortcut: None,
        }
    }

    pub fn enabled(mut self, on: bool) -> MenuItem {
        if let MenuItem::Action { enabled, .. } = &mut self {
            *enabled = on;
        }
        self
    }

    pub fn checked(mut self, on: bool) -> MenuItem {
        if let MenuItem::Action { checked, .. } = &mut self {
            *checked = Some(on);
        }
        self
    }

    pub fn shortcut(mut self, keys: egui::KeyboardShortcut) -> MenuItem {
        if let MenuItem::Action { shortcut, .. } = &mut self {
            *shortcut = Some(keys);
        }
        self
    }
}

/// Every action id in these menus, submenus included, in order.
pub fn ids(menus: &[Menu]) -> Vec<&str> {
    fn walk<'a>(items: &'a [MenuItem], out: &mut Vec<&'a str>) {
        for item in items {
            match item {
                MenuItem::Action { id, .. } => out.push(id),
                MenuItem::Submenu(menu) => walk(&menu.items, out),
                MenuItem::Separator => {}
            }
        }
    }
    let mut out = Vec::new();
    for menu in menus {
        walk(&menu.items, &mut out);
    }
    out
}

/// What decides whether the bar can be updated in place: titles, ids and their order, but
/// not labels, ticks or whether an item is enabled.
fn shape(menus: &[Menu]) -> Vec<String> {
    fn walk(menu: &Menu, out: &mut Vec<String>) {
        out.push(format!("[{}", menu.title));
        for item in &menu.items {
            match item {
                MenuItem::Action {
                    id,
                    checked,
                    shortcut,
                    ..
                } => out.push(format!("{id} {} {shortcut:?}", checked.is_some())),
                MenuItem::Submenu(menu) => walk(menu, out),
                MenuItem::Separator => out.push("-".to_string()),
            }
        }
        out.push("]".to_string());
    }
    let mut out = Vec::new();
    for menu in menus {
        walk(menu, &mut out);
    }
    out
}

fn accelerator(keys: &egui::KeyboardShortcut) -> Option<Accelerator> {
    use egui::Key;
    let code = match keys.logical_key {
        Key::A => Code::KeyA,
        Key::B => Code::KeyB,
        Key::C => Code::KeyC,
        Key::D => Code::KeyD,
        Key::E => Code::KeyE,
        Key::F => Code::KeyF,
        Key::G => Code::KeyG,
        Key::H => Code::KeyH,
        Key::I => Code::KeyI,
        Key::J => Code::KeyJ,
        Key::K => Code::KeyK,
        Key::L => Code::KeyL,
        Key::M => Code::KeyM,
        Key::N => Code::KeyN,
        Key::O => Code::KeyO,
        Key::P => Code::KeyP,
        Key::Q => Code::KeyQ,
        Key::R => Code::KeyR,
        Key::S => Code::KeyS,
        Key::T => Code::KeyT,
        Key::U => Code::KeyU,
        Key::V => Code::KeyV,
        Key::W => Code::KeyW,
        Key::X => Code::KeyX,
        Key::Y => Code::KeyY,
        Key::Z => Code::KeyZ,
        Key::Num0 => Code::Digit0,
        Key::Num1 => Code::Digit1,
        Key::Num2 => Code::Digit2,
        Key::Num3 => Code::Digit3,
        Key::Num4 => Code::Digit4,
        Key::Num5 => Code::Digit5,
        Key::Num6 => Code::Digit6,
        Key::Num7 => Code::Digit7,
        Key::Num8 => Code::Digit8,
        Key::Num9 => Code::Digit9,
        Key::Comma => Code::Comma,
        Key::Period => Code::Period,
        Key::Backspace => Code::Backspace,
        Key::Delete => Code::Delete,
        Key::Enter => Code::Enter,
        Key::F5 => Code::F5,
        // A key the bar cannot show still works: egui handles it.
        _ => return None,
    };
    let m = keys.modifiers;
    let mut mods = Modifiers::empty();
    if m.command || m.mac_cmd {
        mods |= Modifiers::META;
    }
    if m.ctrl {
        mods |= Modifiers::CONTROL;
    }
    if m.shift {
        mods |= Modifiers::SHIFT;
    }
    if m.alt {
        mods |= Modifiers::ALT;
    }
    Some(Accelerator::new(mods, code))
}

enum Handle {
    Plain(muda::MenuItem),
    Check(muda::CheckMenuItem),
}

/// The menu bar at the top of the screen.
pub struct Native {
    shown: Vec<Menu>,
    name: String,
    // Kept for as long as it is the bar: AppKit shows it, muda owns it.
    bar: Option<muda::Menu>,
    handles: HashMap<String, Handle>,
    clicks: Receiver<String>,
    /// A tick the system flipped by itself has to be put back to what the app says.
    stale: bool,
}

impl Native {
    /// Takes over muda's one event handler: an app with a tray menu has to route by id.
    pub fn new(ctx: &egui::Context) -> Native {
        let (tx, clicks) = channel();
        let ctx = ctx.clone();
        muda::MenuEvent::set_event_handler(Some(std::sync::Arc::new(
            move |event: muda::MenuEvent| {
                let _ = tx.send(event.id().0.clone());
                // The click arrives between frames; without this nothing would act on it.
                ctx.request_repaint();
            },
        )));
        Native {
            shown: Vec::new(),
            name: String::new(),
            bar: None,
            handles: HashMap::new(),
            clicks,
            stale: false,
        }
    }

    /// Shows these menus, after the application menu and a standard Edit menu. A menu titled
    /// like the app adds its items to the application menu, one titled Edit to the Edit menu.
    pub fn set(&mut self, app_name: &str, menus: &[Menu]) {
        if self.bar.is_some() && self.name == app_name && self.shown == menus && !self.stale {
            return;
        }
        let same_shape =
            self.bar.is_some() && self.name == app_name && shape(&self.shown) == shape(menus);
        if same_shape {
            self.update(menus);
        } else {
            self.build(app_name, menus);
        }
        self.shown = menus.to_vec();
        self.name = app_name.to_string();
        self.stale = false;
    }

    /// The ids of the items chosen since the last call.
    pub fn clicked(&mut self) -> Vec<String> {
        let ids: Vec<String> = self.clicks.try_iter().collect();
        self.stale |= !ids.is_empty();
        ids
    }

    fn update(&self, menus: &[Menu]) {
        fn walk(handles: &HashMap<String, Handle>, items: &[MenuItem]) {
            for item in items {
                match item {
                    MenuItem::Action {
                        id,
                        label,
                        enabled,
                        checked,
                        ..
                    } => match handles.get(id) {
                        Some(Handle::Plain(item)) => {
                            item.set_text(label);
                            item.set_enabled(*enabled);
                        }
                        Some(Handle::Check(item)) => {
                            item.set_text(label);
                            item.set_enabled(*enabled);
                            item.set_checked(checked.unwrap_or(false));
                        }
                        None => {}
                    },
                    MenuItem::Submenu(menu) => walk(handles, &menu.items),
                    MenuItem::Separator => {}
                }
            }
        }
        for menu in menus {
            walk(&self.handles, &menu.items);
        }
    }

    fn build(&mut self, app_name: &str, menus: &[Menu]) {
        use muda::PredefinedMenuItem as Std;
        self.handles.clear();
        let bar = muda::Menu::new();
        let own = |title: &str| menus.iter().find(|m| m.title == title);

        let app = muda::Submenu::new(app_name, true);
        let _ = app.append(&Std::about(None, None));
        let _ = app.append(&Std::separator());
        if let Some(menu) = own(app_name) {
            self.fill(&app, &menu.items);
            let _ = app.append(&Std::separator());
        }
        let _ = app.append_items(&[
            &Std::hide(None),
            &Std::hide_others(None),
            &Std::show_all(None),
            &Std::separator(),
            &Std::quit(None),
        ]);
        let _ = bar.append(&app);

        // Text fields get their cut, copy and paste from these.
        let edit = muda::Submenu::new("Edit", true);
        let _ = edit.append_items(&[
            &Std::undo(None),
            &Std::redo(None),
            &Std::separator(),
            &Std::cut(None),
            &Std::copy(None),
            &Std::paste(None),
            &Std::select_all(None),
        ]);
        if let Some(menu) = own("Edit") {
            let _ = edit.append(&Std::separator());
            self.fill(&edit, &menu.items);
        }
        let _ = bar.append(&edit);

        for menu in menus {
            if menu.title == app_name || menu.title == "Edit" {
                continue;
            }
            let sub = muda::Submenu::new(&menu.title, true);
            self.fill(&sub, &menu.items);
            let _ = bar.append(&sub);
            match menu.title.as_str() {
                "Window" => sub.set_as_windows_menu_for_nsapp(),
                "Help" => sub.set_as_help_menu_for_nsapp(),
                _ => {}
            }
        }
        bar.init_for_nsapp();
        self.bar = Some(bar);
    }

    fn fill(&mut self, into: &muda::Submenu, items: &[MenuItem]) {
        for item in items {
            match item {
                MenuItem::Action {
                    id,
                    label,
                    enabled,
                    checked,
                    shortcut,
                } => {
                    let keys = shortcut.as_ref().and_then(accelerator);
                    let handle = match checked {
                        Some(on) => {
                            let item = muda::CheckMenuItem::with_id(
                                id.as_str(),
                                label,
                                *enabled,
                                *on,
                                keys,
                            );
                            let _ = into.append(&item);
                            Handle::Check(item)
                        }
                        None => {
                            let item = muda::MenuItem::with_id(id.as_str(), label, *enabled, keys);
                            let _ = into.append(&item);
                            Handle::Plain(item)
                        }
                    };
                    self.handles.insert(id.clone(), handle);
                }
                MenuItem::Submenu(menu) => {
                    let sub = muda::Submenu::new(&menu.title, true);
                    self.fill(&sub, &menu.items);
                    let _ = into.append(&sub);
                }
                MenuItem::Separator => {
                    let _ = into.append(&muda::PredefinedMenuItem::separator());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<Menu> {
        vec![Menu {
            title: "View".to_string(),
            items: vec![
                MenuItem::action("view.a", "A").checked(true),
                MenuItem::Separator,
                MenuItem::Submenu(Menu {
                    title: "More".to_string(),
                    items: vec![MenuItem::action("view.b", "B")],
                }),
            ],
        }]
    }

    #[test]
    fn ids_include_those_in_submenus() {
        assert_eq!(ids(&sample()), ["view.a", "view.b"]);
    }

    #[test]
    fn a_tick_or_label_does_not_change_the_shape_but_an_item_does() {
        let before = sample();
        let mut ticked = sample();
        ticked[0].items[0] = MenuItem::action("view.a", "Renamed")
            .checked(false)
            .enabled(false);
        assert_eq!(shape(&before), shape(&ticked));
        let mut longer = sample();
        longer[0].items.push(MenuItem::action("view.c", "C"));
        assert_ne!(shape(&before), shape(&longer));
    }

    #[test]
    fn shortcuts_the_bar_can_show() {
        let keys = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::F);
        assert_eq!(
            accelerator(&keys),
            Some(Accelerator::new(Modifiers::META, Code::KeyF))
        );
        let odd = egui::KeyboardShortcut::new(egui::Modifiers::NONE, egui::Key::Escape);
        assert_eq!(accelerator(&odd), None);
    }
}
