//! The tray icon and its menu (wireframe 1). `cq_tray::tray` says what
//! they show; this only builds them and changes what has changed. The
//! menu's handlers live in `main.rs`, which maps an item's ID to a `Pick`.
//!
//! Every change runs on the event loop's thread, which owns the icon.
//! Each changes an item in place (`set_text`, `set_enabled`), or inserts
//! and removes count lines, so the menu is never replaced while it shows.

use cq::theme::Rgb;
use cq_tray::tray::{self, Level, Summary};
use tray_icon::menu::{Menu, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

/// The tray icon's size in pixels.
const ICON_SIZE: u32 = 32;
/// Where the first count line sits: after the heading and a separator.
const COUNTS_AT: usize = 2;

/// A menu item the owner picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Open,
    RestartFailing,
    StartAll,
    StopAll,
    Settings,
    Quit,
}

/// The IDs of the items that act, for the menu's handler.
pub struct Ids {
    open: MenuId,
    restart_failing: MenuId,
    start_all: MenuId,
    stop_all: MenuId,
    settings: MenuId,
    quit: MenuId,
}

impl Ids {
    pub fn pick(&self, id: &MenuId) -> Option<Pick> {
        [
            (&self.open, Pick::Open),
            (&self.restart_failing, Pick::RestartFailing),
            (&self.start_all, Pick::StartAll),
            (&self.stop_all, Pick::StopAll),
            (&self.settings, Pick::Settings),
            (&self.quit, Pick::Quit),
        ]
        .into_iter()
        .find(|(i, _)| *i == id)
        .map(|(_, p)| p)
    }
}

/// Which acting items are on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Enabled {
    pub restart_failing: bool,
    pub start_all: bool,
    pub stop_all: bool,
    pub quit: bool,
}

pub struct Tray {
    /// Dropping it removes the icon.
    icon: TrayIcon,
    menu: Menu,
    counts: Vec<MenuItem>,
    restart_failing: MenuItem,
    start_all: MenuItem,
    stop_all: MenuItem,
    quit: MenuItem,
    /// What the icon, the tooltip and the items show now.
    drawn: Option<(Level, Rgb)>,
    tooltip: String,
    enabled: Option<Enabled>,
}

impl Tray {
    /// Build the icon and its menu; call it on the event loop's thread,
    /// which runs the Win32 message loop the icon needs. The count lines
    /// and the items' states come with the first `show`.
    pub fn new() -> Result<(Tray, Ids), Box<dyn std::error::Error + Send + Sync>> {
        let heading = MenuItem::new(tray::heading(), false, None);
        let reading = MenuItem::new("Reading the queue root…", false, None);
        let open = MenuItem::new("Open watcher list", true, None);
        let restart_failing = MenuItem::new("Restart failing watchers", false, None);
        let start_all = MenuItem::new("Start all auto-start", false, None);
        let stop_all = MenuItem::new("Stop all owned watchers", false, None);
        let settings = MenuItem::new("Settings", true, None);
        let quit = MenuItem::new("Quit (stops owned watchers)", true, None);
        let menu = Menu::with_items(&[
            &heading,
            &PredefinedMenuItem::separator(),
            &reading,
            &PredefinedMenuItem::separator(),
            &open,
            &restart_failing,
            &start_all,
            &stop_all,
            &PredefinedMenuItem::separator(),
            &settings,
            &quit,
        ])?;
        let level = Level::Quiet;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            // Left click opens the window; only right click shows the menu.
            .with_menu_on_left_click(false)
            .with_tooltip("cq: reading the queue root")
            .with_icon(icon(level, (128, 128, 128))?)
            .build()?;
        let ids = Ids {
            open: open.id().clone(),
            restart_failing: restart_failing.id().clone(),
            start_all: start_all.id().clone(),
            stop_all: stop_all.id().clone(),
            settings: settings.id().clone(),
            quit: quit.id().clone(),
        };
        Ok((
            Tray {
                icon,
                menu,
                counts: vec![reading],
                restart_failing,
                start_all,
                stop_all,
                quit,
                drawn: None,
                tooltip: String::new(),
                enabled: None,
            },
            ids,
        ))
    }

    /// Show `summary` with the icon in `colour`, and turn the items on or
    /// off. Only what changed is set. Returns the first error, if any.
    pub fn show(&mut self, summary: &Summary, colour: Rgb, enabled: Enabled) -> Result<(), String> {
        let mut error = None;
        if self.drawn != Some((summary.level, colour)) {
            match icon(summary.level, colour).map(|i| self.icon.set_icon(Some(i))) {
                Ok(Ok(())) => self.drawn = Some((summary.level, colour)),
                Ok(Err(e)) => error = Some(format!("Cannot set the tray icon: {e}")),
                Err(e) => error = Some(format!("Cannot make the tray icon: {e}")),
            }
        }
        if self.tooltip != summary.tooltip {
            match self.icon.set_tooltip(Some(&summary.tooltip)) {
                Ok(()) => self.tooltip = summary.tooltip.clone(),
                Err(e) => {
                    error.get_or_insert(format!("Cannot set the tray tooltip: {e}"));
                }
            }
        }
        if let Err(e) = self.counts(&summary.lines) {
            error.get_or_insert(format!("Cannot change the tray menu: {e}"));
        }
        if self.enabled != Some(enabled) {
            self.restart_failing.set_enabled(enabled.restart_failing);
            self.start_all.set_enabled(enabled.start_all);
            self.stop_all.set_enabled(enabled.stop_all);
            self.quit.set_enabled(enabled.quit);
            self.enabled = Some(enabled);
        }
        error.map_or(Ok(()), Err)
    }

    /// Set the count lines: the texts in place while their number stays
    /// the same, else new items in place of the old ones.
    fn counts(&mut self, lines: &[String]) -> tray_icon::menu::Result<()> {
        if self.counts.len() == lines.len() {
            for (item, line) in self.counts.iter().zip(lines) {
                if item.text() != *line {
                    item.set_text(line);
                }
            }
            return Ok(());
        }
        // Every old line goes and every new line comes, even after an
        // error, so the menu never keeps half of each.
        let mut result = Ok(());
        for item in self.counts.drain(..) {
            if let Err(e) = self.menu.remove(&item) {
                result = result.and(Err(e));
            }
        }
        // Each at the end of the lines in so far, so a failed insert
        // never pushes the next line among the actions.
        for line in lines {
            let item = MenuItem::new(line, false, None);
            match self.menu.insert(&item, COUNTS_AT + self.counts.len()) {
                Ok(()) => self.counts.push(item),
                Err(e) => result = result.and(Err(e)),
            }
        }
        result
    }
}

/// The icon of `level` in `colour`.
fn icon(level: Level, colour: Rgb) -> Result<Icon, tray_icon::BadIcon> {
    Icon::from_rgba(tray::pixels(level, colour, ICON_SIZE), ICON_SIZE, ICON_SIZE)
}
