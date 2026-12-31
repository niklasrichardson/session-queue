//! The detail panel (wireframe 3): a right-hand panel in the main window
//! for the selected row. Its fields, the command line, the buttons (or
//! what to do for a row the app does not run), the last output and the
//! recent exits. The rules are in `cq_tray::detail`; this only draws them.

use std::time::Instant;

use cq::theme::Role;
use cq_tray::detail;
use cq_tray::list;
use cq_tray::model::{Owner, Row, State};
use cq_tray::owned::Owned;
use eframe::egui::{self, RichText};

use super::list::{self as view, Look, Press};

/// What the owner did in the panel.
pub enum Act {
    Press(Press),
    OpenLogFolder,
    Close,
}

/// What the panel shows besides the row.
pub struct Detail<'a> {
    pub row: &'a Row,
    /// The row's state now (`list::state_now`).
    pub state: State,
    pub owned: &'a Owned,
    /// The **Take over** confirm is open.
    pub confirming: bool,
    /// The kept `cq` lines, oldest first, and whether they are from the
    /// run before.
    pub output: (Vec<String>, bool),
    /// The app has a state folder, with the log, to open.
    pub log_folder: bool,
    /// When the rows were last read, if the reader has stopped since:
    /// the panel is dimmed and says so.
    pub old: Option<&'a str>,
}

/// Draw the panel's contents; the owner's act, if any.
pub fn panel(ui: &mut egui::Ui, look: &Look, d: &Detail, now: Instant) -> Option<Act> {
    let mut act = None;
    let row = d.row;
    let watcher = match row.owner {
        Owner::App => d.owned.watcher(&row.name),
        _ => None,
    };
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.heading(&row.name);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Close").clicked() {
                act = Some(Act::Close);
            }
        });
    });
    ui.separator();
    if let Some(at) = d.old {
        ui.label(look.text(
            format!("Last read {at}; this may be out of date."),
            Role::Warn,
        ));
        ui.multiply_opacity(0.5);
    }
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Grid::new("detail-fields")
                .num_columns(2)
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    for (label, text) in detail::fields(row, d.state, watcher, now) {
                        ui.label(look.text(label, Role::Dim));
                        let value = match label {
                            "State" => look.text(text, list::role(d.state)),
                            "cq version" if row.outdated => look.text(text, Role::Warn),
                            "Thread" | "Conversation" | "Working folder" => {
                                RichText::new(text).monospace()
                            }
                            _ => RichText::new(text),
                        };
                        ui.add(egui::Label::new(value).wrap());
                        ui.end_row();
                    }
                });
            if let Some(e) = d.owned.start_error(&row.name) {
                ui.label(look.text(format!("Could not start: {e}"), Role::Bad));
            }
            ui.add_space(6.0);
            match (watcher, d.owned.cq()) {
                (Some(w), Some(cq)) => {
                    let command = detail::command_line(cq, w);
                    ui.label(look.text("Command (read-only)", Role::Dim));
                    ui.add(
                        egui::TextEdit::multiline(&mut command.as_str())
                            .code_editor()
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Copy").clicked() {
                            ui.ctx().copy_text(command);
                        }
                        ui.label(look.text("Quoted for PowerShell 7.3 or later.", Role::Dim));
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        let on = list::row_buttons(d.owned.buttons(&row.name), d.confirming);
                        if let Some(p) = view::buttons(ui, on) {
                            act = Some(Act::Press(p));
                        }
                        if ui
                            .add_enabled(d.log_folder, egui::Button::new("Open log folder"))
                            .on_hover_text("cq-tray.log holds the kept cq lines of each watcher.")
                            .clicked()
                        {
                            act = Some(Act::OpenLogFolder);
                        }
                    });
                }
                _ => {
                    if let Some(text) = detail::not_owned(row, d.state) {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(text);
                            if row.owner == Owner::Session
                                && let Some(folder) = &row.folder
                                && ui.button("Copy folder").clicked()
                            {
                                ui.ctx().copy_text(folder.clone());
                            }
                        });
                    }
                }
            }

            ui.add_space(8.0);
            ui.label(RichText::new("Last output").strong());
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let (lines, before) = &d.output;
                if watcher.is_none() {
                    ui.label(look.text(
                        "The app keeps output only for the watchers it runs.",
                        Role::Dim,
                    ));
                } else if lines.is_empty() {
                    ui.label(look.text("No cq lines kept yet in this run.", Role::Dim));
                } else {
                    if *before {
                        ui.label(look.text("From the run before:", Role::Dim));
                    }
                    for l in lines {
                        ui.add(egui::Label::new(RichText::new(l).monospace()).wrap());
                    }
                }
            });

            ui.add_space(8.0);
            ui.label(RichText::new("Recent exits (watch-exits.log)").strong());
            let rows = detail::exits(
                &row.exits,
                &d.owned.seen(&row.name),
                cq::timefmt::now(),
                d.old.is_some(),
            );
            if rows.is_empty() {
                ui.label(look.text("No exits logged for this name.", Role::Dim));
                return;
            }
            egui::Grid::new("detail-exits")
                .striped(true)
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    for title in ["Time (UTC)", "PID", "Exit", "Reason", "App action"] {
                        ui.label(RichText::new(title).strong());
                    }
                    ui.end_row();
                    for r in rows {
                        ui.label(RichText::new(r.time).monospace());
                        ui.label(r.pid);
                        if r.failed {
                            ui.label(look.text(r.exit, Role::Bad));
                        } else {
                            ui.label(r.exit);
                        }
                        ui.add(egui::Label::new(r.reason).wrap());
                        ui.label(r.action);
                        ui.end_row();
                    }
                });
        });
    act
}
