//! Colour roles shared by cq-top and cq-tray, so a state looks the same in both tools.
//!
//! A theme (`Palette`) gives each role (`Role`) a `Paint`: a colour, a background and the
//! bold, underline, italic and inverse flags. One table (`Kind::role`) says which role shows
//! each state. Each tool converts a `Paint` to its own type: cq-top to a `ratatui::Style`.
//! Borders, bar glyphs and gauges are not colours and stay in cq-top.

/// A terminal colour. The window converts it to its own colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    /// The terminal's own colour, or the window's in cq-tray.
    Default,
    Named(Named),
    /// One of the 256 terminal colours.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// The 16 named terminal colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Named {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    Gray,
    DarkGray,
    LightRed,
    LightGreen,
    LightYellow,
    LightBlue,
    LightMagenta,
    LightCyan,
    White,
}

/// How one role is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paint {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub underline: bool,
    pub italic: bool,
    /// Swaps the colour and the background.
    pub inverse: bool,
}

impl Paint {
    /// Default colours, no flags.
    pub const PLAIN: Paint = Paint {
        fg: Color::Default,
        bg: Color::Default,
        bold: false,
        underline: false,
        italic: false,
        inverse: false,
    };

    pub const fn fg(self, fg: Color) -> Paint {
        Paint { fg, ..self }
    }

    pub const fn bg(self, bg: Color) -> Paint {
        Paint { bg, ..self }
    }

    pub const fn bold(self) -> Paint {
        Paint { bold: true, ..self }
    }

    pub const fn underline(self) -> Paint {
        Paint {
            underline: true,
            ..self
        }
    }

    pub const fn italic(self) -> Paint {
        Paint {
            italic: true,
            ..self
        }
    }

    pub const fn inverse(self) -> Paint {
        Paint {
            inverse: true,
            ..self
        }
    }
}

/// What a colour means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Text,
    Dim,
    Accent,
    Ok,
    Warn,
    Bad,
    Info,
    Alt,
    /// Codex's share in cq-top's CPU and Memory graphs (Claude's is `Alt`).
    Codex,
    /// cq-top's context cell above its warning limit: orange in every theme.
    Hot,
    /// Header badge and the active tab.
    Head,
}

impl Role {
    pub const ALL: [Role; 11] = [
        Role::Text,
        Role::Dim,
        Role::Accent,
        Role::Ok,
        Role::Warn,
        Role::Bad,
        Role::Info,
        Role::Alt,
        Role::Codex,
        Role::Hot,
        Role::Head,
    ];
}

/// One theme: a `Paint` per role, and the background of the whole screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub name: &'static str,
    /// Painted over the whole screen; `Color::Default` keeps the terminal's own background.
    pub bg: Color,
    pub text: Paint,
    pub dim: Paint,
    pub accent: Paint,
    pub ok: Paint,
    pub warn: Paint,
    pub bad: Paint,
    pub info: Paint,
    pub alt: Paint,
    pub codex: Paint,
    pub hot: Paint,
    pub head: Paint,
}

impl Palette {
    pub const fn paint(&self, role: Role) -> Paint {
        match role {
            Role::Text => self.text,
            Role::Dim => self.dim,
            Role::Accent => self.accent,
            Role::Ok => self.ok,
            Role::Warn => self.warn,
            Role::Bad => self.bad,
            Role::Info => self.info,
            Role::Alt => self.alt,
            Role::Codex => self.codex,
            Role::Hot => self.hot,
            Role::Head => self.head,
        }
    }

    /// The paint for a state, through `Kind::role`.
    pub const fn kind(&self, kind: Kind) -> Paint {
        self.paint(kind.role())
    }
}

const fn fg(c: Color) -> Paint {
    Paint::PLAIN.fg(c)
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}

const AMBER_FG: Color = rgb(255, 176, 0);
const AMBER_DIM: Color = rgb(160, 104, 0);
const AMBER_PALE: Color = rgb(255, 222, 150);
const AMBER_BG: Color = rgb(18, 11, 0);
const NEON_BG: Color = rgb(13, 17, 33);
const NEON_PINK: Color = rgb(255, 64, 200);

/// Classic: the terminal's background, one colour per meaning.
pub const CLASSIC: Palette = Palette {
    name: "classic",
    bg: Color::Default,
    text: Paint::PLAIN,
    dim: fg(Color::Named(Named::DarkGray)),
    accent: Paint::PLAIN.bold(),
    ok: fg(Color::Named(Named::Green)),
    warn: fg(Color::Named(Named::Yellow)),
    bad: fg(Color::Named(Named::Red)),
    info: fg(Color::Named(Named::Cyan)),
    alt: fg(Color::Named(Named::Magenta)),
    codex: fg(Color::Named(Named::LightBlue)),
    hot: fg(Color::Indexed(208)),
    head: Paint::PLAIN.inverse(),
};

/// Amber: a single-phosphor terminal. One hue only, so meaning comes from weight, underline
/// and inverse video.
pub const AMBER: Palette = Palette {
    name: "amber",
    bg: AMBER_BG,
    text: fg(AMBER_FG),
    dim: fg(AMBER_DIM),
    accent: fg(AMBER_FG).bold(),
    ok: fg(AMBER_FG),
    warn: fg(AMBER_FG).bold(),
    bad: fg(AMBER_BG).bg(AMBER_FG).bold(),
    info: fg(AMBER_FG).underline(),
    alt: fg(AMBER_DIM).italic(),
    codex: fg(AMBER_PALE),
    hot: fg(rgb(255, 128, 0)).bold(),
    head: fg(AMBER_BG).bg(AMBER_FG).bold(),
};

/// Neon: truecolor on deep navy, glowing accents.
pub const NEON: Palette = Palette {
    name: "neon",
    bg: NEON_BG,
    text: fg(rgb(200, 210, 255)),
    dim: fg(rgb(86, 98, 140)),
    accent: fg(NEON_PINK).bold(),
    ok: fg(rgb(57, 255, 160)),
    warn: fg(rgb(255, 222, 64)),
    bad: fg(rgb(255, 72, 96)).bold(),
    info: fg(rgb(0, 224, 255)),
    alt: fg(rgb(184, 124, 255)),
    codex: fg(rgb(255, 150, 60)),
    hot: fg(rgb(255, 128, 0)),
    head: fg(NEON_BG).bg(NEON_PINK).bold(),
};

/// Every theme, in the order cq-top's `t` key goes through them. The first is the default.
pub const PALETTES: [Palette; 3] = [CLASSIC, AMBER, NEON];

/// A state that both tools show, such as a watcher's state or the queue's PAUSE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A live watcher, or the queue without PAUSE.
    Running,
    Starting,
    Asleep,
    /// Stopped by the owner.
    Stopped,
    Backoff,
    /// An overdue task, or a worker with one.
    Overdue,
    /// A watcher whose heartbeat is too old.
    Stale,
    Failing,
    NeedsReview,
    HeldElsewhere,
    /// The queue's `PAUSE` file exists.
    Paused,
}

impl Kind {
    pub const ALL: [Kind; 11] = [
        Kind::Running,
        Kind::Starting,
        Kind::Asleep,
        Kind::Stopped,
        Kind::Backoff,
        Kind::Overdue,
        Kind::Stale,
        Kind::Failing,
        Kind::NeedsReview,
        Kind::HeldElsewhere,
        Kind::Paused,
    ];

    /// The role that shows this state, in every theme and in both tools.
    pub const fn role(self) -> Role {
        match self {
            Kind::Running => Role::Ok,
            Kind::Asleep => Role::Info,
            Kind::Starting | Kind::Backoff | Kind::Overdue => Role::Warn,
            Kind::Stale
            | Kind::Failing
            | Kind::NeedsReview
            | Kind::HeldElsewhere
            | Kind::Paused => Role::Bad,
            Kind::Stopped => Role::Dim,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_follow_cq_top() {
        use Kind::*;
        let want = [
            (Running, Role::Ok),
            (Asleep, Role::Info),
            (Stale, Role::Bad),
            (Failing, Role::Bad),
            (NeedsReview, Role::Bad),
            (HeldElsewhere, Role::Bad),
            (Paused, Role::Bad),
            (Backoff, Role::Warn),
            (Overdue, Role::Warn),
            (Starting, Role::Warn),
            (Stopped, Role::Dim),
        ];
        assert_eq!(want.len(), Kind::ALL.len());
        for (kind, role) in want {
            assert_eq!(kind.role(), role, "{kind:?}");
        }
    }

    #[test]
    fn palettes_have_unique_names_and_classic_first() {
        assert_eq!(PALETTES[0].name, "classic");
        for (i, a) in PALETTES.iter().enumerate() {
            assert!(PALETTES[i + 1..].iter().all(|b| b.name != a.name));
        }
    }

    #[test]
    fn paint_reads_each_role() {
        let p = &NEON;
        assert_eq!(p.paint(Role::Head), p.head);
        assert_eq!(p.paint(Role::Hot), p.hot);
        assert_eq!(p.kind(Kind::Paused), p.bad);
        // Amber's `bad` is a filled tag: background set, no inverse flag.
        let filled = Paint::PLAIN.fg(AMBER_BG).bg(AMBER_FG).bold();
        assert_eq!(AMBER.bad, filled);
    }
}
