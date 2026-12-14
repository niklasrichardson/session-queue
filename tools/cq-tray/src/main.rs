//! cq-tray, phase 0 spike (issue #63): a tray icon with a menu, a window
//! that lists watcher names with their `cq status` state, and one test
//! toast. It proves that the tray, the egui window loop and a toast work
//! together on Windows. It only reads the queue root, through the `cq`
//! library; it never starts, stops or takes over a watcher.

// No console window in a release build.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> eframe::Result {
    tray::run()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("cq-tray runs on Windows only for now");
    std::process::exit(1);
}

#[cfg(windows)]
mod tray {
    use std::sync::mpsc::{self, Receiver};
    use std::time::{Duration, Instant};

    use cq::Root;
    use cq::status::{self, State};
    use eframe::egui;
    use tauri_winrt_notification::Toast;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    /// How often the window reads the queue root again.
    const REFRESH: Duration = Duration::from_secs(5);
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

    /// One watcher name and its state.
    struct Row {
        name: String,
        state: State,
        line: String,
    }

    struct App {
        /// Dropping it removes the icon.
        _tray: TrayIcon,
        asks: Receiver<Ask>,
        /// The rows, or why the root could not be read.
        rows: Result<Vec<Row>, String>,
        read_at: Option<Instant>,
        /// Set by Quit, so that the close is not turned into a hide.
        quitting: bool,
        /// The result of the last test toast.
        toast: Option<String>,
    }

    pub fn run() -> eframe::Result {
        let options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_title("cq")
                .with_inner_size([560.0, 360.0]),
            ..Default::default()
        };
        eframe::run_native(
            "cq-tray",
            options,
            Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx)?))),
        )
    }

    impl App {
        /// Build the tray icon on the event loop's thread, which runs the
        /// Win32 message loop the icon needs.
        fn new(ctx: &egui::Context) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
            let open = MenuItem::new("Open", true, None);
            let toast = MenuItem::new("Test toast", true, None);
            let quit = MenuItem::new("Quit", true, None);
            let menu = Menu::with_items(&[&open, &toast, &quit])?;
            let tray = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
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

            Ok(Self {
                _tray: tray,
                asks,
                rows: Ok(Vec::new()),
                read_at: None,
                quitting: false,
                toast: None,
            })
        }

        /// Read every member name's state from the queue root.
        fn refresh(&mut self) {
            self.read_at = Some(Instant::now());
            self.rows = Root::open().map_err(|e| e.to_string()).map(|root| {
                let mut names: Vec<String> = cq::members::members(&root)
                    .into_iter()
                    .map(|(_, n)| n)
                    .collect();
                names.sort();
                names.dedup();
                names
                    .into_iter()
                    .map(|name| {
                        let s = status::read(&root, &name);
                        Row {
                            name,
                            state: s.state,
                            line: s.line,
                        }
                    })
                    .collect()
            });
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
            if self.read_at.is_none_or(|t| t.elapsed() >= REFRESH) {
                self.refresh();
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
                ui.separator();
                match &self.rows {
                    Err(e) => {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                    Ok(rows) if rows.is_empty() => {
                        ui.label("No watcher names in the queue root.");
                    }
                    Ok(rows) => {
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

    fn colour(state: State) -> egui::Color32 {
        match state {
            State::Running => egui::Color32::from_rgb(0x2e, 0xa0, 0x43),
            State::Stopped => egui::Color32::from_rgb(0xd0, 0x3b, 0x3b),
            State::Asleep => egui::Color32::from_rgb(0x80, 0x80, 0x80),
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
