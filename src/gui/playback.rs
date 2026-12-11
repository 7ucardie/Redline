//! Playing a recording back: the banner, the timeline with its cursor, and the inspector of
//! a process over the whole recording. The file is read on the reader thread; what is here
//! only draws what that thread has sent.

use super::{Action, BLUE, GREEN, ORANGE, RED, ROW_HEIGHT, badge, count, field, mem_size, rate};
use crate::recording::{self, History, Index, Loaded, Request, SampleRow, Target, Usage};
use crate::sampler::Snapshot;
use crate::sys;
use eframe::egui;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

pub(super) struct Playback {
    pub path: PathBuf,
    requests: Sender<Request>,
    pub loaded: Receiver<Loaded>,
    /// None while the file is being opened.
    pub index: Option<Arc<Index>>,
    /// The sample the cursor is on. The table shows the last one that was read, which is
    /// this one as soon as the reader has caught up.
    pub cursor: usize,
    /// For each process of the snapshot in the table its row in the recording.
    pub ids: Vec<i64>,
    /// The process in the inspector, by its row in the recording: a pid can be another
    /// process later on.
    pub process: Option<i64>,
    pub history: Option<History>,
    filter: String,
    /// The timeline takes the keyboard when the recording opens.
    focus: bool,
    /// The live snapshot from before, put back when the recording is closed.
    pub live: Option<Snapshot>,
}

/// What was clicked in the banner.
pub(super) enum Banner {
    Close,
    ExportCsv,
    ExportJsonl,
}

impl Playback {
    pub fn open(path: PathBuf, ctx: &egui::Context, live: Option<Snapshot>) -> Playback {
        let ctx = ctx.clone();
        let (requests, loaded) = recording::open(path.clone(), move || ctx.request_repaint());
        Playback {
            path,
            requests,
            loaded,
            index: None,
            cursor: 0,
            ids: Vec::new(),
            process: None,
            history: None,
            filter: String::new(),
            focus: true,
            live,
        }
    }

    /// The index has arrived: show the first sample.
    pub fn begin(&mut self, index: Arc<Index>) {
        self.index = Some(index);
        self.cursor = 0;
        let _ = self.requests.send(Request::Moment(0));
    }

    pub fn seek(&mut self, sample: usize) {
        let last = self
            .index
            .as_ref()
            .map_or(0, |i| i.samples.len().saturating_sub(1));
        let sample = sample.min(last);
        if sample != self.cursor {
            self.cursor = sample;
            let _ = self.requests.send(Request::Moment(sample));
        }
    }

    pub fn select(&mut self, process: Option<i64>) {
        if self.process != process {
            self.process = process;
            self.history = None;
            self.filter.clear();
            if let Some(process) = process {
                let _ = self.requests.send(Request::History(process));
            }
        }
    }

    pub fn banner(&self, ui: &mut egui::Ui) -> Option<Banner> {
        let mut clicked = None;
        ui.horizontal(|ui| {
            match &self.index {
                Some(index) => {
                    let info = &index.info;
                    ui.label(egui::RichText::new("Recording").strong());
                    ui.add(
                        egui::Label::new(format!(
                            "· {} · {} · {} · {} samples",
                            info.target.label(),
                            sys::local_time(info.started),
                            clock(info.ended - info.started),
                            count(index.samples.len() as u64),
                        ))
                        .truncate(),
                    )
                    .on_hover_text(format!(
                        "{}\n{} events · made by Redline {}{}",
                        self.path.display(),
                        count(index.events),
                        info.redline_version,
                        if info.command_lines {
                            " · holds command lines"
                        } else {
                            ""
                        }
                    ));
                }
                None => {
                    ui.spinner();
                    ui.label(format!("Opening {}…", self.path.display()));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Close")
                    .on_hover_text("Back to the processes running now")
                    .clicked()
                {
                    clicked = Some(Banner::Close);
                }
                if self.index.is_some() {
                    ui.menu_button("Export", |ui| {
                        if ui.button("As CSV…").clicked() {
                            clicked = Some(Banner::ExportCsv);
                            ui.close();
                        }
                        if ui.button("As JSON Lines…").clicked() {
                            clicked = Some(Banner::ExportJsonl);
                            ui.close();
                        }
                    });
                }
            });
        });
        clicked
    }

    /// CPU over the whole recording with the cursor on it. Click or drag moves the cursor;
    /// with the keyboard on it, ← and → step one sample.
    pub fn timeline(&mut self, ui: &mut egui::Ui) {
        let Some(index) = self.index.clone() else {
            return;
        };
        if index.samples.is_empty() {
            return;
        }
        let size = egui::vec2(ui.available_width(), 58.0);
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
        if std::mem::take(&mut self.focus) || resp.clicked() || resp.drag_started() {
            resp.request_focus();
        }
        let mut to = None;
        if (resp.clicked() || resp.dragged())
            && let Some(pos) = resp.interact_pointer_pos()
        {
            to = Some(nearest(
                &index.samples,
                time_at(rect, &index.samples, pos.x),
            ));
        }
        if resp.has_focus() {
            // Otherwise egui gives the arrow keys to moving the focus elsewhere. ↑ and ↓
            // keep moving the selection in the table.
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    resp.id,
                    egui::EventFilter {
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        ..Default::default()
                    },
                );
            });
            let (back, on) = ui.input(|i| {
                (
                    i.key_pressed(egui::Key::ArrowLeft),
                    i.key_pressed(egui::Key::ArrowRight),
                )
            });
            if back {
                to = Some(self.cursor.saturating_sub(1));
            }
            if on {
                to = Some(self.cursor + 1);
            }
        }
        if let Some(to) = to {
            self.seek(to);
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(
            rect,
            egui::CornerRadius::same(3),
            ui.visuals().faint_bg_color.gamma_multiply(1.5),
        );
        let line = Line {
            points: index
                .series
                .iter()
                .enumerate()
                .filter_map(|(i, v)| Some((i, (*v)?)))
                .collect(),
            color: RED,
        };
        let whole = index.info.target == Target::All;
        let peak = plot(ui, rect, &index.samples, self.cursor, &[line], 5.0, 16.0);
        let font = egui::FontId::proportional(11.0);
        let weak = ui.visuals().weak_text_color();
        painter.text(
            rect.left_top() + egui::vec2(5.0, 3.0),
            egui::Align2::LEFT_TOP,
            if whole {
                format!("CPU of all cores together, up to {peak:.0} %")
            } else {
                format!("CPU of the recorded processes, up to {peak:.0} % of one core")
            },
            font.clone(),
            weak,
        );
        let at = &index.samples[self.cursor.min(index.samples.len() - 1)];
        painter.text(
            rect.right_top() + egui::vec2(-5.0, 3.0),
            egui::Align2::RIGHT_TOP,
            format!(
                "{} of {} · {} · sample {} of {}",
                clock(at.t as i64 - index.info.started),
                clock(index.info.ended - index.info.started),
                sys::local_time(at.t as i64),
                self.cursor + 1,
                index.samples.len()
            ),
            font,
            ui.visuals().text_color(),
        );
        if resp.has_focus() {
            painter.rect_stroke(
                rect,
                egui::CornerRadius::same(3),
                ui.visuals().selection.stroke,
                egui::StrokeKind::Inside,
            );
        }
        resp.on_hover_text("Click or drag to move through the recording. ← and → step one sample.");
    }

    /// The selected process over the whole recording.
    pub fn inspector(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let (Some(index), Some(id)) = (self.index.clone(), self.process) else {
            return;
        };
        let Some(p) = index.processes.get(&id) else {
            return;
        };
        let info = &index.info;
        let mut to = None;
        egui::Panel::right("playback-inspector")
            .resizable(true)
            .default_size(440.0)
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.add(egui::Label::new(egui::RichText::new(&p.name).heading()).truncate());
                ui.horizontal_wrapped(|ui| {
                    ui.weak(format!("PID {}", p.key.0));
                    badge(ui, &p.user, if p.uid == 0 { ORANGE } else { BLUE });
                    badge(ui, "recorded", RED);
                });
                let Some(history) = self.history.as_ref().filter(|h| h.process == id) else {
                    ui.weak("Reading…");
                    return;
                };
                ui.add_space(4.0);
                let since = |t: f64| clock(t as i64 - info.started);
                egui::Grid::new("recorded")
                    .num_columns(2)
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        ui.weak("Started");
                        ui.monospace(match p.key.1 {
                            0 => "unknown".to_string(),
                            start if start < info.started => {
                                format!("{}, before the recording", sys::local_time(start))
                            }
                            start => format!("{}, at {}", sys::local_time(start), since(start as f64)),
                        });
                        ui.end_row();
                        ui.weak("Exited");
                        let exit = history.events.iter().rev().find(|e| e.kind == "exit");
                        ui.monospace(match exit {
                            Some(e) => {
                                format!("{}, at {}", sys::local_time(e.t as i64), since(e.t))
                            }
                            None => "not during the recording".to_string(),
                        });
                        ui.end_row();
                        if let (Some(first), Some(last)) =
                            (history.points.first(), history.points.last())
                            && let (Some(a), Some(b)) =
                                (index.samples.get(first.sample), index.samples.get(last.sample))
                        {
                            ui.weak("Recorded");
                            ui.monospace(format!(
                                "{} to {}, {} samples",
                                since(a.t),
                                since(b.t),
                                count(history.points.len() as u64)
                            ));
                            ui.end_row();
                        }
                    });
                ui.add_space(4.0);

                let now = history
                    .points
                    .binary_search_by_key(&self.cursor, |pt| pt.sample)
                    .ok()
                    .map(|i| &history.points[i].usage);
                let series = |value: fn(&Usage) -> Option<f32>, color: egui::Color32| Line {
                    points: history
                        .points
                        .iter()
                        .filter_map(|pt| Some((pt.sample, value(&pt.usage)?)))
                        .collect(),
                    color,
                };
                let text = |value: Option<String>| value.unwrap_or_else(|| "—".to_string());
                let bytes = |v: Option<f32>| v.map(|v| rate(v as f64));
                let charts = [
                    (
                        "CPU",
                        text(now.and_then(|u| u.cpu).map(|c| format!("{c:.1} %"))),
                        vec![series(|u| u.cpu, RED)],
                        5.0,
                    ),
                    (
                        "Memory",
                        text(now.and_then(|u| u.mem).map(mem_size)),
                        vec![series(|u| u.mem.map(|m| m as f32), BLUE)],
                        1.0,
                    ),
                    (
                        "Disk",
                        text(
                            now.and_then(|u| bytes(u.disk_read).zip(bytes(u.disk_write)))
                                .map(|(r, w)| format!("{r} read, {w} written")),
                        ),
                        vec![
                            series(|u| u.disk_read, GREEN),
                            series(|u| u.disk_write, ORANGE),
                        ],
                        1024.0,
                    ),
                    (
                        "Network",
                        text(
                            now.and_then(|u| bytes(u.net_in).zip(bytes(u.net_out)))
                                .map(|(i, o)| format!("↓ {i}  ↑ {o}")),
                        ),
                        vec![series(|u| u.net_in, BLUE), series(|u| u.net_out, ORANGE)],
                        1024.0,
                    ),
                ];
                for (label, value, lines, floor) in charts {
                    ui.horizontal(|ui| {
                        ui.weak(label);
                        ui.monospace(value);
                    });
                    let size = egui::vec2(ui.available_width(), 34.0);
                    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::hover());
                    ui.painter().rect_filled(
                        rect,
                        egui::CornerRadius::same(3),
                        ui.visuals().faint_bg_color.gamma_multiply(1.5),
                    );
                    let peak = plot(ui, rect, &index.samples, self.cursor, &lines, floor, 2.0);
                    resp.on_hover_text(match label {
                        "CPU" => format!("Over the whole recording, up to {peak:.0} % of one core"),
                        "Memory" => format!("Over the whole recording, up to {}", mem_size(peak as u64)),
                        "Disk" => format!(
                            "Read (green) and written (orange) over the whole recording, up to {}",
                            rate(peak as f64)
                        ),
                        _ => format!(
                            "In (blue) and out (orange) over the whole recording, up to {}",
                            rate(peak as f64)
                        ),
                    });
                }
                ui.add_space(4.0);
                if !p.path.is_empty() {
                    field(ui, "Path", &p.path);
                }
                if !p.args.is_empty() {
                    field(ui, "Command line", &p.args.join(" "));
                }
                if !p.path.is_empty() && ui.button("Copy Path").clicked() {
                    actions.push(Action::Copy(p.path.to_string()));
                }
                ui.separator();

                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "Events {}",
                            count(history.events.len() as u64)
                        ))
                        .strong(),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter)
                            .hint_text("Filter events")
                            .desired_width(200.0),
                    );
                });
                let needle = self.filter.to_lowercase();
                let events: Vec<&recording::EventRow> = history
                    .events
                    .iter()
                    .filter(|e| {
                        needle.is_empty()
                            || e.kind.contains(&needle)
                            || e.detail.to_lowercase().contains(&needle)
                    })
                    .collect();
                if events.is_empty() {
                    ui.weak(if !history.events.is_empty() {
                        "No event matches the filter"
                    } else if matches!(info.target, Target::Process { .. }) {
                        "It did not start or exit during the recording, and opened or closed no file or socket"
                    } else {
                        "It did not start or exit during the recording. Files and sockets are only recorded for a process and its children."
                    });
                    return;
                }
                let here = index.samples.get(self.cursor).map(|s| s.t);
                egui::ScrollArea::vertical().auto_shrink(false).show_rows(
                    ui,
                    ROW_HEIGHT - 4.0,
                    events.len(),
                    |ui, range| {
                        for e in &events[range] {
                            let time = egui::RichText::new(since(e.t)).monospace();
                            let kind = egui::RichText::new(e.kind.replace('_', " ")).color(
                                match e.kind.as_str() {
                                    "start" => GREEN,
                                    "exit" => RED,
                                    k if k.starts_with("socket") => BLUE,
                                    _ => ui.visuals().text_color(),
                                },
                            );
                            let click = egui::Sense::click();
                            let row = ui
                                .horizontal(|ui| {
                                    // The events of the sample under the cursor stand out.
                                    let time = if here == Some(e.t) { time.strong() } else { time.weak() };
                                    ui.add(egui::Label::new(time).sense(click))
                                        .union(ui.add(egui::Label::new(kind).sense(click)))
                                        .union(ui.add(
                                            egui::Label::new(egui::RichText::new(&e.detail).monospace())
                                                .truncate()
                                                .sense(click),
                                        ))
                                })
                                .inner
                                .on_hover_text(format!(
                                    "{}\n{}\nClick to move the cursor here",
                                    sys::local_time(e.t as i64),
                                    e.detail
                                ));
                            if row.clicked() {
                                to = Some(nearest(&index.samples, e.t));
                            }
                        }
                    },
                );
            });
        if let Some(to) = to {
            self.seek(to);
        }
    }
}

/// "1:05", or "1:02:05" from an hour on.
pub(super) fn clock(secs: i64) -> String {
    let s = secs.max(0);
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// The sample closest in time to `t`.
pub(super) fn nearest(samples: &[SampleRow], t: f64) -> usize {
    let after = samples.partition_point(|s| s.t < t);
    if after == 0 {
        return 0;
    }
    if after == samples.len() {
        return samples.len() - 1;
    }
    if samples[after].t - t < t - samples[after - 1].t {
        after
    } else {
        after - 1
    }
}

/// The first and last sample time. A recording of one sample has no width: it is drawn in
/// the middle.
fn span(samples: &[SampleRow]) -> (f64, f64) {
    let first = samples.first().map_or(0.0, |s| s.t);
    let last = samples.last().map_or(0.0, |s| s.t);
    (first, last)
}

fn x_of(rect: egui::Rect, samples: &[SampleRow], sample: usize) -> f32 {
    let (first, last) = span(samples);
    let t = samples.get(sample).map_or(first, |s| s.t);
    if last <= first {
        return rect.center().x;
    }
    rect.left() + ((t - first) / (last - first)) as f32 * rect.width()
}

fn time_at(rect: egui::Rect, samples: &[SampleRow], x: f32) -> f64 {
    let (first, last) = span(samples);
    first + ((x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0) as f64 * (last - first)
}

struct Line {
    /// Sample and value; a sample the process is not in is left out.
    points: Vec<(usize, f32)>,
    color: egui::Color32,
}

/// Draws the lines over the whole recording, scaled to their common peak (at least
/// `floor`) and staying `top` under the upper edge, with the cursor as a vertical line.
/// Returns the peak.
fn plot(
    ui: &egui::Ui,
    rect: egui::Rect,
    samples: &[SampleRow],
    cursor: usize,
    lines: &[Line],
    floor: f32,
    top: f32,
) -> f32 {
    let painter = ui.painter_at(rect);
    let peak = lines
        .iter()
        .flat_map(|l| &l.points)
        .map(|p| p.1)
        .filter(|v| v.is_finite())
        .fold(floor, f32::max);
    let room = (rect.height() - 2.0 - top).max(1.0);
    for line in lines {
        let stroke = egui::Stroke::new(1.5, line.color);
        let mut run: Vec<egui::Pos2> = Vec::new();
        let mut before: Option<usize> = None;
        let flush = |run: &mut Vec<egui::Pos2>| {
            match run.len() {
                0 => {}
                1 => {
                    painter.circle_filled(run[0], 1.5, line.color);
                }
                _ => {
                    painter.add(egui::Shape::line(std::mem::take(run), stroke));
                }
            }
            run.clear();
        };
        for &(sample, value) in &line.points {
            if !value.is_finite() {
                continue;
            }
            // A gap: the process was not in the samples between.
            if before.is_some_and(|b| sample != b + 1) {
                flush(&mut run);
            }
            before = Some(sample);
            let pos = egui::pos2(
                x_of(rect, samples, sample),
                rect.bottom() - 1.0 - (value / peak).clamp(0.0, 1.0) * room,
            );
            match run.last_mut() {
                // More samples than pixels: each pixel keeps its peak.
                Some(last) if pos.x - last.x < 0.5 => last.y = last.y.min(pos.y),
                _ => run.push(pos),
            }
        }
        flush(&mut run);
    }
    if !samples.is_empty() {
        painter.vline(
            x_of(rect, samples, cursor).clamp(rect.left() + 0.5, rect.right() - 0.5),
            rect.y_range(),
            egui::Stroke::new(1.0, ui.visuals().strong_text_color()),
        );
    }
    peak
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(times: &[f64]) -> Vec<SampleRow> {
        times
            .iter()
            .enumerate()
            .map(|(i, &t)| SampleRow {
                id: i as i64 + 1,
                t,
                cpu: None,
                mem_used: 0,
                net: None,
            })
            .collect()
    }

    #[test]
    fn the_cursor_goes_to_the_sample_closest_in_time() {
        let s = samples(&[10.0, 12.0, 14.0, 20.0]);
        assert_eq!(nearest(&s, 0.0), 0);
        assert_eq!(nearest(&s, 10.9), 0);
        assert_eq!(nearest(&s, 11.1), 1);
        assert_eq!(nearest(&s, 14.0), 2);
        assert_eq!(nearest(&s, 18.0), 3);
        assert_eq!(nearest(&s, 99.0), 3);
        assert_eq!(nearest(&samples(&[5.0]), 99.0), 0);
    }

    #[test]
    fn positions_on_the_timeline_are_times() {
        let s = samples(&[100.0, 110.0, 200.0]);
        let rect = egui::Rect::from_min_size(egui::pos2(50.0, 0.0), egui::vec2(400.0, 58.0));
        assert_eq!(x_of(rect, &s, 0), 50.0);
        assert_eq!(x_of(rect, &s, 1), 90.0);
        assert_eq!(x_of(rect, &s, 2), 450.0);
        assert_eq!(nearest(&s, time_at(rect, &s, 90.0)), 1);
        assert_eq!(nearest(&s, time_at(rect, &s, 300.0)), 2);
        // Outside the timeline is its nearest end.
        assert_eq!(time_at(rect, &s, 0.0), 100.0);
        assert_eq!(time_at(rect, &s, 999.0), 200.0);
        let one = samples(&[100.0]);
        assert_eq!(x_of(rect, &one, 0), 250.0);
        assert_eq!(nearest(&one, time_at(rect, &one, 300.0)), 0);
    }

    #[test]
    fn durations() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(65), "1:05");
        assert_eq!(clock(3725), "1:02:05");
        assert_eq!(clock(-3), "0:00");
    }
}
