//! cq-tray (issue #63), being built in phase 1: a tray icon with a menu, a
//! window that lists the names with a member record and their `cq status`
//! state, the state of the watchers config with its change check and
//! Review panel, and one test toast. It only reads the queue root, through
//! the `cq` library. It writes only in the app folder, when the owner
//! accepts or reverts a config change. It never starts, stops or takes over
//! a watcher yet. The pure modules are in the library (`lib.rs`).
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
mod ui;

#[cfg(windows)]
fn main() -> eframe::Result {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "--send-break") {
        std::process::exit(send_break(&args[1..]));
    }
    // With no app folder there is nothing to start; the window shows why.
    // If the mutex cannot be made, the app runs anyway: cq's own lock
    // still stops a second watcher for a name.
    let instance = match cq_tray::appdir::AppDir::from_env().map(|dir| {
        cq::platform::single_instance(&cq_tray::supervisor::instance_name(dir.config_dir()))
    }) {
        Ok(Ok(Some(instance))) => Some(instance),
        // The first instance shows its window.
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(_)) | Err(_) => None,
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
    use std::sync::mpsc::{self, Receiver};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use crate::scan::{self, Reader, ScanFn};
    use crate::ui::review::Review;
    use cq::Root;
    use cq::platform::Instance;
    use cq::status;
    use cq_tray::appdir::AppDir;
    use cq_tray::model::{self, Files, Listing, Model, State};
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

    /// What the tray asks the window to do. The tray's handlers run on the
    /// event loop's thread but outside egui, so they send these and wake
    /// egui, which acts on them in `App::logic`.
    enum Ask {
        Open,
        Toast,
        Quit,
    }

    struct App {
        /// Dropping it removes the icon.
        _tray: TrayIcon,
        asks: Receiver<Ask>,
        /// Reads the root on its own thread.
        reader: Reader,
        /// Turns each scan into rows.
        model: Model,
        /// The rows of the last scan; `None` until the first one ends.
        rows: Option<Result<Listing, String>>,
        /// When the last scan came back, and that time as `HH:MM <zone>`.
        rows_at: Option<(Instant, String)>,
        /// When the last scan was asked for.
        read_at: Option<Instant>,
        /// Set by Quit, so that the close is not turned into a hide.
        quitting: bool,
        /// The result of the last test toast.
        toast: Option<String>,
        /// The watchers config and its change check, read at start, when
        /// the window opens, on **Review**, and when a file changes (checked
        /// with each refresh).
        review: Review,
        /// Held for the app's life: one app per app folder.
        _instance: Option<Arc<Instance>>,
    }

    pub fn run(instance: Option<Instance>) -> eframe::Result {
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("cq")
                .with_inner_size([560.0, 360.0]),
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
            instance: Option<Instance>,
        ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
            let open = MenuItem::new("Open", true, None);
            let toast = MenuItem::new("Test toast", true, None);
            let quit = MenuItem::new("Quit", true, None);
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
            // A second start asks this app to show its window.
            let instance = instance.map(Arc::new);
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

            // The root is chosen once, here; each scan takes it as given.
            let root = Root::from_env();
            let review = Review::new(app_dir(root.as_ref().ok().map(Root::path)));
            let scan: ScanFn = match root {
                Ok(root) => {
                    let files = Mutex::new(Files::default());
                    Arc::new(move || scan::scan(&root, &mut scan::lock_files(&files), &[]))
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
                model: Model::new(model::Options {
                    interval: REFRESH,
                    stale_after: model::STALE_AFTER,
                }),
                rows: None,
                rows_at: None,
                read_at: None,
                quitting: false,
                toast: None,
                review,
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
    }

    impl eframe::App for App {
        /// Runs also while the window is hidden, when the tray wakes egui.
        fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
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
                    Ask::Quit => {
                        self.quitting = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            }
            // The close button hides the window; only Quit ends the app.
            if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
            let now = Instant::now();
            if let Some(scan) = self.reader.poll(now) {
                // No owned watchers yet: S8 passes the policy states.
                self.rows =
                    Some(scan.map(|facts| self.model.update(&facts, &[], cq::timefmt::now())));
                self.rows_at = Some((now, cq::timefmt::local_hhmm(cq::timefmt::now())));
            }
            if self.read_at.is_none_or(|t| t.elapsed() >= REFRESH) {
                self.refresh();
                self.review.tick();
            }
            ctx.request_repaint_after(REFRESH);
        }

        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
            egui::CentralPanel::default_margins().show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Test toast").clicked() {
                        self.show_toast();
                    }
                    if let Some(t) = &self.toast {
                        ui.label(t);
                    }
                });
                self.review.banner(ui);
                ui.separator();
                if self.review.is_open() {
                    self.review.panel(ui);
                    return;
                }
                ui.heading("Names with a member record");
                ui.label("A watcher without a member record is not listed.");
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
                            ui.label("No member records in the queue root.");
                        }
                    }
                    Some(Ok(listing)) => {
                        let rows = &listing.rows;
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            egui::Grid::new("watchers").striped(true).show(ui, |ui| {
                                for row in rows {
                                    ui.label(&row.name);
                                    ui.colored_label(colour(row.state), row.state.as_str())
                                        .on_hover_text(&row.line);
                                    ui.end_row();
                                }
                            });
                        });
                    }
                }
            });
        }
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
        match state {
            State::Status(status::State::Running) => egui::Color32::from_rgb(0x2e, 0xa0, 0x43),
            State::Status(status::State::Asleep) => egui::Color32::from_rgb(0x80, 0x80, 0x80),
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
