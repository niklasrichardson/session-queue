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

/// A colour as red, green and blue.
pub type Rgb = (u8, u8, u8);

/// The 16 named colours, as Windows Terminal's default scheme (Campbell) shows them, in the
/// order of `Named`.
pub const ANSI: [Rgb; 16] = [
    (12, 12, 12),
    (197, 15, 31),
    (19, 161, 14),
    (193, 156, 0),
    (0, 55, 218),
    (136, 23, 152),
    (58, 150, 221),
    (204, 204, 204),
    (118, 118, 118),
    (231, 72, 86),
    (22, 198, 12),
    (249, 241, 165),
    (59, 120, 255),
    (180, 0, 158),
    (97, 214, 214),
    (242, 242, 242),
];

/// One of the 256 terminal colours: the 16 named ones, the 6x6x6 cube, then 24 greys.
pub const fn indexed(i: u8) -> Rgb {
    match i {
        0..=15 => ANSI[i as usize],
        16..=231 => {
            let i = i - 16;
            (step(i / 36), step(i / 6 % 6), step(i % 6))
        }
        _ => {
            let v = 8 + (i - 232) * 10;
            (v, v, v)
        }
    }
}

/// One level of the 256-colour cube.
const fn step(v: u8) -> u8 {
    if v == 0 { 0 } else { 55 + v * 40 }
}

impl Color {
    /// The colour as RGB; `default` stands for `Color::Default`.
    pub const fn rgb(self, default: Rgb) -> Rgb {
        match self {
            Color::Default => default,
            Color::Named(n) => ANSI[n as usize],
            Color::Indexed(i) => indexed(i),
            Color::Rgb(r, g, b) => (r, g, b),
        }
    }
}

/// The WCAG contrast ratio of two colours, from 1 (the same) to 21 (black on white). Text
/// needs at least 4.5.
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    fn lum((r, g, b): Rgb) -> f64 {
        let c = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * c(r) + 0.7152 * c(g) + 0.0722 * c(b)
    }
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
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

    /// The paint as solid colours, for a window. `fg` and `bg` are the window's own text and
    /// background colours, which `Color::Default` stands for. `inverse` swaps the two, also
    /// on `Default`/`Default` (classic `head`): the window's background on its text colour.
    pub const fn ink(self, fg: Rgb, bg: Rgb) -> Ink {
        let (front, back) = (self.fg.rgb(fg), self.bg.rgb(bg));
        let (fg, bg) = if self.inverse {
            (back, Some(front))
        } else {
            (
                front,
                match self.bg {
                    Color::Default => None,
                    c => Some(c.rgb(bg)),
                },
            )
        };
        Ink {
            fg,
            bg,
            bold: self.bold,
            underline: self.underline,
            italic: self.italic,
        }
    }

    /// The paint as one solid colour, for a mark with no text, such as the tray icon: the
    /// background when it is set (amber's `bad` is a filled tag), else the colour. `inverse`
    /// fills with the colour. `default` stands for `Color::Default`. Flags are lost, so two
    /// roles can give the same colour: amber's `ok` and `warn` differ only by bold.
    pub const fn solid(self, default: Rgb) -> Rgb {
        match (self.inverse, self.bg) {
            (false, Color::Default) | (true, _) => self.fg.rgb(default),
            (false, bg) => bg.rgb(default),
        }
    }
}

/// A `Paint` as a window draws it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ink {
    pub fg: Rgb,
    /// A filled background, as for amber's `bad`; `None` keeps the window's.
    pub bg: Option<Rgb>,
    pub bold: bool,
    pub underline: bool,
    pub italic: bool,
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

    /// The palette for a window with a light or dark background. Classic has no background
    /// of its own, so it becomes `CLASSIC_DARK` or `CLASSIC_LIGHT`; amber and neon keep their
    /// own dark background either way.
    pub fn resolve(self, dark: bool) -> Palette {
        match (self == CLASSIC, dark) {
            (true, true) => CLASSIC_DARK,
            (true, false) => CLASSIC_LIGHT,
            (false, _) => self,
        }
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

/// Classic on a dark window: cq-top's hues, lighter (mostly the light ANSI colours) so they
/// read on a dark grey window, where the terminal's red and dark grey do not. Not in
/// `PALETTES`, like `CLASSIC_LIGHT`.
pub const CLASSIC_DARK: Palette = Palette {
    name: "classic",
    bg: Color::Default,
    text: Paint::PLAIN,
    dim: fg(rgb(150, 150, 150)),
    accent: Paint::PLAIN.bold(),
    ok: fg(Color::Named(Named::LightGreen)),
    warn: fg(Color::Named(Named::LightYellow)),
    bad: fg(rgb(255, 100, 110)),
    info: fg(Color::Named(Named::LightCyan)),
    alt: fg(rgb(214, 112, 214)),
    codex: fg(rgb(110, 160, 255)),
    hot: fg(Color::Indexed(208)),
    head: Paint::PLAIN.inverse(),
};

/// Classic on a light window: cq-top's hues, darker so they read on white (dark yellow, not
/// yellow). Not in `PALETTES`, which cq-top pairs by index with its own themes;
/// `Palette::resolve` picks it.
pub const CLASSIC_LIGHT: Palette = Palette {
    name: "classic",
    bg: Color::Default,
    text: Paint::PLAIN,
    dim: fg(rgb(96, 96, 96)),
    accent: Paint::PLAIN.bold(),
    ok: fg(rgb(16, 124, 16)),
    warn: fg(rgb(138, 109, 0)),
    bad: fg(rgb(197, 15, 31)),
    info: fg(rgb(0, 122, 140)),
    alt: fg(rgb(136, 23, 152)),
    codex: fg(rgb(0, 55, 218)),
    hot: fg(rgb(179, 80, 0)),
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
    fn colours_resolve_to_rgb() {
        let default = (1, 2, 3);
        assert_eq!(Color::Default.rgb(default), default);
        assert_eq!(Color::Named(Named::Black).rgb(default), (12, 12, 12));
        assert_eq!(Color::Named(Named::White).rgb(default), (242, 242, 242));
        assert_eq!(Color::Indexed(9).rgb(default), ANSI[9]);
        // The cube: 16 is black, 208 is orange, 231 is white.
        assert_eq!(indexed(16), (0, 0, 0));
        assert_eq!(indexed(208), (255, 135, 0));
        assert_eq!(indexed(231), (255, 255, 255));
        // The greys.
        assert_eq!(indexed(232), (8, 8, 8));
        assert_eq!(indexed(255), (238, 238, 238));
        assert_eq!(Color::Rgb(4, 5, 6).rgb(default), (4, 5, 6));
    }

    #[test]
    fn ink_uses_the_window_colours_for_default_and_swaps_on_inverse() {
        let (fg, bg) = ((200, 200, 200), (20, 20, 20));
        let text = CLASSIC.text.ink(fg, bg);
        assert_eq!((text.fg, text.bg), (fg, None));
        // Classic `head` is inverse on Default/Default: a filled tag.
        let head = CLASSIC.head.ink(fg, bg);
        assert_eq!((head.fg, head.bg), (bg, Some(fg)));
        // Amber `bad` is filled by its own background, with no inverse flag.
        let bad = AMBER.bad.ink(fg, bg);
        assert_eq!(
            (bad.fg, bad.bg, bad.bold),
            ((18, 11, 0), Some((255, 176, 0)), true)
        );
        let info = AMBER.info.ink(fg, bg);
        assert!(info.underline && info.bg.is_none());
    }

    #[test]
    fn solid_takes_the_background_when_set_else_the_colour() {
        let default = (1, 2, 3);
        // Amber's `bad` is near-black on amber: the fill is amber.
        assert_eq!(AMBER.bad.solid(default), (255, 176, 0));
        assert_eq!(NEON.bad.solid(default), (255, 72, 96));
        assert_eq!(CLASSIC_LIGHT.ok.solid(default), (16, 124, 16));
        assert_eq!(CLASSIC.text.solid(default), default);
        // Classic `head` is inverse on Default/Default: filled with the colour.
        assert_eq!(CLASSIC.head.solid(default), default);
        // Amber's `ok` and `warn` differ only by bold, so the icon needs a shape too.
        assert_eq!(AMBER.ok.solid(default), AMBER.warn.solid(default));
    }

    #[test]
    fn classic_follows_a_light_window_and_the_others_keep_their_own() {
        assert_eq!(CLASSIC.resolve(true), CLASSIC_DARK);
        assert_eq!(CLASSIC.resolve(false), CLASSIC_LIGHT);
        assert_eq!(AMBER.resolve(true), AMBER);
        assert_eq!(AMBER.resolve(false), AMBER);
        assert_eq!(NEON.resolve(false), NEON);
        assert!(!PALETTES.contains(&CLASSIC_LIGHT));
        assert!(!PALETTES.contains(&CLASSIC_DARK));
    }

    #[test]
    fn contrast_follows_wcag() {
        assert!((contrast((0, 0, 0), (255, 255, 255)) - 21.0).abs() < 1e-9);
        assert_eq!(contrast((9, 9, 9), (9, 9, 9)), 1.0);
        assert_eq!(
            contrast((0, 0, 0), (200, 0, 0)),
            contrast((200, 0, 0), (0, 0, 0))
        );
    }

    #[test]
    fn classic_states_read_on_white_and_on_near_black() {
        for kind in Kind::ALL {
            let light = CLASSIC_LIGHT.kind(kind).fg.rgb((0, 0, 0));
            let ratio = contrast(light, (255, 255, 255));
            assert!(ratio >= 4.5, "light {kind:?}: {ratio:.2}");
            let dark = CLASSIC_DARK.kind(kind).fg.rgb((255, 255, 255));
            let ratio = contrast(dark, (12, 12, 12));
            assert!(ratio >= 4.5, "dark {kind:?}: {ratio:.2}");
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
