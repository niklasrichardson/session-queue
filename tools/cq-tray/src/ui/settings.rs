//! The Settings panel (wireframe 5), from the window's **Settings** and the
//! tray menu: **Start at Windows logon**, the toast switches and the stale
//! seconds, the theme, **Send test notification**, and the config file
//! with **Review**, **Open folder** and **Import**. The rules are in
//! `cq_tray::settings`; the Run value is written in `registry.rs`.
//!
//! Each change is saved to `tray.toml` at once; the app picks it up
//! from `settings()`. The switch for logon shows the Run value as read
//! back from the registry after each change, never what was asked for.

use std::path::PathBuf;

use cq::theme::Role;
use cq_tray::appdir::AppDir;
use cq_tray::settings::{self, RunValue, STALE_MAX_S, STALE_MIN_S, Settings, Stored, Theme};
use eframe::egui;

use super::list::{Look, color};
use super::review::Review;
use crate::registry;

/// A button in the panel that the app carries out.
pub enum Act {
    /// **Send test notification**.
    TestToast,
    /// **Review**: open the Review panel.
    Review,
    /// **Open folder**: the config folder in Explorer.
    OpenFolder,
    /// **Import** the script's `watchers.json` from the queue root.
    Import,
}

pub struct SettingsPanel {
    open: bool,
    /// `tray.toml`, or `None` without a settings folder.
    path: Option<PathBuf>,
    stored: Stored,
    /// The Run value as last read back: `Ok(None)` when there is none.
    run_value: Result<Option<RunValue>, String>,
    /// `CQ_CONFIG_DIR` is set.
    config_dir: bool,
    /// What the last change did, if it failed.
    error: Option<String>,
    /// The stale seconds while they are dragged or typed; saved when the
    /// edit ends.
    stale_draft: Option<u64>,
}

impl SettingsPanel {
    /// Read `tray.toml` in `dir`, if there is a settings folder.
    pub fn new(dir: Option<&AppDir>) -> SettingsPanel {
        let path = dir.map(AppDir::settings);
        let stored = match &path {
            Some(p) => Stored::load(p),
            None => Stored::defaults(Some(
                "no settings folder, so they cannot be saved".to_owned(),
            )),
        };
        SettingsPanel {
            open: false,
            path,
            stored,
            run_value: Ok(None),
            config_dir: std::env::var_os(cq::settings_dir::ENV).is_some_and(|v| !v.is_empty()),
            error: None,
            stale_draft: None,
        }
    }

    /// The settings in use.
    pub fn settings(&self) -> Settings {
        self.stored.settings
    }

    /// Why `tray.toml` cannot be used, if it cannot. The window shows
    /// it as a banner; meanwhile the last good settings stay in use (the
    /// defaults, if the file was never good).
    pub fn file_error(&self) -> Option<&str> {
        self.stored.error.as_deref()
    }

    /// Which settings are in use while `file_error` is set.
    pub fn in_use(&self) -> &'static str {
        self.stored.in_use()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Open the panel: read `tray.toml` and the Run value again, so
    /// a hand edit or a change made outside the app shows.
    pub fn open(&mut self) {
        self.open = true;
        self.error = None;
        self.stale_draft = None;
        if let Some(p) = &self.path {
            self.stored.reload(p);
        }
        self.read_run_value();
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    fn read_run_value(&mut self) {
        self.run_value =
            registry::run_value().map_err(|e| format!("Cannot read the Run value: {e}"));
    }

    /// Save `next`, if it differs from the settings in use.
    fn save(&mut self, next: Settings) {
        if next == self.stored.settings {
            return;
        }
        let Some(path) = &self.path else {
            return;
        };
        self.error = self.stored.save(path, next).err();
    }

    /// The panel, in place of the list. `review` gives the config's state.
    pub fn panel(
        &mut self,
        ui: &mut egui::Ui,
        look: &Look,
        review: &Review,
        toast: Option<&str>,
    ) -> Option<Act> {
        let mut act = None;
        let mut next = self.stored.settings;
        ui.horizontal(|ui| {
            ui.heading("Settings");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").clicked() {
                    self.open = false;
                }
            });
        });
        if let Some(e) = &self.stored.error {
            let text = format!("{e}. Until it is fixed, {}.", self.stored.in_use());
            ui.label(look.text(text, Role::Bad));
        }
        if let Some(e) = &self.error {
            ui.label(look.text(e, Role::Bad));
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(4.0);
            ui.strong("General");
            self.logon(ui, look, review.is_accepted());

            ui.add_space(8.0);
            ui.strong("Theme");
            ui.horizontal(|ui| {
                for t in Theme::ALL {
                    ui.radio_value(&mut next.theme, t, t.name());
                }
            });
            ui.label(look.text(
                "Classic follows the Windows light or dark mode. The tray icon follows the taskbar.",
                Role::Dim,
            ));

            ui.add_space(8.0);
            ui.strong("Notifications");
            ui.checkbox(
                &mut next.toast_owned,
                "Owned watcher failing, stopped on an error, gave up, or held elsewhere",
            );
            ui.checkbox(&mut next.toast_stale, "Inbox watcher stale");
            ui.horizontal(|ui| {
                ui.label("A watcher the app does not own is stale when stopped with no heartbeat for over");
                let mut stale = self.stale_draft.unwrap_or(next.stale_after_s);
                let r = ui.add(
                    egui::DragValue::new(&mut stale)
                        .range(STALE_MIN_S..=STALE_MAX_S)
                        .suffix(" s"),
                );
                // Saved when the drag or the typing ends, not at each step.
                if r.drag_stopped()
                    || r.lost_focus()
                    || (r.changed() && !r.dragged() && !r.has_focus())
                {
                    next.stale_after_s = stale;
                    self.stale_draft = None;
                } else if r.dragged() || r.has_focus() {
                    self.stale_draft = Some(stale);
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Send test notification").clicked() {
                    act = Some(Act::TestToast);
                }
                if let Some(t) = toast {
                    ui.label(look.text(t, Role::Dim));
                }
            });

            ui.add_space(8.0);
            ui.strong("Config file");
            match review.dir() {
                Some(dir) => {
                    ui.label(format!("File: {}", dir.watchers().display()));
                    let state = if review.is_accepted() {
                        "Accepted."
                    } else if review.change_waits() {
                        "A change waits: nothing from it starts until you accept it."
                    } else if review.no_config() {
                        "No watchers config yet."
                    } else {
                        "Reading the watchers config…"
                    };
                    ui.label(state);
                }
                None => {
                    ui.label(look.text("No settings folder.", Role::Bad));
                }
            }
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(review.change_waits(), egui::Button::new("Review"))
                    .on_hover_text("Show the change, with Accept and Revert.")
                    .clicked()
                {
                    act = Some(Act::Review);
                }
                if ui
                    .add_enabled(review.dir().is_some(), egui::Button::new("Open folder"))
                    .clicked()
                {
                    act = Some(Act::OpenFolder);
                }
                let hover = match review.import_from() {
                    Some(p) => format!(
                        "Read start-watchers.ps1's config, {}, once, and write it as watchers.toml here. If watchers.toml is there, you are asked first and the old file is kept. Nothing starts until you accept it.",
                        p.display()
                    ),
                    None => String::new(),
                };
                if ui
                    .add_enabled(review.can_import(), egui::Button::new("Import"))
                    .on_hover_text(hover)
                    .on_disabled_hover_text("Import needs the queue root and the settings folder.")
                    .clicked()
                {
                    act = Some(Act::Import);
                }
            });
            if let Some(p) = &self.path {
                ui.label(look.text(format!("Settings file: {}", p.display()), Role::Dim));
            }
        });
        self.save(next);
        act
    }

    /// **Start at Windows logon**: the switch, as read back, and why it
    /// cannot be turned on, if it cannot.
    fn logon(&mut self, ui: &mut egui::Ui, look: &Look, accepted: bool) {
        let exe = std::env::current_exe().ok();
        let switch = settings::logon_switch(
            self.run_value
                .as_ref()
                .map(Option::as_ref)
                .map_err(String::as_str),
            exe.as_deref(),
            accepted,
            self.config_dir,
            std::env::var_os(cq::root::ENV_ROOT).is_some_and(|v| !v.is_empty()),
        );
        let mut wanted = switch.on;
        let r = ui.add_enabled(
            switch.enabled,
            egui::Checkbox::new(&mut wanted, "Start at Windows logon"),
        );
        if r.changed() && wanted != switch.on {
            self.error = registry::set_start_at_logon(wanted).err();
            self.read_run_value();
        }
        for (role, text) in switch.notes {
            ui.label(look.text(text, role));
        }
    }
}

/// The window's look for `theme`: `None` for classic, which keeps egui's
/// own light or dark look by the Windows setting. Amber and neon get a
/// dark look on their own background, in their own text colour.
pub fn visuals(theme: Theme) -> Option<egui::Visuals> {
    let palette = theme.palette();
    if theme == Theme::Classic {
        return None;
    }
    let mut v = egui::Visuals::dark();
    let bg = palette.bg.rgb(super::list::rgb(v.panel_fill));
    let text = palette.text.fg.rgb(super::list::rgb(v.text_color()));
    let dim = palette.dim.fg.rgb(text);
    let (bg_c, text_c) = (color(bg), color(text));
    v.override_text_color = Some(text_c);
    v.panel_fill = bg_c;
    v.window_fill = bg_c;
    v.extreme_bg_color = color(mix(bg, (0, 0, 0), 0.4));
    v.faint_bg_color = color(mix(bg, text, 0.05));
    v.code_bg_color = color(mix(bg, text, 0.1));
    v.text_edit_bg_color = Some(color(mix(bg, (0, 0, 0), 0.4)));
    v.hyperlink_color = color(palette.info.fg.rgb(text));
    v.selection.bg_fill = color(mix(bg, text, 0.35));
    v.selection.stroke.color = text_c;
    v.window_stroke.color = color(dim);
    let w = &mut v.widgets;
    for (state, fill) in [
        (&mut w.noninteractive, 0.0),
        (&mut w.inactive, 0.15),
        (&mut w.hovered, 0.25),
        (&mut w.active, 0.35),
        (&mut w.open, 0.2),
    ] {
        state.fg_stroke.color = text_c;
        let f = color(mix(bg, text, fill));
        state.bg_fill = f;
        state.weak_bg_fill = f;
    }
    w.noninteractive.bg_stroke.color = color(mix(bg, dim, 0.6));
    w.hovered.bg_stroke.color = color(dim);
    w.active.bg_stroke.color = text_c;
    Some(v)
}

/// `a` moved `t` of the way to `b`.
fn mix(a: cq::theme::Rgb, b: cq::theme::Rgb, t: f32) -> cq::theme::Rgb {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// Give the window the look of `theme`.
pub fn apply(ctx: &egui::Context, theme: Theme) {
    match visuals(theme) {
        None => {
            ctx.set_visuals_of(egui::Theme::Dark, egui::Visuals::dark());
            ctx.set_visuals_of(egui::Theme::Light, egui::Visuals::light());
            ctx.set_theme(egui::ThemePreference::System);
        }
        Some(v) => {
            ctx.set_visuals_of(egui::Theme::Dark, v);
            ctx.set_theme(egui::ThemePreference::Dark);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Color32;

    #[test]
    fn amber_and_neon_paint_the_window_with_their_own_colours() {
        assert!(visuals(Theme::Classic).is_none());
        for theme in [Theme::Amber, Theme::Neon] {
            let v = visuals(theme).unwrap();
            let p = theme.palette();
            assert!(v.dark_mode);
            assert_eq!(
                Some(super::super::list::rgb(v.panel_fill)),
                match p.bg {
                    cq::theme::Color::Rgb(r, g, b) => Some((r, g, b)),
                    _ => None,
                }
            );
            assert_ne!(v.text_color(), Color32::PLACEHOLDER);
        }
    }

    #[test]
    fn mix_moves_between_two_colours() {
        assert_eq!(mix((0, 0, 0), (200, 100, 50), 0.0), (0, 0, 0));
        assert_eq!(mix((0, 0, 0), (200, 100, 50), 1.0), (200, 100, 50));
        assert_eq!(mix((0, 0, 0), (200, 100, 50), 0.5), (100, 50, 25));
    }
}
