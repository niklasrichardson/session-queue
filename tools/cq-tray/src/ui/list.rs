//! The main window's parts (wireframe 2): the header, the banners, the
//! toolbar, the watcher table and the legend. The rules (filter, order,
//! cell words, colour roles, empty states) are in `cq_tray::list`; this
//! only draws them. The detail panel is in `detail.rs`.

use std::path::Path;

use cq::theme::{Ink, Palette, Rgb, Role};
use cq_tray::list::{self, Empty, Filter, Shown};
use cq_tray::model::Owner;
use cq_tray::owned::{Buttons, Owned};
use eframe::egui::{self, Color32, RichText};

/// A button the owner pressed on an owned row.
pub enum Press {
    Start,
    Stop,
    Restart,
    /// Asks "Stop the other watcher for NAME?" first.
    TakeOver,
}

/// What the owner did in the table.
pub enum Clicked {
    /// A click on a row's name: it becomes the selected row.
    Select(String),
    Press(String, Press),
}

/// The theme's roles as the window's colours. Classic follows the
/// window's light or dark look (owner decision Q1 (a)); amber and neon
/// keep their own dark background (`ui::settings::visuals`).
pub struct Look {
    palette: Palette,
    /// The window's own text and background colours, which a theme's
    /// `Default` stands for.
    fg: Rgb,
    bg: Rgb,
}

impl Look {
    /// `palette` is the theme's, before `Palette::resolve`.
    pub fn new(visuals: &egui::Visuals, palette: Palette) -> Look {
        Look {
            palette: palette.resolve(visuals.dark_mode),
            fg: rgb(visuals.text_color()),
            bg: rgb(visuals.panel_fill),
        }
    }

    pub fn ink(&self, role: Role) -> Ink {
        self.palette.paint(role).ink(self.fg, self.bg)
    }

    /// `text` in the role's colours.
    pub fn text(&self, text: impl Into<String>, role: Role) -> RichText {
        let ink = self.ink(role);
        let mut t = RichText::new(text).color(color(ink.fg));
        if let Some(bg) = ink.bg {
            t = t.background_color(color(bg));
        }
        if ink.bold {
            t = t.strong();
        }
        if ink.underline {
            t = t.underline();
        }
        if ink.italic {
            t = t.italics();
        }
        t
    }
}

pub fn rgb(c: Color32) -> Rgb {
    (c.r(), c.g(), c.b())
}

pub fn color((r, g, b): Rgb) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// "cq watchers", the root path, the versions and **Settings**; under it,
/// the config line. True if **Settings** was clicked.
pub fn header(ui: &mut egui::Ui, look: &Look, root: &str, config: &str) -> bool {
    let mut settings = false;
    ui.horizontal(|ui| {
        ui.heading("cq watchers");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            settings = ui.button("Settings").clicked();
            ui.label(look.text(
                format!(
                    "cq-tray {} · cq {}",
                    env!("CARGO_PKG_VERSION"),
                    cq::record::VERSION
                ),
                Role::Dim,
            ));
        });
    });
    ui.label(look.text(format!("Root: {root}"), Role::Dim));
    if !config.is_empty() {
        ui.label(look.text(config, Role::Dim));
    }
    settings
}

/// A banner: one line in the role's colour, in a frame, with an optional
/// button. True if the button was clicked.
pub fn banner(
    ui: &mut egui::Ui,
    look: &Look,
    role: Role,
    text: &str,
    button: Option<&str>,
) -> bool {
    let mut clicked = false;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(look.text(text, role));
            if let Some(b) = button {
                clicked = ui.button(b).clicked();
            }
        });
    });
    clicked
}

/// The filter and **Start all auto-start**. True if that button was
/// clicked.
pub fn toolbar(ui: &mut egui::Ui, filter: &mut Filter, start_all: bool) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("filter")
            .selected_text(format!("Filter: {}", filter.label()))
            .show_ui(ui, |ui| {
                for f in Filter::ALL {
                    ui.selectable_value(filter, f, f.label());
                }
            });
        clicked = ui
            .add_enabled(start_all, egui::Button::new("Start all auto-start"))
            .on_hover_text("Start each auto-start watcher of the config that is not running.")
            .on_disabled_hover_text("No auto-start watcher can start now.")
            .clicked();
    });
    clicked
}

/// A button of the "no config" state.
pub enum NoConfigAct {
    /// **Open config folder**.
    OpenFolder,
    /// **Import** the script's `watchers.json` from the queue root.
    Import,
}

/// "No watchers config yet", with **Open config folder** and **Import**.
/// `import_from` is the script's config, if there is a queue root and an
/// settings folder.
pub fn no_config(ui: &mut egui::Ui, import_from: Option<&Path>) -> Option<NoConfigAct> {
    let mut act = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(Empty::NoConfig.text());
        if ui.button("Open config folder").clicked() {
            act = Some(NoConfigAct::OpenFolder);
        }
        let hover = match import_from {
            Some(p) => format!(
                "Read start-watchers.ps1's config, {}, once, and write it as this app's watchers.toml. Nothing starts until you accept it.",
                p.display()
            ),
            None => String::new(),
        };
        if ui
            .add_enabled(import_from.is_some(), egui::Button::new("Import"))
            .on_hover_text(hover)
            .on_disabled_hover_text("Import needs the queue root and the settings folder.")
            .clicked()
        {
            act = Some(NoConfigAct::Import);
        }
    });
    act
}

/// The list area's state in place of the table, with the "no config"
/// state's buttons. See `no_config`.
pub fn empty(
    ui: &mut egui::Ui,
    look: &Look,
    empty: &Empty,
    import_from: Option<&Path>,
) -> Option<NoConfigAct> {
    let mut act = None;
    ui.add_space(8.0);
    match empty {
        Empty::Error(e) => {
            ui.label(look.text(e, Role::Bad));
        }
        Empty::NoConfig => act = no_config(ui, import_from),
        Empty::NoRows => {
            ui.horizontal_wrapped(|ui| {
                ui.label(empty.text());
                ui.hyperlink_to("How to set up watchers", list::WATCHERS_DOC);
            });
        }
        Empty::Reading | Empty::Filtered => {
            ui.label(look.text(empty.text(), Role::Dim));
        }
    }
    act
}

/// The table: Name, Kind, Owner, State, Heartbeat, Mode, Last exit,
/// Actions. `confirming` is true while the **Take over** confirm is open.
pub fn table(
    ui: &mut egui::Ui,
    look: &Look,
    rows: &[Shown],
    owned: &Owned,
    confirming: bool,
    selected: Option<&str>,
) -> Option<Clicked> {
    let mut clicked = None;
    egui::ScrollArea::vertical()
        .auto_shrink([false, true])
        .show(ui, |ui| {
            egui::Grid::new("watchers")
                .striped(true)
                .spacing([16.0, 6.0])
                .show(ui, |ui| {
                    for title in [
                        "Name",
                        "Kind",
                        "Owner",
                        "State",
                        "Heartbeat",
                        "Mode",
                        "Last exit",
                        "Actions",
                    ] {
                        ui.label(RichText::new(title).strong());
                    }
                    ui.end_row();
                    for s in rows {
                        let row = s.row;
                        if ui
                            .selectable_label(selected == Some(row.name.as_str()), &row.name)
                            .clicked()
                        {
                            clicked = Some(Clicked::Select(row.name.clone()));
                        }
                        ui.label(row.kind.as_str());
                        ui.label(row.owner.as_str());
                        let state = ui.label(look.text(s.state.as_str(), list::role(s.state)));
                        let hover = hover(row, owned);
                        if !hover.is_empty() {
                            state.on_hover_text(hover);
                        }
                        ui.label(list::heartbeat(row.heartbeat_age));
                        ui.label(RichText::new(row.mode.as_str()).monospace());
                        ui.label(list::last_exit(row.last_exit(), cq::timefmt::local_hhmm));
                        if row.owner == Owner::App && owned.contains(&row.name) {
                            let on = list::row_buttons(owned.buttons(&row.name), confirming);
                            if let Some(p) = buttons(ui, on) {
                                clicked = Some(Clicked::Press(row.name.clone(), p));
                            }
                        } else {
                            ui.label(look.text(list::hint(row.owner, s.state), Role::Dim));
                        }
                        ui.end_row();
                    }
                });
        });
    clicked
}

/// The State cell's hover: why the last start failed, the last exit's
/// `cq` line, or the `cq status` line.
fn hover(row: &cq_tray::model::Row, owned: &Owned) -> String {
    if let Some(e) = owned.start_error(&row.name) {
        return format!("Could not start: {e}");
    }
    if let Some(line) = owned.last_exit(&row.name).and_then(|x| x.line.as_ref()) {
        return line.clone();
    }
    row.line.clone()
}

/// An owned row's buttons; the one pressed, if any.
pub fn buttons(ui: &mut egui::Ui, on: Buttons) -> Option<Press> {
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
            .on_hover_text("Stop the watcher that holds this name elsewhere, and start this one.")
            .clicked()
        {
            pressed = Some(Press::TakeOver);
        }
    });
    pressed
}

/// Each state's word in its colour.
pub fn legend(ui: &mut egui::Ui, look: &Look) {
    ui.horizontal_wrapped(|ui| {
        for (word, role) in list::legend() {
            ui.label(look.text(word, role));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use cq::theme;

    /// Every state colour, and the dim hints, read at 4.5:1 or more on
    /// the window's panel colour: egui's own in its dark and its light
    /// look for classic, and the theme's own for amber and neon. Their
    /// `dim` is cq-top's own colour, kept so a state looks the same in
    /// both tools: 3:1 or more (amber's is 4.2:1), as for large text.
    #[test]
    fn state_colours_read_on_the_window_panel() {
        use cq_tray::settings::Theme;
        let looks = [
            (egui::Visuals::dark(), Theme::Classic),
            (egui::Visuals::light(), Theme::Classic),
            (
                super::super::settings::visuals(Theme::Amber).unwrap(),
                Theme::Amber,
            ),
            (
                super::super::settings::visuals(Theme::Neon).unwrap(),
                Theme::Neon,
            ),
        ];
        for (visuals, theme) in looks {
            let look = Look::new(&visuals, theme.palette());
            let panel = rgb(visuals.panel_fill);
            let roles = theme::Kind::ALL
                .map(theme::Kind::role)
                .into_iter()
                .chain(list::legend().into_iter().map(|(_, role)| role))
                .chain([Role::Dim]);
            for role in roles {
                let ink = look.ink(role);
                let back = ink.bg.unwrap_or(panel);
                let ratio = theme::contrast(ink.fg, back);
                let least = if role == Role::Dim && theme != Theme::Classic {
                    3.0
                } else {
                    4.5
                };
                assert!(
                    ratio >= least,
                    "{theme:?} {role:?} on {panel:?} (dark: {}): {ratio:.2}",
                    visuals.dark_mode
                );
            }
        }
    }
}
