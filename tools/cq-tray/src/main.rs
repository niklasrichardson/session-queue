//! cq-tray (issue #63), being built in phase 1: a tray icon with a menu, a
//! window that lists the watcher names with their state, the state of the
//! watchers config with its change check and Review panel, and one test
//! toast. It starts, stops and restarts the watchers of the accepted
//! config (`cq_tray::owned` decides, `cq_tray::supervisor` runs them); this
//! file only carries the decisions out. It reads the queue root through
//! the `cq` library and writes nothing there. It writes in the app folder
//! when the owner accepts or reverts a config change, and its log.
//!
//! One app runs per app folder (a named mutex); a second start shows the
//! first one's window and exits. `cq-tray --send-break PID` is the stop
//! helper of the supervisor (`supervisor.rs`): it sends Ctrl+Break to the
//! watcher PID and exits, with no window.

// No console window in a release build.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod scan;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
fn main() -> eframe::Result {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "--send-break") {
        std::process::exit(send_break(&args[1..]));
    }
    // With no app folder there is nothing to start; the window shows why.
    // If the mutex cannot be made, the app runs anyway, and says so in the
    // window and the log: cq's own lock still stops a second watcher for a
    // name.
    let instance = match cq_tray::appdir::AppDir::from_env().map(|dir| {
        cq::platform::single_instance(&cq_tray::supervisor::instance_name(dir.config_dir()))
    }) {
        Ok(Ok(Some(instance))) => Ok(Some(instance)),
        // The first instance shows its window.
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(e)) => Err(format!(
            "The single-instance guard failed ({e}). A second cq-tray on this app folder \
             would not be stopped, and its watchers would exit 5 (held elsewhere)."
        )),
        Err(_) => Ok(None),
    };
    tray::run(instance)
}

/// `cq-tray --send-break PID`: exit 0 once Ctrl+Break is sent, 1 if it
/// could not be sent, 2 for wrong arguments.
#[cfg(windows)]
fn send_break(args: &[std::ffi::OsString]) -> i32 {
    let pid = match args {
        [pid] => pid.to_str().and_then(|p| p.parse::<u32>().ok()),
        _ => None,
    };
    let Some(pid) = pid.filter(|&p| p != 0) else {
        eprintln!("usage: cq-tray --send-break PID");
        return 2;
    };
    match cq::platform::send_break(pid) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("cq-tray: could not send Ctrl+Break to {pid}: {e}");
            1
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("cq-tray runs on Windows only for now");
    std::process::exit(1);
}

#[cfg(windows)]
mod tray {
    use std::collections::{BTreeSet, HashMap, VecDeque};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use crate::scan::{self, Reader, ScanFn};
    use crate::session;
    use crate::ui::review::Review;
    use cq::Root;
    use cq::platform::Instance;
    use cq::status;
    use cq_tray::appdir::AppDir;
    use cq_tray::model::{self, Files, Listing, Model, Owner, State};
    use cq_tray::owned::{Buttons, Command, Owned};
    use cq_tray::supervisor::{self, Event, Running, Supervisor};
    use eframe::egui;
    use tauri_winrt_notification::Toast;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    /// How often the window reads the queue root again.
    const REFRESH: Duration = Duration::from_secs(2);
    /// The tray icon's size in pixels.
    const ICON_SIZE: u32 = 32;
    /// How long the session window waits, inside `WM_ENDSESSION`, for the
    /// app to stop its restarts. Windows may end the app soon after.
    const SESSION_WAIT: Duration = Duration::from_secs(2);

    /// What the tray asks the window to do. The tray's handlers run on the
    /// event loop's thread but outside egui, so they send these and wake
    /// egui, which acts on them in `App::logic`.
    enum Ask {
        Open,
        Toast,
        Quit,
    }

    /// A button the owner pressed on an owned row.
    enum Press {
        Start,
        Stop,
        Restart,
        /// Asks "Stop the other watcher for NAME?" first.
        TakeOver,
    }

    /// The end of the Windows session, from the session window's thread.
    #[derive(Default)]
    struct SessionFlag {
        /// Set by `WM_ENDSESSION`: true when the session ends, false when a
        /// shutdown is cancelled.
        ending: AtomicBool,
        /// The value the app last passed to `Owned::session`.
        applied: AtomicBool,
    }

    /// What starts the owned watchers: the root they read and the
    /// supervisor. `None` without a root or an app folder.
    struct Starter {
        root: Root,
        sup: Supervisor,
    }

    struct App {
        /// Dropping it removes the icon.
        _tray: TrayIcon,
        asks: Receiver<Ask>,
        /// Reads the root on its own thread.
        reader: Reader,
        /// The names the scan reads besides `members/`: the owned ones.
        scan_names: Arc<Mutex<Vec<String>>>,
        /// Turns each scan into rows.
        model: Model,
        /// The rows of the last scan; `None` until the first one ends.
        rows: Option<Result<Listing, String>>,
        /// When the last scan came back, and that time as `HH:MM <zone>`.
        rows_at: Option<(Instant, String)>,
        /// When the last scan was asked for.
        read_at: Option<Instant>,
        /// Quit was pressed: the owned watchers are stopping.
        quitting: bool,
        /// The owned watchers have stopped: the close is not turned into a
        /// hide.
        closing: bool,
        /// The result of the last test toast.
        toast: Option<String>,
        /// The watchers config and its change check, read on its own
        /// thread at start, when the window opens, on **Review**, and when
        /// a file changes (checked with each refresh).
        review: Review,
        /// The owned watchers' policies; decides every start and stop.
        owned: Owned,
        starter: Option<Starter>,
        /// The owned watchers that run, by name.
        procs: HashMap<String, Running>,
        /// How each owned watcher ended, from the supervisor.
        exits: Receiver<Event>,
        session: Arc<SessionFlag>,
        /// The session flag as the app last saw it.
        ending: bool,
        /// **Take over** waits for the owner to confirm, for this name.
        confirm: Option<String>,
        /// Errors that stop the app from guarding or starting watchers.
        errors: Vec<String>,
        /// Held for the app's life: one app per app folder.
        _instance: Option<Arc<Instance>>,
    }

    pub fn run(instance: Result<Option<Instance>, String>) -> eframe::Result {
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("cq")
                .with_inner_size([720.0, 420.0]),
            ..Default::default()
        };
        eframe::run_native(
            "cq-tray",
            options,
            Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx, instance)?))),
        )
    }

    impl App {
        /// Build the tray icon on the event loop's thread, which runs the
        /// Win32 message loop the icon needs.
        fn new(
            ctx: &egui::Context,
            instance: Result<Option<Instance>, String>,
        ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
            let open = MenuItem::new("Open", true, None);
            let toast = MenuItem::new("Test toast", true, None);
            let quit = MenuItem::new("Quit (stops owned watchers)", true, None);
            let menu = Menu::with_items(&[&open, &toast, &quit])?;
            let tray = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                // Left click opens the window; only right click shows the menu.
                .with_menu_on_left_click(false)
                .with_tooltip("cq")
                .with_icon(icon()?)
                .build()?;

            let (tx, asks) = mpsc::channel();
            let (open_id, toast_id, quit_id) =
                (open.id().clone(), toast.id().clone(), quit.id().clone());
            let menu_ctx = ctx.clone();
            let menu_tx = tx.clone();
            MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
                let ask = if e.id == open_id {
                    Ask::Open
                } else if e.id == toast_id {
                    Ask::Toast
                } else if e.id == quit_id {
                    Ask::Quit
                } else {
                    return;
                };
                let _ = menu_tx.send(ask);
                menu_ctx.request_repaint();
            }));
            let mut errors = Vec::new();
            // A second start asks this app to show its window.
            let instance = match instance {
                Ok(instance) => instance.map(Arc::new),
                Err(e) => {
                    errors.push(e);
                    None
                }
            };
            if let Some(instance) = instance.clone() {
                let (open_tx, open_ctx) = (tx.clone(), ctx.clone());
                std::thread::spawn(move || {
                    while instance.wait_open(None) {
                        let _ = open_tx.send(Ask::Open);
                        open_ctx.request_repaint();
                    }
                });
            }
            let icon_ctx = ctx.clone();
            TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = e
                {
                    let _ = tx.send(Ask::Open);
                    icon_ctx.request_repaint();
                }
            }));

            // The root is chosen once, here; each scan and each watcher
            // takes it as given.
            let root = Root::from_env();
            let dir = app_dir(root.as_ref().ok().map(Root::path));

            // The supervisor's events wake the window.
            let (event_tx, event_rx) = mpsc::channel::<Event>();
            let (exit_tx, exits) = mpsc::channel();
            let exit_ctx = ctx.clone();
            std::thread::Builder::new()
                .name("cq-tray-exits".to_owned())
                .spawn(move || {
                    for event in event_rx {
                        if exit_tx.send(event).is_err() {
                            return;
                        }
                        exit_ctx.request_repaint();
                    }
                })?;
            let starter = match (&root, &dir) {
                (Ok(root), Ok(dir)) => match supervisor::Options::new() {
                    Ok(options) => Some(Starter {
                        root: root.clone(),
                        sup: Supervisor::new(dir.log_dir(), options, event_tx),
                    }),
                    Err(e) => {
                        errors.push(format!(
                            "Cannot find this program for the stop helper ({e}); no watcher starts."
                        ));
                        None
                    }
                },
                // The window shows the root or app folder error.
                _ => None,
            };
            if let Some(s) = &starter {
                for e in &errors {
                    s.sup.note(e);
                }
            }

            let session = Arc::new(SessionFlag::default());
            let (flag, session_ctx) = (session.clone(), ctx.clone());
            if let Err(e) = session::watch(move |ending| {
                flag.ending.store(ending, Ordering::SeqCst);
                session_ctx.request_repaint();
                // Hold the message until the app has stopped its restarts,
                // so the exits that follow are not counted as failures.
                let until = Instant::now() + SESSION_WAIT;
                while flag.applied.load(Ordering::SeqCst) != ending && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }) {
                let e = format!(
                    "Cannot watch for sign-out ({e}); at sign-out, watcher exits may count as failures."
                );
                if let Some(s) = &starter {
                    s.sup.note(&e);
                }
                errors.push(e);
            }

            let wake_ctx = ctx.clone();
            let review = Review::new(dir, Arc::new(move || wake_ctx.request_repaint()));
            let scan_names = Arc::new(Mutex::new(Vec::new()));
            let scan: ScanFn = match root {
                Ok(root) => {
                    let files = Mutex::new(Files::default());
                    let names = scan_names.clone();
                    Arc::new(move || {
                        let extra = lock(&names).clone();
                        scan::scan(&root, &mut scan::lock_files(&files), &extra)
                    })
                }
                Err(e) => {
                    let e = e.to_string();
                    Arc::new(move || Err(e.clone()))
                }
            };
            let wake_ctx = ctx.clone();
            let reader = Reader::start(
                scan,
                Arc::new(move || wake_ctx.request_repaint()),
                Instant::now(),
            )?;

            Ok(Self {
                _tray: tray,
                asks,
                reader,
                scan_names,
                model: Model::new(model::Options {
                    interval: REFRESH,
                    stale_after: model::STALE_AFTER,
                }),
                rows: None,
                rows_at: None,
                read_at: None,
                quitting: false,
                closing: false,
                toast: None,
                review,
                owned: Owned::new(),
                starter,
                procs: HashMap::new(),
                exits,
                session,
                ending: false,
                confirm: None,
                errors,
                _instance: instance,
            })
        }

        /// Ask the scan thread to read the root again.
        fn refresh(&mut self) {
            self.read_at = Some(Instant::now());
            self.reader.ask();
        }

        fn show_toast(&mut self) {
            let shown = Toast::new(Toast::POWERSHELL_APP_ID)
                .title("cq tray")
                .text1("Test toast from the cq tray spike.")
                .show();
            self.toast = Some(match shown {
                Ok(()) => "Toast shown.".to_owned(),
                Err(e) => format!("Toast failed: {e}"),
            });
        }

        /// Write a line about the app to the log, if there is one.
        fn note(&self, text: &str) {
            if let Some(s) = &self.starter {
                s.sup.note(text);
            }
        }

        /// Carry out `commands`, and the ones that the reports give.
        fn run(&mut self, commands: Vec<Command>, now: Instant) {
            let mut queue = VecDeque::from(commands);
            while let Some(command) = queue.pop_front() {
                match command {
                    Command::Start {
                        name,
                        cq,
                        watcher,
                        takeover,
                    } => {
                        let Some(s) = &self.starter else {
                            let more = self.owned.start_failed(
                                &name,
                                "the app cannot start watchers".to_owned(),
                                now,
                            );
                            queue.extend(more);
                            continue;
                        };
                        if takeover {
                            s.sup
                                .note(&format!("{name}: Take over, one start with --takeover"));
                        }
                        let command = supervisor::command(&cq, &watcher, &s.root, takeover);
                        match s.sup.spawn(&name, command) {
                            Ok(running) => {
                                let pid = running.pid();
                                self.procs.insert(name.clone(), running);
                                queue.extend(self.owned.started(&name, pid, now));
                            }
                            Err(e) => {
                                s.sup.note(&format!("{name}: could not start ({e})"));
                                queue.extend(self.owned.start_failed(&name, e.to_string(), now));
                            }
                        }
                    }
                    Command::Stop { name } => {
                        if let Some(running) = self.procs.get(&name) {
                            running.stop();
                        }
                    }
                    Command::Kill { name } => {
                        if let Some(running) = self.procs.get(&name) {
                            self.note(&format!(
                                "{name}: still running {} s after Quit; ending its job",
                                cq_tray::owned::QUIT_AFTER.as_secs()
                            ));
                            if let Err(e) = running.kill() {
                                self.note(&format!("{name}: could not end its job ({e})"));
                            }
                        }
                    }
                }
            }
            *lock(&self.scan_names) = self.owned.names();
        }

        /// Pass the session flag on, before any exit is handled, so the
        /// exits of a sign-out are not failures.
        fn sync_session(&mut self, now: Instant) {
            let ending = self.session.ending.load(Ordering::SeqCst);
            if ending != self.ending {
                self.ending = ending;
                self.note(if ending {
                    "the Windows session is ending: no watcher starts again"
                } else {
                    "the shutdown was cancelled: the watchers start again"
                });
            }
            let commands = self.owned.session(ending, now);
            self.session.applied.store(ending, Ordering::SeqCst);
            self.run(commands, now);
        }

        /// **Quit**: stop every owned watcher, and close once they have
        /// stopped, or 70 s after the Quit (owner decision Q4 (a)).
        fn quit(&mut self, ctx: &egui::Context, now: Instant) {
            if self.quitting {
                return;
            }
            self.quitting = true;
            self.confirm = None;
            let commands = self.owned.quit(now);
            if !commands.is_empty() {
                self.note("Quit: stopping the owned watchers");
                // Show the progress.
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            self.run(commands, now);
        }

        /// A button on an owned row.
        fn press(&mut self, name: &str, press: Press, now: Instant) {
            let commands = match press {
                Press::Start => self.owned.start(name, now),
                Press::Stop => self.owned.stop(name, now),
                Press::Restart => self.owned.restart_now(name, now),
                Press::TakeOver => {
                    self.confirm = Some(name.to_owned());
                    Vec::new()
                }
            };
            self.run(commands, now);
        }
    }

    impl eframe::App for App {
        /// Runs also while the window is hidden, when the tray wakes egui.
        fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
            let now = Instant::now();
            while let Ok(ask) = self.asks.try_recv() {
                match ask {
                    Ask::Open => {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                        self.read_at = None;
                        self.review.recheck();
                    }
                    Ask::Toast => self.show_toast(),
                    Ask::Quit => self.quit(ctx, now),
                }
            }
            // The close button hides the window; only Quit ends the app.
            if ctx.input(|i| i.viewport().close_requested()) && !self.closing {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
            self.sync_session(now);
            while let Ok(event) = self.exits.try_recv() {
                self.sync_session(now);
                if self
                    .procs
                    .get(&event.name)
                    .is_some_and(|r| r.pid() == event.pid)
                {
                    self.procs.remove(&event.name);
                }
                let commands = self.owned.exited(&event.name, event.pid, event.exit, now);
                self.run(commands, now);
            }
            // Without a starter nothing may start, so the policies never
            // see a check. **Accept** first: a check that shows the new
            // copy must not reach the entries before it, or they would
            // follow it as an edit and the new ones would not start.
            if let Some(config) = self.review.take_accepted()
                && self.starter.is_some()
            {
                self.note("Accept: the new config is accepted");
                let commands = self.owned.accept(config, now);
                self.run(commands, now);
            }
            if self.review.poll() && self.starter.is_some() {
                let commands = self.owned.set_check(self.review.check().cloned(), now);
                self.run(commands, now);
            }
            if let Some(scan) = self.reader.poll(now) {
                if let Ok(facts) = &scan {
                    let asleep: BTreeSet<String> = facts
                        .names
                        .iter()
                        .filter(|(_, f)| f.status.state == status::State::Asleep)
                        .map(|(name, _)| name.clone())
                        .collect();
                    let commands = self.owned.scanned(asleep, now);
                    self.run(commands, now);
                }
                let owned = self.owned.rows();
                self.rows =
                    Some(scan.map(|facts| self.model.update(&facts, &owned, cq::timefmt::now())));
                self.rows_at = Some((now, cq::timefmt::local_hhmm(cq::timefmt::now())));
            }
            let commands = self.owned.tick(now);
            self.run(commands, now);
            if self.quitting && !self.closing && self.owned.quit_done(now) {
                self.closing = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            if self.read_at.is_none_or(|t| t.elapsed() >= REFRESH) {
                self.refresh();
                self.review.tick();
            }
            // Wake for the next due start, or the next refresh.
            let wait = self
                .owned
                .next_due()
                .filter(|at| *at > now)
                .map_or(REFRESH, |at| (at - now).min(REFRESH));
            ctx.request_repaint_after(wait);
        }

        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
            let now = Instant::now();
            let mut pressed: Option<(String, Press)> = None;
            let mut confirmed: Option<bool> = None;
            egui::CentralPanel::default_margins().show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Test toast").clicked() {
                        self.show_toast();
                    }
                    if let Some(t) = &self.toast {
                        ui.label(t);
                    }
                });
                for e in &self.errors {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                if let Some((running, left)) = self.owned.quit_left(now) {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!(
                            "Quitting: {running} owned watcher(s) still stopping. \
                             Any still running in {} s is ended.",
                            left.as_secs()
                        ),
                    );
                }
                self.review.banner(ui);
                ui.separator();
                if self.review.is_open() {
                    self.review.panel(ui);
                    return;
                }
                if let Some(name) = &self.confirm {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(format!("Stop the other watcher for {name}?"));
                            if ui.button("Take over").clicked() {
                                confirmed = Some(true);
                            }
                            if ui.button("Cancel").clicked() {
                                confirmed = Some(false);
                            }
                        });
                    });
                }
                ui.heading("Watchers");
                ui.label(
                    "Owned watchers (owner app) and names with a member record. \
                     The app starts and stops only its own.",
                );
                if let Some(e) = self.reader.error() {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                // The rows are old while the reader has stopped and no scan
                // has come back since: dim them and say when they were read.
                let old = match (self.reader.error_at(), &self.rows_at) {
                    (Some(stop), Some((read, _))) => *read < stop,
                    (Some(_), None) => true,
                    (None, _) => false,
                };
                if old && let Some((_, at)) = &self.rows_at {
                    ui.label(format!("Last read {at}; these rows may be out of date."));
                }
                if old {
                    ui.multiply_opacity(0.5);
                }
                if let Some(Ok(listing)) = &self.rows
                    && listing.unreadable > 0
                {
                    let n = listing.unreadable;
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        if n == 1 {
                            "1 member record could not be read.".to_owned()
                        } else {
                            format!("{n} member records could not be read.")
                        },
                    );
                }
                match &self.rows {
                    None => {
                        ui.label("Reading the queue root...");
                    }
                    Some(Err(e)) => {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                    Some(Ok(listing)) if listing.rows.is_empty() => {
                        if listing.unreadable == 0 {
                            ui.label("No watchers in the config and no member records.");
                        }
                    }
                    Some(Ok(listing)) => {
                        let rows = &listing.rows;
                        let owned = &self.owned;
                        let confirm = self.confirm.as_deref();
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            egui::Grid::new("watchers").striped(true).show(ui, |ui| {
                                for row in rows {
                                    ui.label(&row.name);
                                    ui.label(row.owner.as_str());
                                    // An owned row's state is the policy's
                                    // now, not the one at the scan.
                                    let state = match (row.owner, owned.state(&row.name)) {
                                        (Owner::App, Some(s)) => State::Owned(s),
                                        _ => row.state,
                                    };
                                    let mut hover = row.line.clone();
                                    if let Some(e) = owned.start_error(&row.name) {
                                        hover = format!("Could not start: {e}");
                                    } else if let Some(line) =
                                        owned.last_exit(&row.name).and_then(|x| x.line.as_ref())
                                    {
                                        hover = line.clone();
                                    }
                                    let label = ui.colored_label(colour(state), state.as_str());
                                    if !hover.is_empty() {
                                        label.on_hover_text(hover);
                                    }
                                    if row.owner == Owner::App && owned.contains(&row.name) {
                                        let mut b = owned.buttons(&row.name);
                                        if confirm.is_some() {
                                            b.take_over = false;
                                        }
                                        if let Some(p) = buttons(ui, b) {
                                            pressed = Some((row.name.clone(), p));
                                        }
                                    }
                                    ui.end_row();
                                }
                            });
                        });
                    }
                }
            });
            if let Some(yes) = confirmed
                && let Some(name) = self.confirm.take()
                && yes
            {
                let commands = self.owned.take_over(&name, now);
                self.run(commands, now);
            }
            if let Some((name, press)) = pressed {
                self.press(&name, press, now);
            }
        }
    }

    /// An owned row's buttons; the one pressed, if any.
    fn buttons(ui: &mut egui::Ui, on: Buttons) -> Option<Press> {
        let mut pressed = None;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(on.start, egui::Button::new("Start"))
                .clicked()
            {
                pressed = Some(Press::Start);
            }
            if ui.add_enabled(on.stop, egui::Button::new("Stop")).clicked() {
                pressed = Some(Press::Stop);
            }
            if ui
                .add_enabled(on.restart, egui::Button::new("Restart now"))
                .clicked()
            {
                pressed = Some(Press::Restart);
            }
            if ui
                .add_enabled(on.take_over, egui::Button::new("Take over"))
                .on_hover_text(
                    "Stop the watcher that holds this name elsewhere, and start this one.",
                )
                .clicked()
            {
                pressed = Some(Press::TakeOver);
            }
        });
        pressed
    }

    /// A lock that a panicked thread left poisoned still holds good data.
    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The app folder. `root` is the queue root, when it is known: the app
    /// folder must be outside it.
    fn app_dir(root: Option<&std::path::Path>) -> Result<AppDir, String> {
        let dir = AppDir::from_env()?;
        if let Some(root) = root {
            dir.check_outside(root)?;
        }
        Ok(dir)
    }

    /// Until S9 takes the colours from `cq::theme`.
    fn colour(state: State) -> egui::Color32 {
        use cq_tray::policy::State as Policy;
        match state {
            State::Status(status::State::Running) | State::Owned(Policy::Running { .. }) => {
                egui::Color32::from_rgb(0x2e, 0xa0, 0x43)
            }
            State::Status(status::State::Asleep)
            | State::Owned(Policy::Asleep { .. } | Policy::Stopped(_)) => {
                egui::Color32::from_rgb(0x80, 0x80, 0x80)
            }
            State::Owned(Policy::Starting | Policy::Stopping { .. } | Policy::Backoff { .. }) => {
                egui::Color32::from_rgb(0xc0, 0x80, 0x00)
            }
            _ => egui::Color32::from_rgb(0xd0, 0x3b, 0x3b),
        }
    }

    /// A plain filled circle, until the app has a real icon.
    fn icon() -> Result<Icon, tray_icon::BadIcon> {
        let r = ICON_SIZE as f32 / 2.0;
        let mut rgba = Vec::with_capacity((ICON_SIZE * ICON_SIZE * 4) as usize);
        for y in 0..ICON_SIZE {
            for x in 0..ICON_SIZE {
                let (dx, dy) = (x as f32 + 0.5 - r, y as f32 + 0.5 - r);
                let inside = dx * dx + dy * dy <= (r - 1.0) * (r - 1.0);
                rgba.extend_from_slice(if inside {
                    &[0x2e, 0x7d, 0xd1, 0xff]
                } else {
                    &[0, 0, 0, 0]
                });
            }
        }
        Icon::from_rgba(rgba, ICON_SIZE, ICON_SIZE)
    }
}
