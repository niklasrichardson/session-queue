//! The config line, the config error and "config changed" banners, and
//! the minimal Review panel with **Accept** and **Revert**. The logic is in
//! `cq_tray::check`; this only shows it. Settings opens the panel too.
//! **Import** (from Settings and the "no config" state) is here as well:
//! it writes `watchers.json`, which this check then shows.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;

use cq::theme::Role;
use cq_tray::appdir::AppDir;
use cq_tray::check::{self, Change, Check, LineKind, Stamp};
use cq_tray::config::Config;
use cq_tray::import::{self, Outcome};
use cq_tray::list;
use eframe::egui;

use super::list::Look;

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
    /// `start-watchers.ps1`'s config in the queue root, for **Import**;
    /// `None` without a queue root.
    import_from: Option<PathBuf>,
    /// **Import** found a `watchers.json` and waits for the owner to
    /// confirm that it may replace it.
    import_confirm: bool,
    /// What the last **Import** did, or why it failed: the fields to fill
    /// in, the kept file and the notes. Kept apart from `outcome`, so
    /// **Review** and a new check do not clear it; it goes at **Accept**,
    /// **Revert**, the next import, or a check with no change waiting.
    import_report: Option<Result<ImportReport, String>>,
}

impl Review {
    /// Start the loader thread for `dir`, and ask for the first check. The
    /// config is read on that thread, so a slow or missing drive never
    /// blocks the window. `wake` wakes the window when a check is ready.
    /// `import_from` is the script's config that **Import** reads.
    pub fn new(dir: Result<AppDir, String>, import_from: Option<PathBuf>, wake: WakeFn) -> Self {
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
            import_from,
            import_confirm: false,
            import_report: None,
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
        // With no change waiting, the report has nothing left to act on.
        if matches!(self.check, Some(Ok(Check::Accepted(_) | Check::NoConfig))) {
            self.import_report = None;
        }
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

    /// Close the Review panel. The change still waits: its banner, with
    /// **Review**, stays.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// The app folder, if it can be used.
    pub fn dir(&self) -> Option<&AppDir> {
        self.dir.as_ref().ok()
    }

    /// A change waits for **Accept** or **Revert**, so **Review** has
    /// something to show.
    pub fn change_waits(&self) -> bool {
        matches!(self.check, Some(Ok(Check::Changed(_))))
    }

    /// The config is accepted, and no change waits.
    pub fn is_accepted(&self) -> bool {
        matches!(self.check, Some(Ok(Check::Accepted(_))))
    }

    /// The app folder has no `watchers.json` and no accepted copy.
    pub fn no_config(&self) -> bool {
        matches!(self.check, Some(Ok(Check::NoConfig)))
    }

    /// One line about the config, for the header: where it is and whether
    /// it is accepted. Empty when a banner says more.
    pub fn config_line(&self) -> String {
        let path = match &self.dir {
            Ok(dir) => dir.watchers().display().to_string(),
            Err(_) => return String::new(),
        };
        match &self.check {
            None => "Reading the watchers config…".to_owned(),
            Some(Ok(Check::NoConfig)) => format!("Config: none yet ({path})"),
            Some(Ok(Check::Accepted(c))) => match c.watchers.len() {
                1 => format!("Config: 1 watcher in {path}, accepted"),
                n => format!("Config: {n} watchers in {path}, accepted"),
            },
            Some(Ok(Check::Changed(_))) => format!("Config: {path}"),
            Some(Err(_)) => String::new(),
        }
    }

    /// The config error banner, with its first line: the check failed, or
    /// `watchers.json` fails the config check (with **Review**, which shows
    /// the error and offers **Revert**).
    pub fn error_banner(&mut self, ui: &mut egui::Ui, look: &Look) {
        let (text, review) = match &self.check {
            Some(Err(e)) => (format!("Config error: {}", list::first_line(e)), false),
            Some(Ok(Check::Changed(c))) => match &c.error {
                Some(e) => (format!("Config error: {}", list::first_line(e)), !self.open),
                None => return,
            },
            _ => return,
        };
        if super::list::banner(ui, look, Role::Bad, &text, review.then_some("Review")) {
            self.open_review();
        }
    }

    /// The banner when a change waits that can be accepted, with
    /// **Review**; then what the last **Accept** or **Revert** did.
    pub fn change_banner(&mut self, ui: &mut egui::Ui, look: &Look) {
        if let Some(Ok(Check::Changed(change))) = &self.check
            && change.error.is_none()
        {
            let text = if change.first_run {
                "A new watchers config waits. Nothing starts until you accept it once."
            } else {
                "The watchers config changed. Nothing from the change starts until you accept it."
            };
            let button = (!self.open).then_some("Review");
            if super::list::banner(ui, look, Role::Warn, text, button) {
                self.open_review();
            }
        }
        match &self.outcome {
            Some(Ok(text)) => {
                ui.label(text);
            }
            Some(Err(e)) => {
                ui.label(look.text(e, Role::Bad));
            }
            None => {}
        }
        // The Review panel shows the import report itself.
        if !self.open {
            self.import_report(ui, look);
        }
    }

    /// The import report's text, if there is one. "Until then ..." shows
    /// only while the file still fails the config check.
    fn report_text(&self) -> Option<Result<String, String>> {
        let failing = matches!(&self.check, Some(Ok(Check::Changed(c))) if c.error.is_some());
        self.import_report.as_ref().map(|r| match r {
            Ok(r) => Ok(r.text(failing)),
            Err(e) => Err(e.clone()),
        })
    }

    /// What the last **Import** did, if there is a report.
    fn import_report(&self, ui: &mut egui::Ui, look: &Look) {
        match self.report_text() {
            Some(Ok(text)) => {
                ui.label(text);
            }
            Some(Err(e)) => {
                ui.label(look.text(e, Role::Bad));
            }
            None => {}
        }
    }

    /// **Import** can run: there is an app folder and a queue root.
    pub fn can_import(&self) -> bool {
        self.dir.is_ok() && self.import_from.is_some()
    }

    /// The script's config that **Import** reads.
    pub fn import_from(&self) -> Option<&Path> {
        self.import_from.as_deref()
    }

    /// **Import**: write the script's config as `watchers.json`. If that
    /// file is there, ask first, unless `replace` (the owner confirmed).
    /// Small files, read and written on the window's thread: the owner
    /// pressed a button and waits for the result.
    pub fn import(&mut self, replace: bool) {
        let (Ok(dir), Some(from)) = (&self.dir, &self.import_from) else {
            return;
        };
        self.import_confirm = false;
        let stamp = cq::timefmt::id_stamp(cq::timefmt::now());
        self.import_report = Some(match import::import(from, dir, replace, &stamp) {
            Ok(Outcome::Exists) => {
                self.import_confirm = true;
                return;
            }
            Ok(Outcome::Written { imported, kept }) => {
                // A new file: an open panel would show the old change, and
                // the next check would call it "changed again". Close it;
                // the banner's **Review** shows the imported file.
                self.open = false;
                self.outcome = None;
                Ok(imported_text(from, &imported, kept.as_deref()))
            }
            Err(e) => Err(format!("Import failed: {e}")),
        });
        self.recheck();
    }

    /// The question while **Import** waits for a confirm, with **Replace**
    /// and **Cancel**.
    pub fn import_question(&mut self, ui: &mut egui::Ui, look: &Look) {
        if !self.import_confirm {
            return;
        }
        let mut answer = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(look.text(
                    "Replace the current watchers.json with the imported one? \
                     The current file is kept as watchers.before-import-TIME.json.",
                    Role::Warn,
                ));
                if ui.button("Replace").clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
            });
        });
        match answer {
            Some(true) => self.import(true),
            Some(false) => self.import_confirm = false,
            None => {}
        }
    }

    /// Open the Review panel, as its banner's **Review** does.
    pub fn open_review(&mut self) {
        // The file may have changed since the last check: the panel says
        // so when the new check comes back.
        self.open = true;
        self.outcome = None;
        // A pending **Import** confirm would replace the file under the
        // panel: drop it. The import report stays, unless the import
        // failed: the panel is about the file, not the failure.
        self.import_confirm = false;
        if matches!(self.import_report, Some(Err(_))) {
            self.import_report = None;
        }
        self.recheck();
    }

    /// The Review panel: what changed, with **Accept**, **Revert** and
    /// **Close**. Shown in place of the list while open.
    pub fn panel(&mut self, ui: &mut egui::Ui, look: &Look) {
        let (Ok(dir), Some(Ok(Check::Changed(change)))) = (&self.dir, &self.check) else {
            self.open = false;
            return;
        };
        ui.heading("Review config change");
        ui.label(format!("File: {}", dir.watchers().display()));
        if let Some(e) = &change.error {
            ui.label(look.text(format!("This file cannot be accepted: {e}"), Role::Bad));
        }
        self.import_report(ui, look);
        egui::ScrollArea::vertical()
            .max_height(ui.available_height() - 40.0)
            .show(ui, |ui| {
                for line in &change.lines {
                    // A sign as well as a colour, so the meaning never
                    // rests on colour alone.
                    let (sign, role) = match line.kind {
                        LineKind::Added => ("+", Role::Ok),
                        LineKind::Removed => ("-", Role::Bad),
                        LineKind::Changed => ("~", Role::Warn),
                        LineKind::Note => (" ", Role::Text),
                    };
                    ui.label(look.text(format!("{sign} {}", line.text), role));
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
                        self.import_report = None;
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
                if matches!(self.outcome, Some(Ok(_))) {
                    self.import_report = None;
                }
                self.recheck();
            }
            Some(Action::Close) => self.open = false,
            None => {}
        }
    }
}

/// The most fields to fill in, and notes, that the import report lists.
const REPORT_MAX: usize = 8;

/// The first `REPORT_MAX` of `items`, joined by `sep`, with "and N more"
/// after them.
fn capped(items: &[String], sep: &str) -> String {
    let mut text = items[..items.len().min(REPORT_MAX)].join(sep);
    if items.len() > REPORT_MAX {
        text.push_str(&format!("{sep}and {} more", items.len() - REPORT_MAX));
    }
    text
}

/// What **Import** did, for the window.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ImportReport {
    /// What it wrote, the kept file, and the fields to fill in.
    head: String,
    /// There are fields to fill in.
    fill: bool,
    /// The notes, each on its own line after a newline; or empty.
    notes: String,
}

impl ImportReport {
    /// The report; `failing`: the file still fails the config check.
    fn text(&self, failing: bool) -> String {
        let until = if self.fill && failing {
            " Until then the config check fails, so it cannot be accepted and nothing starts."
        } else {
            ""
        };
        format!("{}{until}{}", self.head, self.notes)
    }
}

/// What **Import** did: what it wrote, what the owner must fill in, and
/// its notes.
fn imported_text(from: &Path, imported: &import::Imported, kept: Option<&Path>) -> ImportReport {
    let mut text = match imported.watchers {
        1 => format!("Imported 1 watcher from {}.", from.display()),
        n => format!("Imported {n} watchers from {}.", from.display()),
    };
    if let Some(kept) = kept {
        text.push_str(&format!(" The old watchers.json is in {}.", kept.display()));
    }
    if imported.to_fill.is_empty() {
        text.push_str(" Review it, then accept it: nothing starts before that.");
    } else {
        text.push_str(&format!(
            " Fill in these empty fields in watchers.json: {}.",
            capped(&imported.to_fill, ", ")
        ));
    }
    let notes = if imported.notes.is_empty() {
        String::new()
    } else {
        format!("\nNote: {}", capped(&imported.notes, "\nNote: "))
    };
    ImportReport {
        head: text,
        fill: !imported.to_fill.is_empty(),
        notes,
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
    fn close_keeps_the_waiting_change() {
        let change = Change {
            hash: Some("abc".to_owned()),
            first_run: false,
            accepted: None,
            current: None,
            error: None,
            lines: Vec::new(),
        };
        let mut review = Review {
            dir: Err("no app folder in this test".to_owned()),
            check: Some(Ok(Check::Changed(change.clone()))),
            open: false,
            outcome: None,
            asks: None,
            checks: None,
            asked: 0,
            want: 0,
            accepted: None,
            import_from: None,
            import_confirm: false,
            import_report: None,
        };
        review.open_review();
        assert!(review.is_open());
        review.outcome = Some(Err("The file changed again.".to_owned()));
        review.close();
        assert!(!review.is_open());
        // The change still waits, so its banner (with **Review**) shows.
        assert_eq!(review.check(), Some(&Check::Changed(change)));
        assert_eq!(
            review.outcome,
            Some(Err("The file changed again.".to_owned()))
        );
        review.open_review();
        assert!(review.is_open(), "Review opens it again");
    }

    /// A Review on a temporary app folder, with no loader thread.
    fn review_at(app: AppDir, import_from: PathBuf) -> Review {
        Review {
            dir: Ok(app),
            check: None,
            open: false,
            outcome: None,
            asks: None,
            checks: None,
            asked: 0,
            want: 0,
            accepted: None,
            import_from: Some(import_from),
            import_confirm: false,
            import_report: None,
        }
    }

    #[test]
    fn import_asks_before_it_replaces_watchers_json() {
        let dir = tempfile::tempdir().unwrap();
        let app = AppDir::at(dir.path().join("app"));
        let from = dir.path().join("watchers.json");
        fs::write(&from, r#"{"cq": "cq", "watchers": []}"#).unwrap();
        let mut review = review_at(app.clone(), from);
        assert!(review.can_import());

        review.import(false);
        assert!(!review.import_confirm);
        let Some(Ok(text)) = &review.report_text() else {
            panic!("{:?}", review.import_report);
        };
        assert!(text.starts_with("Imported 0 watchers from "), "{text}");
        assert!(
            text.contains("Fill in these empty fields in watchers.json: cq."),
            "{text}"
        );
        assert!(text.contains("\nNote: cq: left empty;"), "{text}");
        let first = fs::read(app.watchers()).unwrap();

        // A second Import finds the file and asks; nothing is written.
        fs::write(app.watchers(), "edited").unwrap();
        review.import(false);
        assert!(review.import_confirm);
        assert_eq!(fs::read(app.watchers()).unwrap(), b"edited");

        // The owner confirms: the edited file is kept.
        review.import(true);
        assert!(!review.import_confirm);
        assert_eq!(fs::read(app.watchers()).unwrap(), first);
        let Some(Ok(text)) = &review.report_text() else {
            panic!("{:?}", review.import_report);
        };
        assert!(text.contains("The old watchers.json is in "), "{text}");
    }

    #[test]
    fn a_failed_import_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let app = AppDir::at(dir.path().join("app"));
        let mut review = review_at(app.clone(), dir.path().join("missing.json"));
        review.import(false);
        let Some(Err(e)) = &review.import_report else {
            panic!("{:?}", review.import_report);
        };
        assert!(
            e.starts_with("Import failed: no watchers.json to import: "),
            "{e}"
        );
        assert!(!app.watchers().exists());
    }

    fn change(hash: &str) -> Check {
        Check::Changed(Change {
            hash: Some(hash.to_owned()),
            first_run: true,
            accepted: None,
            current: None,
            error: None,
            lines: Vec::new(),
        })
    }

    #[test]
    fn review_keeps_the_import_report_and_drops_a_pending_confirm() {
        let dir = tempfile::tempdir().unwrap();
        let app = AppDir::at(dir.path().join("app"));
        let from = dir.path().join("watchers.json");
        fs::write(&from, r#"{"cq": "cq", "watchers": []}"#).unwrap();
        let mut review = review_at(app.clone(), from);
        review.import(false);
        let report = review.import_report.clone();
        assert!(matches!(report, Some(Ok(_))));
        review.check = Some(Ok(change("abc")));
        review.open_review();
        assert!(review.is_open());
        assert_eq!(review.import_report, report, "Review keeps the report");

        // An Import while the panel is open asks; Review drops the ask.
        review.import(false);
        assert!(review.import_confirm);
        review.open_review();
        assert!(!review.import_confirm);
        assert_eq!(review.import_report, report);
    }

    #[test]
    fn replace_with_the_panel_open_closes_it_and_a_new_check_keeps_the_report() {
        let dir = tempfile::tempdir().unwrap();
        let app = AppDir::at(dir.path().join("app"));
        let from = dir.path().join("watchers.json");
        fs::write(&from, r#"{"cq": "cq", "watchers": []}"#).unwrap();
        fs::create_dir_all(app.config_dir()).unwrap();
        fs::write(app.watchers(), "edited").unwrap();
        let (tx, rx) = mpsc::channel();
        let mut review = review_at(app.clone(), from);
        review.checks = Some(rx);
        review.check = Some(Ok(change("abc")));
        review.open_review();
        review.import(false);
        assert!(review.import_confirm);
        // The owner presses Replace (the confirm is drawn above the panel).
        review.import(true);
        assert!(!review.is_open(), "the panel closes on a new file");
        // The check of the new file comes back with another hash.
        tx.send((review.asked, Ok(change("def")))).unwrap();
        assert!(review.poll());
        assert_eq!(review.outcome, None, "no \"changed again\" message");
        let Some(Ok(text)) = &review.report_text() else {
            panic!("{:?}", review.import_report);
        };
        assert!(text.contains("The old watchers.json is in "), "{text}");
    }

    /// A Review with an import report that asks to fill in `cq`.
    fn review_with_a_report() -> (tempfile::TempDir, Review) {
        let dir = tempfile::tempdir().unwrap();
        let app = AppDir::at(dir.path().join("app"));
        let from = dir.path().join("watchers.json");
        fs::write(&from, r#"{"cq": "cq", "watchers": []}"#).unwrap();
        let mut review = review_at(app, from);
        review.import(false);
        assert!(matches!(review.import_report, Some(Ok(_))));
        (dir, review)
    }

    #[test]
    fn a_check_with_no_change_waiting_clears_the_import_report() {
        for check in [
            Check::NoConfig,
            Check::Accepted(Config {
                cq: "cq".into(),
                watchers: Vec::new(),
            }),
        ] {
            let (_dir, mut review) = review_with_a_report();
            let (tx, rx) = mpsc::channel();
            review.checks = Some(rx);
            tx.send((review.asked, Ok(change("abc")))).unwrap();
            assert!(review.poll());
            assert!(review.import_report.is_some(), "a change waits: kept");
            tx.send((review.asked, Ok(check.clone()))).unwrap();
            assert!(review.poll());
            assert_eq!(review.import_report, None, "{check:?}");
        }
    }

    #[test]
    fn until_then_shows_only_while_the_file_fails_the_config_check() {
        let (_dir, mut review) = review_with_a_report();
        let until = "Until then the config check fails";
        let Check::Changed(mut failing) = change("abc") else {
            unreachable!()
        };
        failing.error = Some("\"cq\" must be an absolute path".to_owned());
        review.check = Some(Ok(Check::Changed(failing)));
        let text = review.report_text().unwrap().unwrap();
        assert!(text.contains(&format!("cq. {until}")), "{text}");
        // The owner filled in `cq`: the check passes, the sentence goes.
        review.check = Some(Ok(change("def")));
        let text = review.report_text().unwrap().unwrap();
        assert!(!text.contains(until), "{text}");
        assert!(
            text.contains("Fill in these empty fields in watchers.json: cq."),
            "{text}"
        );
    }

    #[test]
    fn review_clears_a_failed_import_report() {
        let dir = tempfile::tempdir().unwrap();
        let app = AppDir::at(dir.path().join("app"));
        let mut review = review_at(app, dir.path().join("missing.json"));
        review.import(false);
        assert!(matches!(review.import_report, Some(Err(_))));
        review.check = Some(Ok(change("abc")));
        review.open_review();
        assert_eq!(review.import_report, None);
    }

    #[test]
    fn the_import_report_caps_its_lists() {
        let imported = import::Imported {
            text: String::new(),
            watchers: 12,
            to_fill: (1..=12).map(|i| format!("f{i}")).collect(),
            notes: (1..=10).map(|i| format!("n{i}")).collect(),
        };
        let text = imported_text(Path::new("w.json"), &imported, None).text(true);
        assert!(
            text.contains(": f1, f2, f3, f4, f5, f6, f7, f8, and 4 more."),
            "{text}"
        );
        assert!(text.ends_with("\nNote: n8\nNote: and 2 more"), "{text}");
        assert!(!text.contains("n9"), "{text}");
    }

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
