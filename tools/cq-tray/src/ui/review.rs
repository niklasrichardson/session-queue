//! The config line, the "config changed" banner and the minimal Review
//! panel with **Accept** and **Revert**. The logic is in
//! `cq_tray::check`; this only shows it. S13 adds the panel to Settings.

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;

use cq_tray::appdir::AppDir;
use cq_tray::check::{self, Change, Check, LineKind, Stamp};
use cq_tray::config::Config;
use eframe::egui;

/// The colour of added lines, as the window shows `running`.
const ADDED: egui::Color32 = egui::Color32::from_rgb(0x2e, 0xa0, 0x43);

/// Wakes the window after each check.
pub type WakeFn = std::sync::Arc<dyn Fn() + Send + Sync>;

/// One check of the config, numbered by the ask it answers.
type Checked = (u64, Result<Check, String>);

/// An ask for a check: its number, and whether to check even if the files'
/// stamp is the same.
type CheckAsk = (u64, bool);

/// The state of the watchers config in the window.
pub struct Review {
    /// The app folder, or why it cannot be used.
    dir: Result<AppDir, String>,
    /// The last change check, or why it failed; `None` until the first
    /// one comes back.
    check: Option<Result<Check, String>>,
    /// Whether the Review panel is open. Only while a change waits.
    open: bool,
    /// What the last **Accept** or **Revert** did, or why it failed.
    outcome: Option<Result<String, String>>,
    /// Asks the loader thread for a check.
    asks: Option<Sender<CheckAsk>>,
    checks: Option<Receiver<Checked>>,
    /// The number of the last ask.
    asked: u64,
    /// Checks that answer an ask before this one are dropped: they may
    /// predate an **Accept**.
    want: u64,
    /// The config that the last **Accept** made the accepted copy, until
    /// the app takes it.
    accepted: Option<Option<Config>>,
}

impl Review {
    /// Start the loader thread for `dir`, and ask for the first check. The
    /// config is read on that thread, so a slow or missing drive never
    /// blocks the window. `wake` wakes the window when a check is ready.
    pub fn new(dir: Result<AppDir, String>, wake: WakeFn) -> Self {
        let mut review = Self {
            dir,
            check: None,
            open: false,
            outcome: None,
            asks: None,
            checks: None,
            asked: 0,
            want: 0,
            accepted: None,
        };
        match &review.dir {
            Ok(dir) => match Loader::spawn(dir.clone(), wake) {
                Ok((asks, checks)) => {
                    review.asks = Some(asks);
                    review.checks = Some(checks);
                    review.want = review.ask(true);
                }
                Err(e) => review.check = Some(Err(format!("Cannot start the config reader: {e}"))),
            },
            Err(e) => review.check = Some(Err(e.clone())),
        }
        review
    }

    /// Ask the loader for a check; `force` checks even if the files' size
    /// and time are the same. Returns the ask's number.
    fn ask(&mut self, force: bool) -> u64 {
        self.asked += 1;
        if let Some(asks) = &self.asks {
            let _ = asks.send((self.asked, force));
        }
        self.asked
    }

    /// Read `watchers.json` and the accepted copy again.
    pub fn recheck(&mut self) {
        self.ask(true);
    }

    /// Check again if `watchers.json` or the accepted copy changed size or
    /// time since the last check. Cheap enough for each scan refresh.
    pub fn tick(&mut self) {
        self.ask(false);
    }

    /// Take the checks that came back. True if the check changed: the app
    /// then passes `check()` on. The panel closes when no change waits any
    /// more, and says so if the file changed while it was open.
    pub fn poll(&mut self) -> bool {
        let Some(checks) = &self.checks else {
            return false;
        };
        let mut latest = None;
        loop {
            match checks.try_recv() {
                Ok((n, check)) if n >= self.want => latest = Some(check),
                Ok(_) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // Nothing starts without a check, so say why.
                    self.checks = None;
                    latest = Some(Err("The config reader stopped.".to_owned()));
                    break;
                }
            }
        }
        let Some(check) = latest else {
            return false;
        };
        if self.check.as_ref() == Some(&check) {
            return false;
        }
        let shown = match (&self.check, self.open) {
            (Some(Ok(Check::Changed(c))), true) => Some(c.hash.clone()),
            _ => None,
        };
        self.check = Some(check);
        match &self.check {
            Some(Ok(Check::Changed(c))) => {
                if shown.is_some_and(|h| h != c.hash) {
                    self.outcome = Some(Err(
                        "The file changed again; check the list before you accept.".to_owned(),
                    ));
                }
            }
            _ => self.open = false,
        }
        true
    }

    /// The last check, if it came back and did not fail.
    pub fn check(&self) -> Option<&Check> {
        match &self.check {
            Some(Ok(check)) => Some(check),
            _ => None,
        }
    }

    /// The config that the last **Accept** made the accepted copy (`None`
    /// inside: the file was gone), once.
    pub fn take_accepted(&mut self) -> Option<Option<Config>> {
        self.accepted.take()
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
            None => {
                ui.label("Reading the watchers config...");
            }
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            Some(Ok(Check::NoConfig)) => {
                ui.label(format!("No watchers config yet: {path}"));
            }
            Some(Ok(Check::Accepted(c))) => {
                ui.label(match c.watchers.len() {
                    1 => format!("Config: 1 watcher in {path}, accepted"),
                    n => format!("Config: {n} watchers in {path}, accepted"),
                });
            }
            Some(Ok(Check::Changed(change))) => {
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
                    // The file may have changed since the last check: the
                    // panel says so when the new check comes back.
                    self.open = true;
                    self.outcome = None;
                    self.recheck();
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
        let (Ok(dir), Some(Ok(Check::Changed(change)))) = (&self.dir, &self.check) else {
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
            // Accept and Revert write small files in the app folder on
            // the window's thread: the owner pressed a button and waits
            // for the result.
            Some(Action::Accept(change)) => {
                self.outcome = Some(match check::accept(&dir, &change) {
                    Ok(config) => {
                        self.check = Some(Ok(match &config {
                            Some(c) => Check::Accepted(c.clone()),
                            None => Check::NoConfig,
                        }));
                        self.open = false;
                        self.accepted = Some(config);
                        Ok("Accepted.".to_owned())
                    }
                    Err(e) => Err(e),
                });
                // A check asked before the Accept may still come back: it
                // would show the change again, so it is dropped.
                self.want = self.ask(true);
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

/// The thread that reads the config.
struct Loader;

impl Loader {
    /// Each ask `(n, force)` checks the config in `dir`, if `force` or the
    /// files' stamp changed since the last check, and sends `(n, check)`
    /// back. Asks that come in during a check are folded into one. The
    /// thread ends when the window drops its `Sender`.
    fn spawn(dir: AppDir, wake: WakeFn) -> std::io::Result<(Sender<CheckAsk>, Receiver<Checked>)> {
        let (ask_tx, ask_rx) = mpsc::channel::<CheckAsk>();
        let (check_tx, check_rx) = mpsc::channel();
        thread::Builder::new()
            .name("cq-tray-config".to_owned())
            .spawn(move || {
                let mut last: Option<Stamp> = None;
                while let Ok((mut n, mut force)) = ask_rx.recv() {
                    while let Ok((m, f)) = ask_rx.try_recv() {
                        n = m;
                        force |= f;
                    }
                    // The stamp before the read: an edit during the read
                    // gives one more check.
                    let stamp = check::stamp(&dir);
                    if !force && last.as_ref() == Some(&stamp) {
                        continue;
                    }
                    let checked = check::check(&dir);
                    // After a failure, or a `watchers.json` that cannot be
                    // read, check again at each ask: the cause (a file
                    // locked by an editor, a `bin` put back) may pass
                    // without a change to either file.
                    let failed = match &checked {
                        Ok(Check::Changed(c)) => c.hash.is_none() && c.error.is_some(),
                        Ok(_) => false,
                        Err(_) => true,
                    };
                    last = (!failed).then_some(stamp);
                    if check_tx.send((n, checked)).is_err() {
                        return;
                    }
                    wake();
                }
            })?;
        Ok((ask_tx, check_rx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;

    #[test]
    fn a_failed_check_is_tried_again_at_the_next_ask() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        fs::create_dir(&app).unwrap();
        let app = AppDir::resolve(Some(app.into_os_string()), None, None).unwrap();
        // An accepted copy that cannot be read: the check fails.
        fs::create_dir(app.accepted()).unwrap();
        let (asks, checks) = Loader::spawn(app.clone(), std::sync::Arc::new(|| {})).unwrap();
        let wait = Duration::from_secs(5);
        asks.send((1, false)).unwrap();
        let (n, result) = checks.recv_timeout(wait).unwrap();
        assert!(n == 1 && result.is_err(), "{result:?}");
        // No file changed, but the failure is checked again.
        asks.send((2, false)).unwrap();
        let (n, result) = checks.recv_timeout(wait).unwrap();
        assert!(n == 2 && result.is_err(), "{result:?}");
        // Once it passes, an ask with the same stamp is skipped.
        fs::remove_dir(app.accepted()).unwrap();
        asks.send((3, false)).unwrap();
        let (n, result) = checks.recv_timeout(wait).unwrap();
        assert_eq!((n, result), (3, Ok(Check::NoConfig)));
        asks.send((4, false)).unwrap();
        assert!(checks.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn an_unreadable_watchers_file_is_checked_again_at_the_next_ask() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        fs::create_dir(&app).unwrap();
        let app = AppDir::resolve(Some(app.into_os_string()), None, None).unwrap();
        // A folder in its place: a change that cannot be accepted.
        fs::create_dir(app.watchers()).unwrap();
        let (asks, checks) = Loader::spawn(app.clone(), std::sync::Arc::new(|| {})).unwrap();
        let wait = Duration::from_secs(5);
        let unreadable = |result: &Result<Check, String>| matches!(result, Ok(Check::Changed(c)) if c.hash.is_none() && c.error.is_some());
        for n in 1..=2 {
            asks.send((n, false)).unwrap();
            let (m, result) = checks.recv_timeout(wait).unwrap();
            assert!(m == n && unreadable(&result), "{result:?}");
        }
    }
}
