//! The config line, the "config changed" banner and the minimal Review
//! panel with **Accept** and **Revert**. The logic is in
//! `cq_tray::check`; this only shows it. S13 adds the panel to Settings.

use cq_tray::appdir::AppDir;
use cq_tray::check::{self, Change, Check, LineKind, Stamp};
use eframe::egui;

/// The colour of added lines, as the window shows `running`.
const ADDED: egui::Color32 = egui::Color32::from_rgb(0x2e, 0xa0, 0x43);

/// The state of the watchers config in the window.
pub struct Review {
    /// The app folder, or why it cannot be used.
    dir: Result<AppDir, String>,
    /// The last change check, or why it failed.
    check: Result<Check, String>,
    /// Whether the Review panel is open. Only while a change waits.
    open: bool,
    /// What the last **Accept** or **Revert** did, or why it failed.
    outcome: Option<Result<String, String>>,
    /// The files' size and time at the last check.
    stamp: Option<Stamp>,
}

impl Review {
    /// Check the config in `dir` once, now.
    pub fn new(dir: Result<AppDir, String>) -> Self {
        let mut review = Self {
            dir,
            check: Err(String::new()),
            open: false,
            outcome: None,
            stamp: None,
        };
        review.recheck();
        review
    }

    /// Read `watchers.json` and the accepted copy again. The panel closes
    /// when no change waits any more, and says so if the file changed
    /// while it was open.
    pub fn recheck(&mut self) {
        let shown = match (&self.check, self.open) {
            (Ok(Check::Changed(c)), true) => Some(c.hash.clone()),
            _ => None,
        };
        self.check = match &self.dir {
            Ok(dir) => {
                // The stamp before the read: an edit during the read gives
                // one more check.
                self.stamp = Some(check::stamp(dir));
                check::check(dir)
            }
            Err(e) => Err(e.clone()),
        };
        match &self.check {
            Ok(Check::Changed(c)) => {
                if shown.is_some_and(|h| h != c.hash) {
                    self.outcome = Some(Err(
                        "The file changed again; check the list before you accept.".to_owned(),
                    ));
                }
            }
            _ => self.open = false,
        }
    }

    /// Check again if `watchers.json` or the accepted copy changed size or
    /// time since the last check. Cheap enough for each scan refresh.
    pub fn tick(&mut self) {
        if let Ok(dir) = &self.dir
            && self.stamp.as_ref() != Some(&check::stamp(dir))
        {
            self.recheck();
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// One line about the config, or the banner when a change waits.
    pub fn banner(&mut self, ui: &mut egui::Ui) {
        let path = match &self.dir {
            Ok(dir) => dir.watchers().display().to_string(),
            Err(_) => String::new(),
        };
        match &self.check {
            Err(e) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            Ok(Check::NoConfig) => {
                ui.label(format!("No watchers config yet: {path}"));
            }
            Ok(Check::Accepted(c)) => {
                ui.label(match c.watchers.len() {
                    1 => format!("Config: 1 watcher in {path}, accepted"),
                    n => format!("Config: {n} watchers in {path}, accepted"),
                });
            }
            Ok(Check::Changed(change)) => {
                let text = if change.first_run {
                    "A new watchers config waits. Nothing starts until you accept it once."
                } else {
                    "The watchers config changed. Nothing from the change starts until you accept it."
                };
                let mut review = false;
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(ui.visuals().warn_fg_color, text);
                        if !self.open {
                            review = ui.button("Review").clicked();
                        }
                    });
                });
                if review {
                    // The file may have changed since the last check.
                    self.recheck();
                    self.open = matches!(self.check, Ok(Check::Changed(_)));
                    self.outcome = None;
                }
            }
        }
        match &self.outcome {
            Some(Ok(text)) => {
                ui.label(text);
            }
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            None => {}
        }
    }

    /// The Review panel: what changed, with **Accept**, **Revert** and
    /// **Close**. Shown in place of the list while open.
    pub fn panel(&mut self, ui: &mut egui::Ui) {
        let (Ok(dir), Ok(Check::Changed(change))) = (&self.dir, &self.check) else {
            self.open = false;
            return;
        };
        ui.heading("Review config change");
        ui.label(format!("File: {}", dir.watchers().display()));
        if let Some(e) = &change.error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("This file cannot be accepted: {e}"),
            );
        }
        egui::ScrollArea::vertical()
            .max_height(ui.available_height() - 40.0)
            .show(ui, |ui| {
                for line in &change.lines {
                    // A sign as well as a colour, so the meaning never
                    // rests on colour alone.
                    let (sign, colour) = match line.kind {
                        LineKind::Added => ("+", ADDED),
                        LineKind::Removed => ("-", ui.visuals().error_fg_color),
                        LineKind::Changed => ("~", ui.visuals().warn_fg_color),
                        LineKind::Note => (" ", ui.visuals().text_color()),
                    };
                    ui.colored_label(colour, format!("{sign} {}", line.text));
                }
            });
        let mut action = None;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(change.can_accept(), egui::Button::new("Accept"))
                .on_hover_text("Make this file the accepted config.")
                .clicked()
            {
                action = Some(Action::Accept(change.clone()));
            }
            if ui
                .add_enabled(change.can_revert(), egui::Button::new("Revert"))
                .on_hover_text(
                    "Save this file as watchers.rejected-TIME.json, then put the accepted config back.",
                )
                .clicked()
            {
                action = Some(Action::Revert);
            }
            if ui.button("Close").clicked() {
                action = Some(Action::Close);
            }
        });
        let dir = dir.clone();
        match action {
            Some(Action::Accept(change)) => {
                self.outcome = Some(check::accept(&dir, &change).map(|_| "Accepted.".to_owned()));
                self.recheck();
            }
            Some(Action::Revert) => {
                self.outcome = Some(check::revert(&dir).map(|saved| match saved {
                    Some(path) => format!("Reverted. The edited file is in {}.", path.display()),
                    None => "Reverted.".to_owned(),
                }));
                self.recheck();
            }
            Some(Action::Close) => self.open = false,
            None => {}
        }
    }
}

/// A button the owner pressed in the panel.
enum Action {
    /// Accept the change as it was shown.
    Accept(Change),
    Revert,
    Close,
}
