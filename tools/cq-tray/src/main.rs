//! cq-tray (issue #63), being built in phase 1: a tray icon with a menu
//! (`ui/tray.rs` shows it, `cq_tray::tray` holds its rules), a main window
//! (a header, banners, a toolbar, the watcher table and a legend;
//! `ui/list.rs` draws it, `cq_tray::list` holds its rules), the detail
//! panel of the selected row (`ui/detail.rs`, `cq_tray::detail`), toasts
//! with the app's own sender ID (`toast.rs`, `cq_tray::notify`), the
//! state of the watchers config with its change check and Review panel,
//! and the Settings panel (`ui/settings.rs`, `cq_tray::settings`).
//! It starts, stops and restarts the watchers of the accepted config
//! (`cq_tray::owned` decides, `cq_tray::supervisor` runs them); this file
//! only carries the decisions out. It reads the queue root through
//! the `cq` library and writes nothing there. It writes in the settings folder
//! when the owner accepts or reverts a config change or changes a setting,
//! and its log. Under `HKEY_CURRENT_USER` it writes the toasts' sender ID
//! at each start, and the Run value when the owner turns **Start at
//! Windows logon** on or off (`registry.rs`).
//!
//! One app runs per settings folder (a named mutex); a second start shows the
//! first one's window and exits. `cq-tray --send-break PID` is the stop
//! helper of the supervisor (`supervisor.rs`): it sends Ctrl+Break to the
//! watcher PID and exits, with no window.

// No console window in a release build.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod registry;
#[cfg(windows)]
mod scan;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod toast;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
fn main() -> eframe::Result {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "--send-break") {
        std::process::exit(send_break(&args[1..]));
    }
    // With no settings folder there is nothing to start; the window shows why.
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
            "The single-instance guard failed ({e}). A second cq-tray on this settings folder \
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
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use crate::registry;
    use crate::scan::{self, Reader, ScanFn};
    use crate::session;
    use crate::toast;
    use crate::ui::detail::{self as detail_view, Act, Detail};
    use crate::ui::list::{self as view, Clicked, Look, NoConfigAct, Press};
    use crate::ui::review::Review;
    use crate::ui::settings::{self as settings_view, SettingsPanel};
    use crate::ui::tray::{Enabled, Pick, Tray};
    use cq::Root;
    use cq::platform::Instance;
    use cq::status;
    use cq::theme::Role;
    use cq_tray::appdir::AppDir;
    use cq_tray::detail;
    use cq_tray::import;
    use cq_tray::list::{self, Filter};
    use cq_tray::model::{self, Files, Listing, Model};
    use cq_tray::notify::{self, Notifier};
    use cq_tray::owned::{Command, Owned};
    use cq_tray::policy;
    use cq_tray::settings::Settings;
    use cq_tray::supervisor::{self, Event, Running, Supervisor};
    use cq_tray::tray as tray_rules;
    use eframe::egui;
    use tauri_winrt_notification::Toast;
    use tray_icon::menu::MenuEvent;
    use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

    /// How often the window reads the queue root again.
    const REFRESH: Duration = Duration::from_secs(2);
    /// How often the window repaints while the detail counts down to a
    /// retry.
    const COUNTDOWN: Duration = Duration::from_secs(1);
    /// How long the session window waits, inside `WM_ENDSESSION`, for the
    /// app to stop its restarts. Windows may end the app soon after.
    const SESSION_WAIT: Duration = Duration::from_secs(2);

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
    /// supervisor. `None` without a root or a settings folder.
    struct Starter {
        root: Root,
        sup: Supervisor,
    }

    struct App {
        /// The tray icon and its menu.
        tray: Tray,
        /// Why the tray could not show the last summary, if it could not.
        tray_error: Option<String>,
        /// What the tray and a second start ask the window to do. Their
        /// handlers run on the event loop's thread but outside egui, so
        /// they send these and wake egui, which acts on them in
        /// `App::logic`.
        asks: Receiver<Pick>,
        /// Reads the root on its own thread.
        reader: Reader,
        /// The names the scan reads besides `members/`: the owned ones.
        scan_names: Arc<Mutex<Vec<String>>>,
        /// Turns each scan into rows.
        model: Model,
        /// Finds PC suspends between two runs of `logic`, so a failing
        /// spell does not count them.
        suspends: model::Suspends,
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
        /// The result of the last test notification.
        toast: Option<String>,
        /// Which rows have toasted.
        notifier: Notifier,
        /// The names of the rows whose toast was clicked; the toast's
        /// handler runs on a Windows thread and sends them here.
        clicks: Receiver<String>,
        clicks_tx: Sender<String>,
        /// The last toast error, so the log gets each error once.
        toast_error: Option<String>,
        /// The watchers config and its change check, read on its own
        /// thread at start, when the window opens, on **Review**, and when
        /// a file changes (checked with each refresh).
        review: Review,
        /// The Settings panel, and the settings in use.
        settings: SettingsPanel,
        /// The settings that the window, the model and the toasts last
        /// took; `None` before the first `logic`.
        applied: Option<Settings>,
        /// Whether the taskbar is dark, and when that was read.
        taskbar: Option<(Instant, bool)>,
        /// The owned watchers' policies; decides every start and stop.
        owned: Owned,
        starter: Option<Starter>,
        /// The owned watchers that run, by name.
        procs: HashMap<String, Running>,
        /// The kept `cq` lines of each owned watcher's last run that ended.
        outputs: HashMap<String, Vec<String>>,
        /// How each owned watcher ended, from the supervisor.
        exits: Receiver<Event>,
        session: Arc<SessionFlag>,
        /// The session flag as the app last saw it.
        ending: bool,
        /// **Take over** waits for the owner to confirm, for this name.
        confirm: Option<String>,
        /// Errors that stop the app from guarding or starting watchers.
        errors: Vec<String>,
        /// The queue root's path, for the header.
        root_path: String,
        /// The rows the list shows.
        filter: Filter,
        /// The row clicked last; the detail panel shows it until closed.
        selected: Option<String>,
        /// Why **Open config folder** or **Open log folder** failed.
        open_error: Option<String>,
        /// **Open config folder** and **Open log folder** run on their own
        /// thread; its error, if any, comes back here.
        opening: Option<Receiver<Option<String>>>,
        /// Held for the app's life: one app per settings folder.
        _instance: Option<Arc<Instance>>,
    }

    pub fn run(instance: Result<Option<Instance>, String>) -> eframe::Result {
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("cq")
                .with_inner_size([1120.0, 560.0]),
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
            let (tray, ids) = Tray::new()?;

            let (tx, asks) = mpsc::channel();
            let menu_ctx = ctx.clone();
            let menu_tx = tx.clone();
            MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
                if let Some(pick) = ids.pick(&e.id) {
                    let _ = menu_tx.send(pick);
                    menu_ctx.request_repaint();
                }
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
                        let _ = open_tx.send(Pick::Open);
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
                    let _ = tx.send(Pick::Open);
                    icon_ctx.request_repaint();
                }
            }));

            // The root is chosen once, here; each scan and each watcher
            // takes it as given.
            let root = Root::from_env();
            let root_path = match &root {
                Ok(root) => root.path().display().to_string(),
                Err(e) => format!("unknown ({e})"),
            };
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
                        sup: Supervisor::new(dir.state_dir(), options, event_tx),
                    }),
                    Err(e) => {
                        errors.push(format!(
                            "Cannot find this program for the stop helper ({e}); no watcher starts."
                        ));
                        None
                    }
                },
                // The window shows the root or settings folder error.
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

            // The toasts' sender: Windows drops a toast whose ID is not
            // registered.
            if let Err(e) = toast::register() {
                let e = format!(
                    "Cannot register the toast sender {} ({e}); no toast shows.",
                    notify::APP_ID
                );
                if let Some(s) = &starter {
                    s.sup.note(&e);
                }
                errors.push(e);
            }

            let settings = SettingsPanel::new(dir.as_ref().ok());
            if let Some(e) = settings.file_error() {
                let e = format!("Settings: {} ({e}).", settings.in_use());
                if let Some(s) = &starter {
                    s.sup.note(&e);
                }
            }
            let wake_ctx = ctx.clone();
            let import_from = root.as_ref().ok().map(|r| import::source(r.path()));
            let review = Review::new(
                dir,
                import_from,
                Arc::new(move || wake_ctx.request_repaint()),
            );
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
            // The tray must follow the scans while the window is hidden,
            // and only `logic` asks for a scan and updates the model and
            // the tray. eframe 0.36 runs `logic` for a hidden window when
            // a repaint is due (`check_redraw_requests` in its `run.rs`),
            // but the app's own 2 s `request_repaint_after` is the only
            // thing that makes one due. This thread asks for a repaint
            // every 2 s as well, through eframe's event loop proxy, so a
            // lost timer cannot leave the tray, the restarts or the model's
            // clock behind. It ends with the process.
            let pace_ctx = ctx.clone();
            std::thread::Builder::new()
                .name("cq-tray-pace".to_owned())
                .spawn(move || {
                    loop {
                        std::thread::sleep(REFRESH);
                        pace_ctx.request_repaint();
                    }
                })?;

            let (clicks_tx, clicks) = mpsc::channel();
            Ok(Self {
                tray,
                tray_error: None,
                asks,
                reader,
                scan_names,
                model: Model::new(model::Options {
                    interval: REFRESH,
                    stale_after: settings.settings().stale_after(),
                }),
                suspends: model::Suspends::new(REFRESH),
                rows: None,
                rows_at: None,
                read_at: None,
                quitting: false,
                closing: false,
                toast: None,
                notifier: Notifier::new(),
                clicks,
                clicks_tx,
                toast_error: None,
                review,
                settings,
                applied: None,
                taskbar: None,
                owned: Owned::new(),
                starter,
                procs: HashMap::new(),
                outputs: HashMap::new(),
                exits,
                session,
                ending: false,
                confirm: None,
                errors,
                root_path,
                filter: Filter::default(),
                selected: None,
                open_error: None,
                opening: None,
                _instance: instance,
            })
        }

        /// Ask the scan thread to read the root again.
        fn refresh(&mut self) {
            self.read_at = Some(Instant::now());
            self.reader.ask();
        }

        /// **Send test notification**, from Settings.
        fn show_toast(&mut self) {
            let shown = Toast::new(notify::APP_ID)
                .title("cq")
                .text1("Test notification from cq-tray.")
                .show();
            self.toast = Some(match shown {
                Ok(()) => "Sent.".to_owned(),
                Err(e) => format!("Toast failed: {e}"),
            });
        }

        /// Pass changed settings on: the window's theme, and the model's
        /// stale time. The toasts and the tray read them when they run.
        fn apply_settings(&mut self, ctx: &egui::Context) {
            let now = self.settings.settings();
            if self.applied == Some(now) {
                return;
            }
            if self.applied.map(|a| a.theme) != Some(now.theme) {
                settings_view::apply(ctx, now.theme);
            }
            self.model.set_stale_after(now.stale_after());
            if self.applied.is_some() {
                self.note(&format!(
                    "Settings: theme {}, toasts for owned watchers {}, for stale inbox watchers {}, stale after {} s",
                    now.theme.name(),
                    on_off(now.toast_owned),
                    on_off(now.toast_stale),
                    now.stale_after_s
                ));
            }
            self.applied = Some(now);
        }

        /// Whether the taskbar is dark, read again at most every
        /// `REFRESH`, so the icon follows a change of the Windows mode.
        fn taskbar_dark(&mut self, now: Instant) -> bool {
            match self.taskbar {
                Some((at, dark)) if now.duration_since(at) < REFRESH => dark,
                _ => {
                    let dark = tray_rules::taskbar_dark(registry::system_uses_light_theme());
                    self.taskbar = Some((now, dark));
                    dark
                }
            }
        }

        /// Open the Settings panel in the window.
        fn open_settings(&mut self, ctx: &egui::Context) {
            self.open(ctx);
            self.review.close();
            self.settings.open();
        }

        /// Show the toasts of the rows that entered an alert since the
        /// last scan. None while the Windows session ends (owner decision
        /// Q7 (a)): they count as shown, so they never come later.
        fn notify(&mut self, ctx: &egui::Context) {
            let Some(Ok(listing)) = &self.rows else {
                return;
            };
            let owned = &self.owned;
            let toasts = self
                .notifier
                .update(listing, |n| owned.failing_since(n), self.ending);
            let settings = self.settings.settings();
            let (toasts, off) = notify::split(toasts, |a| settings.toasts(a));
            for t in off {
                self.note(&format!(
                    "{}: {}; this toast is off in Settings",
                    t.name,
                    t.title()
                ));
            }
            for t in toasts {
                self.note(&format!("{}: toast, {}", t.name, t.title()));
                let (tx, click_ctx, name) = (self.clicks_tx.clone(), ctx.clone(), t.name.clone());
                let shown = toast::show(&t, move || {
                    let _ = tx.send(name.clone());
                    click_ctx.request_repaint();
                });
                let error = shown.err().map(|e| format!("Toast failed: {e}"));
                if error != self.toast_error {
                    if let Some(e) = &error {
                        self.note(e);
                    }
                    self.toast_error = error;
                }
            }
        }

        /// Show the window, at the front, and read the root and the config
        /// again. Also while quitting: the window shows Quit's progress.
        fn open(&mut self, ctx: &egui::Context) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.read_at = None;
            self.review.recheck();
        }

        /// Write a line about the app to the log, if there is one.
        fn note(&self, text: &str) {
            if let Some(s) = &self.starter {
                s.sup.note(text);
            }
        }

        /// **Start all auto-start**, from the toolbar or the tray. Starts
        /// also the entries the owner stopped (owner decision).
        fn start_all(&mut self, now: Instant) {
            self.note("Start all auto-start");
            let commands = self.owned.start_autostart(now);
            self.run(commands, now);
        }

        /// The tray's **Restart failing watchers**: **Restart now** on
        /// each failing owned watcher.
        fn restart_failing(&mut self, now: Instant) {
            self.note("Restart failing watchers");
            for name in tray_rules::failing(&self.owned) {
                let commands = self.owned.restart_now(&name, now);
                self.run(commands, now);
            }
        }

        /// The tray's **Stop all owned watchers**: **Stop** on each owned
        /// watcher that runs or waits to start.
        fn stop_all(&mut self, now: Instant) {
            self.note("Stop all owned watchers");
            for name in tray_rules::stoppable(&self.owned) {
                let commands = self.owned.stop(&name, now);
                self.run(commands, now);
            }
        }

        /// Show the rows' summary in the tray, and turn its items on or
        /// off. Runs in `logic`, so also while the window is hidden; the
        /// tray changes only what changed.
        fn show_tray(&mut self, now: Instant) {
            // By the taskbar's light or dark look, not the window's.
            let dark = self.taskbar_dark(now);
            let owned = &self.owned;
            let summary = tray_rules::summary(self.rows.as_ref(), |n| owned.state(n), self.old());
            let palette = self.settings.settings().theme.palette();
            let colour = tray_rules::icon_colour(palette, summary.level, dark);
            let enabled = Enabled {
                restart_failing: !tray_rules::failing(owned).is_empty(),
                start_all: !owned.autostart_ready().is_empty(),
                stop_all: !tray_rules::stoppable(owned).is_empty(),
                quit: !self.quitting,
            };
            let error = self.tray.show(&summary, colour, enabled).err();
            if error != self.tray_error {
                if let Some(e) = &error {
                    self.note(e);
                }
                self.tray_error = error;
            }
        }

        /// Whether the rows are old: the reader has stopped and no scan has
        /// come back since. The list, the detail and the tray say so.
        fn old(&self) -> bool {
            match (self.reader.error_at(), &self.rows_at) {
                (Some(stop), Some((read, _))) => *read < stop,
                (Some(_), None) => true,
                (None, _) => false,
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
            // A removed entry's lines go with it, so a name added back
            // never shows them as its run before.
            let owned = &self.owned;
            self.outputs.retain(|name, _| owned.contains(name));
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

        /// **Open config folder**: the settings folder in Explorer.
        fn open_config_folder(&mut self, ctx: &egui::Context) {
            if let Some(dir) = self.review.dir() {
                let path = dir.config_dir().to_owned();
                self.open_folder(ctx, path, "the config folder");
            }
        }

        /// **Open log folder**: the folder of `cq-tray.log` in Explorer.
        fn open_log_folder(&mut self, ctx: &egui::Context) {
            if let Some(dir) = self.review.dir() {
                let path = dir.state_dir().to_owned();
                self.open_folder(ctx, path, "the log folder");
            }
        }

        /// Show `path` in Explorer, made first if it is not there yet.
        /// Both run on a short-lived thread, so a slow drive never blocks
        /// the window; a click while one runs does nothing. `what` names
        /// the folder in an error.
        fn open_folder(&mut self, ctx: &egui::Context, path: std::path::PathBuf, what: &str) {
            if self.opening.is_some() {
                return;
            }
            let explorer = explorer_path(std::env::var_os("SystemRoot"));
            let (tx, rx) = mpsc::channel();
            let ctx = ctx.clone();
            let spawned = std::thread::Builder::new()
                .name("cq-tray-open".to_owned())
                .spawn(move || {
                    let opened = cq::settings_dir::create(&path).and_then(|()| {
                        std::process::Command::new(&explorer)
                            .arg(&path)
                            .spawn()
                            .map(drop)
                    });
                    let error = opened
                        .err()
                        .map(|e| format!("Cannot open {}: {e}", path.display()));
                    let _ = tx.send(error);
                    ctx.request_repaint();
                });
            match spawned {
                Ok(_) => {
                    self.open_error = None;
                    self.opening = Some(rx);
                }
                Err(e) => self.open_error = Some(format!("Cannot open {what}: {e}")),
            }
        }

        /// The result of **Open config folder**, once its thread is done.
        fn poll_opening(&mut self) {
            let Some(rx) = &self.opening else {
                return;
            };
            match rx.try_recv() {
                Ok(error) => {
                    self.open_error = error;
                    self.opening = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.opening = None,
            }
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
            self.apply_settings(ctx);
            // First, so an exit right after a resume is not counted
            // against a failing spell with the suspend in it.
            if let Some(gap) = self.suspends.seen(now, cq::timefmt::now()) {
                self.note(&format!(
                    "the PC was suspended for about {} s; failing watchers do not count it",
                    gap.as_secs()
                ));
                self.owned.suspended(gap);
            }
            self.poll_opening();
            while let Ok(ask) = self.asks.try_recv() {
                match ask {
                    Pick::Open => {
                        self.open(ctx);
                        self.settings.close();
                    }
                    Pick::RestartFailing => self.restart_failing(now),
                    Pick::StartAll => self.start_all(now),
                    Pick::StopAll => self.stop_all(now),
                    Pick::Settings => self.open_settings(ctx),
                    Pick::Quit => self.quit(ctx, now),
                }
            }
            // A clicked toast opens the window on its row, in place of the
            // Review panel (the change's banner stays). Ignored while
            // quitting.
            while let Ok(name) = self.clicks.try_recv() {
                if self.quitting {
                    continue;
                }
                self.open(ctx);
                self.review.close();
                self.settings.close();
                self.selected = Some(name);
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
                    && let Some(running) = self.procs.remove(&event.name)
                {
                    // The lines are all in: the exit comes after the drain.
                    self.outputs.insert(event.name.clone(), running.lines());
                }
                let commands =
                    self.owned
                        .exited(&event.name, event.pid, event.exit, now, cq::timefmt::now());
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
                // A row that left the scan closes its detail, so the panel
                // never opens again by itself when the name comes back.
                if let Some(Ok(listing)) = &self.rows
                    && let Some(name) = &self.selected
                    && !listing.rows.iter().any(|r| &r.name == name)
                {
                    self.selected = None;
                }
                self.notify(ctx);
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
            self.show_tray(now);
            // Wake for the next due start, or the next refresh.
            let mut wait = self
                .owned
                .next_due()
                .filter(|at| *at > now)
                .map_or(REFRESH, |at| (at - now).min(REFRESH));
            // The detail's "next try in" counts down by the second.
            if let Some(name) = &self.selected
                && matches!(
                    self.owned.state(name),
                    Some(policy::State::Backoff { .. } | policy::State::Failing { .. })
                )
            {
                wait = wait.min(COUNTDOWN);
            }
            ctx.request_repaint_after(wait);
        }

        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
            let now = Instant::now();
            let look = Look::new(ui.visuals(), self.settings.settings().theme.palette());
            let mut clicked: Option<Clicked> = None;
            let mut confirmed: Option<bool> = None;
            let mut start_all = false;
            let mut no_config: Option<NoConfigAct> = None;
            let mut act: Option<Act> = None;
            let mut open_settings = false;
            let mut settings_act = None;

            egui::Panel::top("header").show(ui, |ui| {
                ui.add_space(4.0);
                open_settings =
                    view::header(ui, &look, &self.root_path, &self.review.config_line());
                ui.add_space(4.0);
            });
            egui::Panel::bottom("legend").show(ui, |ui| {
                ui.add_space(4.0);
                view::legend(ui, &look);
                ui.add_space(2.0);
            });
            // The rows are old while the reader has stopped and no scan
            // has come back since: the list and the detail dim them and
            // say when they were read.
            let old = self.old();
            let read_at = self.rows_at.as_ref().map(|(_, at)| at.as_str());
            // The detail of the selected row, while the Review and
            // Settings panels are closed and the row is in the last scan.
            let panel = self.review.is_open() || self.settings.is_open();
            let selected = match (&self.rows, &self.selected) {
                (Some(Ok(listing)), Some(name)) if !panel => {
                    listing.rows.iter().find(|r| &r.name == name)
                }
                _ => None,
            };
            if let Some(row) = selected {
                let live = self.procs.get(&row.name).map(Running::lines);
                let before = self.outputs.get(&row.name).map(Vec::as_slice);
                let d = Detail {
                    row,
                    state: list::state_now(row, self.owned.state(&row.name)),
                    owned: &self.owned,
                    confirming: self.confirm.is_some(),
                    output: detail::last_output(live, before),
                    log_folder: self.review.dir().is_some(),
                    old: if old { read_at } else { None },
                };
                egui::Panel::right("detail")
                    .resizable(true)
                    .default_size(460.0)
                    .min_size(320.0)
                    .show(ui, |ui| {
                        act = detail_view::panel(ui, &look, &d, now);
                    });
            }
            egui::CentralPanel::default_margins().show(ui, |ui| {
                // Banners, top to bottom: Quit's progress, PAUSE, the
                // config error, a config change, then the app's errors.
                if let Some((running, left)) = self.owned.quit_left(now) {
                    let text = format!(
                        "Quitting: {running} owned watcher(s) still stopping. \
                         Any still running in {} s is ended.",
                        left.as_secs()
                    );
                    view::banner(ui, &look, Role::Warn, &text, None);
                }
                if let Some(Ok(listing)) = &self.rows
                    && listing.paused
                {
                    view::banner(
                        ui,
                        &look,
                        cq::theme::Kind::Paused.role(),
                        "PAUSE is on: the queue root has a PAUSE file, so watchers wake no session until it goes.",
                        None,
                    );
                }
                self.review.error_banner(ui, &look);
                self.review.change_banner(ui, &look);
                self.review.import_question(ui, &look);
                for e in &self.errors {
                    view::banner(ui, &look, Role::Bad, list::first_line(e), None);
                }
                if let Some(e) = self.reader.error() {
                    view::banner(ui, &look, Role::Bad, list::first_line(e), None);
                }
                if let Some(Ok(listing)) = &self.rows
                    && listing.unreadable > 0
                {
                    let n = listing.unreadable;
                    let text = if n == 1 {
                        "1 member record could not be read.".to_owned()
                    } else {
                        format!("{n} member records could not be read.")
                    };
                    view::banner(ui, &look, Role::Bad, &text, None);
                }
                if let Some(e) = &self.open_error {
                    view::banner(ui, &look, Role::Bad, e, None);
                }
                if let Some(e) = &self.tray_error {
                    view::banner(ui, &look, Role::Bad, e, None);
                }
                if let Some(e) = self.settings.file_error() {
                    let text = format!(
                        "Settings: {}. {}",
                        self.settings.in_use(),
                        list::first_line(e)
                    );
                    view::banner(ui, &look, Role::Bad, &text, None);
                }
                if self.review.is_open() {
                    ui.separator();
                    self.review.panel(ui, &look);
                    return;
                }
                if self.settings.is_open() {
                    ui.separator();
                    settings_act =
                        self.settings
                            .panel(ui, &look, &self.review, self.toast.as_deref());
                    return;
                }
                if let Some(name) = &self.confirm {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                look.text(format!("Stop the other watcher for {name}?"), Role::Warn),
                            );
                            if ui.button("Take over").clicked() {
                                confirmed = Some(true);
                            }
                            if ui.button("Cancel").clicked() {
                                confirmed = Some(false);
                            }
                        });
                    });
                }
                ui.add_space(4.0);
                let can_start_all = !self.owned.autostart_ready().is_empty();
                start_all = view::toolbar(ui, &mut self.filter, can_start_all);
                ui.add_space(4.0);

                if old && let Some(at) = read_at {
                    ui.label(look.text(
                        format!("Last read {at}; these rows may be out of date."),
                        Role::Warn,
                    ));
                }
                if old {
                    ui.multiply_opacity(0.5);
                }
                let owned = &self.owned;
                let shown = match &self.rows {
                    Some(Ok(listing)) => list::shown(&listing.rows, self.filter, |n| owned.state(n)),
                    _ => Vec::new(),
                };
                let import_from = self
                    .review
                    .can_import()
                    .then(|| self.review.import_from())
                    .flatten();
                match list::empty(self.rows.as_ref(), self.review.no_config(), shown.len()) {
                    Some(empty) => no_config = view::empty(ui, &look, &empty, import_from),
                    None => {
                        if self.review.no_config() {
                            no_config = view::no_config(ui, import_from);
                        }
                        clicked = view::table(
                            ui,
                            &look,
                            &shown,
                            owned,
                            self.confirm.is_some(),
                            self.selected.as_deref(),
                        );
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
            if start_all {
                self.start_all(now);
            }
            match no_config {
                Some(NoConfigAct::OpenFolder) => self.open_config_folder(&ui.ctx().clone()),
                Some(NoConfigAct::Import) => self.review.import(false),
                None => {}
            }
            if open_settings {
                self.review.close();
                self.settings.open();
            }
            match settings_act {
                Some(settings_view::Act::TestToast) => self.show_toast(),
                Some(settings_view::Act::Review) => self.review.open_review(),
                Some(settings_view::Act::OpenFolder) => self.open_config_folder(&ui.ctx().clone()),
                Some(settings_view::Act::Import) => self.review.import(false),
                None => {}
            }
            match clicked {
                Some(Clicked::Select(name)) => self.selected = Some(name),
                Some(Clicked::Press(name, press)) => self.press(&name, press, now),
                None => {}
            }
            match act {
                Some(Act::Press(press)) => {
                    if let Some(name) = self.selected.clone() {
                        self.press(&name, press, now);
                    }
                }
                Some(Act::OpenLogFolder) => self.open_log_folder(&ui.ctx().clone()),
                Some(Act::Close) => self.selected = None,
                None => {}
            }
        }
    }

    fn on_off(on: bool) -> &'static str {
        if on { "on" } else { "off" }
    }

    /// A lock that a panicked thread left poisoned still holds good data.
    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The settings folder. `root` is the queue root, when it is known: the
    /// settings folder must be outside it.
    fn app_dir(root: Option<&std::path::Path>) -> Result<AppDir, String> {
        let dir = AppDir::from_env()?;
        if let Some(root) = root {
            dir.check_outside(root)?;
        }
        Ok(dir)
    }

    /// Explorer by its full path, `%SystemRoot%\explorer.exe`, so no
    /// `explorer.exe` in the working folder or on `PATH` runs instead.
    /// `C:\Windows` when `SystemRoot` is unset, empty or not absolute.
    fn explorer_path(system_root: Option<std::ffi::OsString>) -> std::path::PathBuf {
        let root = system_root
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
        root.join("explorer.exe")
    }

    #[cfg(test)]
    mod tests {
        use super::explorer_path;
        use std::path::PathBuf;

        #[test]
        fn explorer_comes_from_system_root_or_c_windows() {
            assert_eq!(
                explorer_path(Some(r"D:\Win".into())),
                PathBuf::from(r"D:\Win\explorer.exe")
            );
            let fallback = PathBuf::from(r"C:\Windows\explorer.exe");
            assert_eq!(explorer_path(None), fallback);
            assert_eq!(explorer_path(Some("".into())), fallback);
            assert_eq!(explorer_path(Some(r"Windows".into())), fallback);
        }
    }
}
