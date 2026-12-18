//! The tray icon and its menu, as pure rules: the icon's level (the worst
//! state of any row), its colour and its pixels, the menu's heading and
//! count lines, and the tooltip. The tray (`ui/tray.rs`) only shows what
//! these say, so they are tested here on every platform.
//!
//! The level comes from each state's role, as in the list (owner decision
//! Q2 (a), cq-top's meanings): `bad` over `warn` over `ok`, and PAUSE is
//! `bad`. `ok`, `warn` and `bad` also each have their own shape, so they
//! never rest on colour alone: amber's `ok` and `warn` have the same
//! colour. Quiet has the shape of `ok` and differs by colour only.

use cq::theme::{Palette, Role};

use crate::list;
use crate::model::{Listing, Owner, Row, State};
use crate::owned::Owned;
use crate::policy;

/// The longest tooltip, in characters. Windows keeps 127.
pub const TOOLTIP_MAX: usize = 127;
/// The most names a count line shows; the rest are counted.
pub const NAMES_SHOWN: usize = 3;

/// How the icon looks: the worst state of any row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// No rows, every row stopped, or no scan yet: nothing runs and
    /// nothing is wrong. A grey disc.
    Quiet,
    /// Every row runs or sleeps. A filled disc.
    Ok,
    /// A row starts, stops, or waits to restart. A ring.
    Warn,
    /// A row fails, is stale or held elsewhere, PAUSE is on, or the root
    /// cannot be read. A disc with a bar through it.
    Bad,
}

impl Level {
    /// The level of a role: `info` (asleep) counts as `ok`, and `dim`
    /// (stopped) as quiet.
    pub fn of(role: Role) -> Level {
        match role {
            Role::Bad => Level::Bad,
            Role::Warn => Level::Warn,
            Role::Ok | Role::Info => Level::Ok,
            _ => Level::Quiet,
        }
    }

    /// The role whose colour the icon takes.
    pub fn role(self) -> Role {
        match self {
            Level::Quiet => Role::Dim,
            Level::Ok => Role::Ok,
            Level::Warn => Role::Warn,
            Level::Bad => Role::Bad,
        }
    }
}

/// The worst level of `states`; `Bad` when PAUSE is on.
pub fn worst(states: impl IntoIterator<Item = State>, paused: bool) -> Level {
    let rows = states
        .into_iter()
        .map(|s| Level::of(list::role(s)))
        .max()
        .unwrap_or(Level::Quiet);
    if paused { Level::Bad } else { rows }
}

/// The icon's colour for `level` in `palette`: the role's solid colour.
/// `dark` says whether the window is dark, for `Color::Default`.
pub fn colour(palette: &Palette, level: Level, dark: bool) -> cq::theme::Rgb {
    let default = if dark { (242, 242, 242) } else { (12, 12, 12) };
    palette.paint(level.role()).solid(default)
}

/// Whether the taskbar is dark, from `SystemUsesLightTheme` under
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`:
/// 0 is dark, any other value light. With no value (Windows before 10
/// 1903) the taskbar is dark. The taskbar follows this "Windows mode", not
/// the apps' light or dark mode, which the window follows.
pub fn taskbar_dark(system_uses_light_theme: Option<u32>) -> bool {
    system_uses_light_theme.is_none_or(|v| v == 0)
}

/// The taskbar's colour in the light and the dark Windows mode, about as
/// Windows 11 paints it, for the icon's contrast.
pub const LIGHT_TASKBAR: cq::theme::Rgb = (243, 243, 243);
pub const DARK_TASKBAR: cq::theme::Rgb = (32, 32, 32);
/// The least contrast of the icon on the taskbar, as for a graphic.
pub const ICON_CONTRAST: f64 = 3.0;

/// The icon's colour for `level` in the theme `palette`, on a taskbar that
/// is dark or not. It follows the taskbar, not the window: a light window
/// may sit over a dark taskbar. On a dark taskbar each theme keeps its
/// own hues (classic its dark ones). On a light taskbar every theme takes
/// classic's light hues: amber's and neon's bright colours almost vanish
/// on it (about 1.2:1 to 1.7:1), and darkening them would make amber's
/// quiet and ok the same colour. Either way, a colour below
/// `ICON_CONTRAST` on the taskbar is moved away from it until it reaches it.
pub fn icon_colour(palette: Palette, level: Level, taskbar_dark: bool) -> cq::theme::Rgb {
    let (palette, back) = if taskbar_dark {
        (palette.resolve(true), DARK_TASKBAR)
    } else {
        (cq::theme::CLASSIC_LIGHT, LIGHT_TASKBAR)
    };
    readable(colour(&palette, level, taskbar_dark), back)
}

/// `c`, moved step by step to white on a dark `back` or to black on a
/// light one, until it has `ICON_CONTRAST` on `back`.
fn readable(c: cq::theme::Rgb, back: cq::theme::Rgb) -> cq::theme::Rgb {
    let to: f32 = if back.0 > 127 { 0.0 } else { 255.0 };
    let mut out = c;
    for step in 1..=20 {
        if cq::theme::contrast(out, back) >= ICON_CONTRAST {
            break;
        }
        let t = step as f32 / 20.0;
        let m = |v: u8| (v as f32 + (to - v as f32) * t).round() as u8;
        out = (m(c.0), m(c.1), m(c.2));
    }
    out
}

/// The icon as `size` by `size` RGBA pixels, in `colour`, on a clear
/// background: a filled disc for `Ok` and `Quiet`, a ring for `Warn`, and
/// a disc with a bar through it for `Bad`.
pub fn pixels(level: Level, colour: cq::theme::Rgb, size: u32) -> Vec<u8> {
    let r = size as f32 / 2.0;
    let outer = r - 1.0;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 + 0.5 - r, y as f32 + 0.5 - r);
            let d2 = dx * dx + dy * dy;
            let disc = d2 <= outer * outer;
            let inside = match level {
                Level::Quiet | Level::Ok => disc,
                Level::Warn => disc && d2 >= (outer * 0.5) * (outer * 0.5),
                Level::Bad => disc && !(dy.abs() <= outer * 0.18 && dx.abs() <= outer * 0.6),
            };
            let (cr, cg, cb) = colour;
            rgba.extend_from_slice(&if inside {
                [cr, cg, cb, 0xff]
            } else {
                [0, 0, 0, 0]
            });
        }
    }
    rgba
}

/// The menu's heading: the app's name and both versions.
pub fn heading() -> String {
    format!(
        "cq watchers · cq-tray {} · cq {}",
        env!("CARGO_PKG_VERSION"),
        cq::record::VERSION
    )
}

/// What the tray shows after a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub level: Level,
    /// The menu's count lines, shown as disabled items.
    pub lines: Vec<String>,
    pub tooltip: String,
}

/// One state word and the rows in it.
struct Count<'a> {
    word: &'static str,
    role: Role,
    rows: Vec<&'a Row>,
}

/// The summary of the last scan. `rows` is `None` before the first scan
/// ends. `owned` gives an owned row's state now, as in the list. `old`
/// says the status reader has stopped and no scan has come back since:
/// the rows may be out of date, so the icon is `bad` and the first line
/// says why, above the old counts.
pub fn summary(
    rows: Option<&Result<Listing, String>>,
    owned: impl Fn(&str) -> Option<policy::State>,
    old: bool,
) -> Summary {
    let mut s = scanned(rows, owned);
    if old {
        s.level = Level::Bad;
        s.lines.insert(0, "The status reader stopped".to_owned());
        s.tooltip = "cq: the status reader stopped".to_owned();
    }
    s
}

/// The summary of the rows as they were read.
fn scanned(
    rows: Option<&Result<Listing, String>>,
    owned: impl Fn(&str) -> Option<policy::State>,
) -> Summary {
    let listing = match rows {
        None => {
            return Summary {
                level: Level::Quiet,
                lines: vec!["Reading the queue root…".to_owned()],
                tooltip: "cq: reading the queue root".to_owned(),
            };
        }
        Some(Err(_)) => {
            return Summary {
                level: Level::Bad,
                lines: vec!["Cannot read the queue root".to_owned()],
                tooltip: "cq: cannot read the queue root".to_owned(),
            };
        }
        Some(Ok(listing)) => listing,
    };
    let shown = list::shown(&listing.rows, list::Filter::All, owned);
    let level = worst(shown.iter().map(|s| s.state), listing.paused);

    let mut counts: Vec<Count> = Vec::new();
    for s in &shown {
        let word = s.state.as_str();
        match counts.iter_mut().find(|c| c.word == word) {
            Some(c) => c.rows.push(s.row),
            None => counts.push(Count {
                word,
                role: list::role(s.state),
                rows: vec![s.row],
            }),
        }
    }
    counts.sort_by_key(|c| (rank(c.role), c.word));

    let mut lines = Vec::new();
    let mut heads = Vec::new();
    if listing.paused {
        lines.push("PAUSE is on".to_owned());
        heads.push("PAUSE on".to_owned());
    }
    for c in &counts {
        let head = format!("{} {}", c.rows.len(), c.word);
        // Only rows that need the owner are named.
        lines.push(if matches!(c.role, Role::Bad | Role::Warn) {
            format!("{head}: {}", names(&c.rows))
        } else {
            head.clone()
        });
        heads.push(head);
    }
    if shown.is_empty() {
        lines.push("No watchers yet".to_owned());
        heads.push("no watchers".to_owned());
    }
    Summary {
        level,
        lines,
        tooltip: tooltip(&heads),
    }
}

/// The order of the count lines: as wireframe 1, running first, then
/// what needs the owner, worst first, then the quiet rows.
fn rank(role: Role) -> u8 {
    match role {
        Role::Ok => 0,
        Role::Info => 1,
        Role::Bad => 2,
        Role::Warn => 3,
        _ => 4,
    }
}

/// The names of a count line, at most `NAMES_SHOWN`. A row the app does
/// not own shows its mode, as "lead (inbox)": the app cannot start it.
fn names(rows: &[&Row]) -> String {
    let mut out: Vec<String> = rows
        .iter()
        .take(NAMES_SHOWN)
        .map(|r| match r.owner {
            Owner::App => r.name.clone(),
            Owner::Session | Owner::Other => format!("{} ({})", r.name, r.mode.as_str()),
        })
        .collect();
    if rows.len() > NAMES_SHOWN {
        out.push(format!("{} more", rows.len() - NAMES_SHOWN));
    }
    out.join(", ")
}

/// "cq: 6 running, 1 failing", cut to `TOOLTIP_MAX` characters.
fn tooltip(heads: &[String]) -> String {
    let text = format!("cq: {}", heads.join(", "));
    if text.chars().count() <= TOOLTIP_MAX {
        return text;
    }
    let mut cut: String = text.chars().take(TOOLTIP_MAX - 1).collect();
    cut.push('…');
    cut
}

/// Whether **Restart failing watchers** restarts an owned row in this
/// state: the states the list shows as failing (`failing`, `stopped
/// (error)`, `gave up`). `held elsewhere` is left to **Take over**.
pub fn is_failing(state: policy::State) -> bool {
    list::kind(State::Owned(state)) == Some(cq::theme::Kind::Failing)
}

/// The owned names that **Restart failing watchers** restarts: failing,
/// with **Restart now** on. The item is on if this is not empty.
pub fn failing(owned: &Owned) -> Vec<String> {
    owned
        .names()
        .into_iter()
        .filter(|n| owned.state(n).is_some_and(is_failing) && owned.buttons(n).restart)
        .collect()
}

/// The owned names that **Stop all owned watchers** stops: those with
/// **Stop** on. The item is on if this is not empty.
pub fn stoppable(owned: &Owned) -> Vec<String> {
    owned
        .names()
        .into_iter()
        .filter(|n| owned.buttons(n).stop)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind as RowKind;
    use cq::members::Mode;
    use cq::status;
    use cq::theme::{AMBER, CLASSIC_LIGHT};
    use policy::{Reason, State as P};
    use std::time::Instant;

    fn row(name: &str, owner: Owner, mode: Mode, state: State) -> Row {
        Row {
            name: name.to_owned(),
            owner,
            kind: RowKind::of(mode),
            mode,
            state,
            went_stale: None,
            line: String::new(),
            heartbeat_age: None,
            pid: None,
            version: None,
            outdated: false,
            folder: None,
            exits: Vec::new(),
        }
    }

    fn listing(rows: Vec<Row>, paused: bool) -> Result<Listing, String> {
        Ok(Listing {
            rows,
            unreadable: 0,
            resume_grace: false,
            paused,
        })
    }

    const RUNNING: State = State::Status(status::State::Running);
    const STOPPED: State = State::Status(status::State::Stopped);
    const ASLEEP: State = State::Status(status::State::Asleep);

    fn none(_: &str) -> Option<policy::State> {
        None
    }

    #[test]
    fn worst_is_bad_over_warn_over_ok_and_pause_is_bad() {
        let now = Instant::now();
        assert_eq!(worst([], false), Level::Quiet);
        assert_eq!(worst([STOPPED], false), Level::Quiet);
        assert_eq!(worst([STOPPED, ASLEEP], false), Level::Ok);
        assert_eq!(worst([RUNNING, ASLEEP], false), Level::Ok);
        let backoff = State::Owned(P::Backoff { at: now });
        assert_eq!(worst([RUNNING, backoff], false), Level::Warn);
        assert_eq!(worst([backoff, State::Stale, RUNNING], false), Level::Bad);
        let error = State::Owned(P::Stopped(Reason::Error));
        assert_eq!(worst([RUNNING, error], false), Level::Bad);
        // PAUSE is `bad` (Q2 (a), as cq-top), also with no rows.
        assert_eq!(worst([RUNNING], true), Level::Bad);
        assert_eq!(worst([], true), Level::Bad);
        assert_eq!(Level::Bad.role(), cq::theme::Kind::Paused.role());
    }

    #[test]
    fn counts_and_tooltip_follow_wireframe_1() {
        let now = Instant::now();
        let mut rows: Vec<Row> = (1..=6)
            .map(|i| row(&format!("w{i}"), Owner::App, Mode::Codex, RUNNING))
            .collect();
        rows.push(row("worker-a-codex", Owner::App, Mode::Codex, RUNNING));
        rows.push(row("lead", Owner::Session, Mode::Inbox, State::Stale));
        // The owned row's state now comes from the policy.
        let owned = |name: &str| match name {
            "worker-a-codex" => Some(P::Failing { at: now }),
            n if n.starts_with('w') => Some(P::Running { since: now }),
            _ => None,
        };
        let s = summary(Some(&listing(rows, false)), owned, false);
        assert_eq!(s.level, Level::Bad);
        assert_eq!(
            s.lines,
            [
                "6 running",
                "1 failing: worker-a-codex",
                "1 stale: lead (inbox)"
            ]
        );
        assert_eq!(s.tooltip, "cq: 6 running, 1 failing, 1 stale");
    }

    #[test]
    fn counts_order_and_cut_names() {
        let now = Instant::now();
        let rows = vec![
            row("a", Owner::Other, Mode::Codex, STOPPED),
            row("b", Owner::Session, Mode::Monitor, ASLEEP),
            row("c", Owner::App, Mode::Codex, RUNNING),
            row("d", Owner::App, Mode::Codex, RUNNING),
            row("e", Owner::App, Mode::Codex, RUNNING),
            row("f", Owner::App, Mode::Codex, RUNNING),
            row("g", Owner::App, Mode::Codex, RUNNING),
        ];
        let owned = |name: &str| match name {
            "g" => Some(P::Starting),
            _ => Some(P::Backoff { at: now }),
        };
        let s = summary(Some(&listing(rows, true)), owned, false);
        assert_eq!(s.level, Level::Bad);
        assert_eq!(
            s.lines,
            [
                "PAUSE is on",
                "1 asleep",
                "4 backoff: c, d, e, 1 more",
                "1 starting: g",
                "1 stopped",
            ]
        );
        assert_eq!(
            s.tooltip,
            "cq: PAUSE on, 1 asleep, 4 backoff, 1 starting, 1 stopped"
        );
    }

    #[test]
    fn before_a_scan_on_an_error_and_with_no_rows() {
        let s = summary(None, none, false);
        assert_eq!(s.level, Level::Quiet);
        assert_eq!(s.lines, ["Reading the queue root…"]);
        assert_eq!(s.tooltip, "cq: reading the queue root");
        let s = summary(Some(&Err("gone".to_owned())), none, false);
        assert_eq!(s.level, Level::Bad);
        assert_eq!(s.tooltip, "cq: cannot read the queue root");
        let s = summary(Some(&listing(Vec::new(), false)), none, false);
        assert_eq!(s.level, Level::Quiet);
        assert_eq!(s.lines, ["No watchers yet"]);
        assert_eq!(s.tooltip, "cq: no watchers");
    }

    #[test]
    fn a_stopped_reader_makes_old_rows_bad() {
        let rows = vec![row("a", Owner::Other, Mode::Codex, RUNNING)];
        let s = summary(Some(&listing(rows, false)), none, true);
        assert_eq!(s.level, Level::Bad);
        assert_eq!(s.lines, ["The status reader stopped", "1 running"]);
        assert_eq!(s.tooltip, "cq: the status reader stopped");
        // Also before any scan has come back.
        let s = summary(None, none, true);
        assert_eq!(s.level, Level::Bad);
        assert_eq!(s.lines[0], "The status reader stopped");
    }

    #[test]
    fn a_long_tooltip_is_cut() {
        let heads: Vec<String> = (0..40).map(|i| format!("{i} word")).collect();
        let t = tooltip(&heads);
        assert_eq!(t.chars().count(), TOOLTIP_MAX);
        assert!(t.ends_with('…'));
    }

    #[test]
    fn failing_is_the_list_s_failing() {
        let now = Instant::now();
        assert!(is_failing(P::Failing { at: now }));
        assert!(is_failing(P::Stopped(Reason::Error)));
        assert!(is_failing(P::Stopped(Reason::GaveUp)));
        assert!(!is_failing(P::Stopped(Reason::Owner)));
        assert!(!is_failing(P::HeldElsewhere));
        assert!(!is_failing(P::Backoff { at: now }));
        // With no entries, both bulk items are off.
        assert!(failing(&Owned::new()).is_empty());
        assert!(stoppable(&Owned::new()).is_empty());
    }

    #[test]
    fn ok_warn_and_bad_have_their_own_shapes_so_amber_ok_and_warn_differ() {
        let size = 32;
        let at = |px: &[u8], x: u32, y: u32| {
            let i = ((y * size + x) * 4) as usize;
            [px[i], px[i + 1], px[i + 2], px[i + 3]]
        };
        let ok = pixels(Level::Ok, colour(&AMBER, Level::Ok, true), size);
        let warn = pixels(Level::Warn, colour(&AMBER, Level::Warn, true), size);
        let bad = pixels(Level::Bad, colour(&AMBER, Level::Bad, true), size);
        assert_eq!(ok.len(), (size * size * 4) as usize);
        // Same colour in amber, different shapes.
        assert_eq!(
            colour(&AMBER, Level::Ok, true),
            colour(&AMBER, Level::Warn, true)
        );
        assert_ne!(ok, warn);
        // Corners are clear; the centre is filled only for `ok`.
        assert_eq!(at(&ok, 0, 0)[3], 0);
        assert_eq!(at(&ok, 16, 16), [255, 176, 0, 255]);
        assert_eq!(at(&warn, 16, 16)[3], 0);
        assert_eq!(at(&warn, 16, 2)[3], 255);
        assert_eq!(at(&bad, 16, 16)[3], 0);
        assert_eq!(at(&bad, 16, 4)[3], 255);
        // Quiet has the shape of `ok`; only the colour differs.
        let quiet = pixels(Level::Quiet, (1, 2, 3), size);
        let ok_shape = pixels(Level::Ok, (1, 2, 3), size);
        assert_eq!(quiet, ok_shape);
        // Classic on a light window: the role's own hues.
        assert_eq!(colour(&CLASSIC_LIGHT, Level::Bad, false), (197, 15, 31));
        assert_eq!(colour(&CLASSIC_LIGHT, Level::Quiet, false), (96, 96, 96));
    }

    #[test]
    fn the_taskbar_is_dark_unless_windows_mode_is_light() {
        assert!(taskbar_dark(Some(0)));
        assert!(!taskbar_dark(Some(1)));
        assert!(!taskbar_dark(Some(7)));
        // No value: Windows before 10 1903, whose taskbar is dark.
        assert!(taskbar_dark(None));
    }

    #[test]
    fn icon_colours_follow_the_taskbar_not_the_window() {
        use cq::theme::{CLASSIC, CLASSIC_DARK, NEON};
        // Classic takes the taskbar's palette, whatever the window shows.
        for level in [Level::Quiet, Level::Ok, Level::Warn, Level::Bad] {
            assert_eq!(
                icon_colour(CLASSIC, level, true),
                colour(&CLASSIC_DARK, level, true)
            );
            assert_eq!(
                icon_colour(CLASSIC, level, false),
                colour(&CLASSIC_LIGHT, level, false)
            );
        }
        assert_eq!(icon_colour(CLASSIC, Level::Bad, false), (197, 15, 31));
        assert_eq!(icon_colour(CLASSIC, Level::Bad, true), (255, 100, 110));
        // On a dark taskbar, amber and neon keep their own hues; on a
        // light one, they take classic's light hues.
        assert_eq!(icon_colour(AMBER, Level::Ok, true), (255, 176, 0));
        assert_eq!(icon_colour(NEON, Level::Ok, true), (57, 255, 160));
        for palette in [AMBER, NEON] {
            for level in [Level::Quiet, Level::Ok, Level::Warn, Level::Bad] {
                assert_eq!(
                    icon_colour(palette, level, false),
                    icon_colour(CLASSIC, level, false)
                );
            }
        }
    }

    #[test]
    fn every_icon_reads_on_both_taskbars() {
        use cq::theme::{CLASSIC, NEON};
        let levels = [Level::Quiet, Level::Ok, Level::Warn, Level::Bad];
        for palette in [CLASSIC, AMBER, NEON] {
            for (dark, back) in [(true, DARK_TASKBAR), (false, LIGHT_TASKBAR)] {
                for level in levels {
                    let c = icon_colour(palette, level, dark);
                    let ratio = cq::theme::contrast(c, back);
                    assert!(
                        ratio >= ICON_CONTRAST,
                        "{} {level:?} dark {dark}: {c:?} {ratio:.2}",
                        palette.name
                    );
                }
                // Quiet and ok share a shape, so their colours differ.
                assert_ne!(
                    icon_colour(palette, Level::Quiet, dark),
                    icon_colour(palette, Level::Ok, dark),
                    "{} dark {dark}",
                    palette.name
                );
            }
        }
    }
}
