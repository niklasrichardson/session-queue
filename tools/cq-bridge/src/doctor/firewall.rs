//! Whether the firewall of this computer lets the other computers in, and
//! nobody else. It only reads, without administrator rights, so it cannot
//! always know. Then it says so.

// Only Windows has such rules, but the tests of their text run everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
mod windows;

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use cq::check::Report;

use super::{Facts, REPAIR, for_shell, program, rules_of};
use crate::files::Files;
use windows::Rule;

const ID: &str = "firewall";
/// The tool of macOS for its own firewall.
const MAC_TOOL: &str = "/usr/libexec/ApplicationFirewall/socketfilterfw";
/// More rules than this get one line together.
const MAX: usize = 5;

/// What could be read.
pub enum Found {
    #[cfg_attr(not(windows), allow(dead_code))]
    Windows(Box<Windows>),
    /// What the tool prints about the firewall, and about this program.
    Mac { state: String, app: String },
    /// Why nothing was read.
    Unknown(String),
}

pub struct Windows {
    pub rules: Vec<Rule>,
    pub profiles: Vec<Profile>,
    /// There are rules of an organisation, which were not read.
    pub has_policy: bool,
    /// Firewalls of other makers that are on.
    pub others: Vec<String>,
    /// The kinds of the networks that this computer is in now. Empty when
    /// Windows does not say it.
    pub connected: Vec<&'static str>,
}

/// It can change what Windows itself shares there, so the person decides.
const CHANGE_KIND: &str = "To change the kind of a network that you trust, for example your own at home: Settings > Network & internet, then the properties of the network, Private network. Windows can share more with others in a private network";

impl Windows {
    fn is_in(&self, kind: &str) -> bool {
        self.connected.is_empty() || self.connected.contains(&kind)
    }

    /// The kind that a rule for the bridge is for. Never Public: in such a
    /// network are computers that nobody here knows.
    fn wanted_kind(&self) -> &'static str {
        match &self.connected[..] {
            ["Domain"] => "Domain",
            _ => "Private",
        }
    }

    fn how_to_change_network(&self) -> String {
        format!(
            "the network of the bridge must be {}: Get-NetConnectionProfile in PowerShell shows the kind of each. {CHANGE_KIND}",
            self.wanted_kind()
        )
    }

    /// What goes after the command for a rule, because a rule for the other
    /// kind of network has no effect.
    fn network_too(&self) -> String {
        if self.connected == [self.wanted_kind()] {
            return String::new();
        }
        let now = match &self.connected[..] {
            [] => String::new(),
            all => format!(
                "This computer is in a network of the kind {} now. ",
                all.join(" and ")
            ),
        };
        let change = self.how_to_change_network();
        format!(". {now}For this rule, {change}")
    }
}

/// The settings for one kind of network.
pub struct Profile {
    pub name: &'static str,
    pub is_on: bool,
    /// Also what a rule lets in is blocked.
    pub blocks_all: bool,
    /// What no rule names is let in.
    pub lets_in: bool,
}

impl Found {
    pub fn read(exe: Option<&Path>) -> Self {
        if cfg!(windows) {
            return windows::read();
        }
        if !cfg!(target_os = "macos") {
            return Self::Unknown("this system has no firewall that cq-bridge can read".to_owned());
        }
        let Some(exe) = exe.and_then(Path::to_str) else {
            return Self::Unknown("the path of this program is not known".to_owned());
        };
        let ask = |args: &[&str]| program::output(Path::new(MAC_TOOL), args);
        match (ask(&["--getglobalstate"]), ask(&["--getappblocked", exe])) {
            (Ok(state), Ok(app)) => Self::Mac { state, app },
            (Err(why), _) | (_, Err(why)) => Self::Unknown(format!("{MAC_TOOL}: {why}")),
        }
    }
}

/// Who must get in, and where.
pub struct Need {
    port: u16,
    /// From the first address to the last one.
    from: Vec<(IpAddr, IpAddr)>,
    /// The same as PowerShell and a person write it.
    words: Vec<String>,
    exe: Option<PathBuf>,
}

impl Need {
    /// `None` when nothing is in force: an address that only waits for
    /// `accept` gets no rule.
    fn of(files: &Files, exe: Option<&Path>) -> Option<Self> {
        let rules = files.in_force.as_ref()?;
        let mut from = Vec::new();
        let mut words = Vec::new();
        for computer in rules.computers.values() {
            let addresses = computer.addresses.iter().filter(|a| !a.is_loopback());
            for ip in addresses.map(|a| a.ip()) {
                from.push((ip, ip));
                words.push(ip.to_string());
            }
            for subnet in computer.allow_from.iter().filter(|s| !s.is_loopback()) {
                let (net, len) = subnet.parts();
                from.push(windows::range(net, len));
                words.push(subnet.to_string());
            }
        }
        words.sort();
        words.dedup();
        Some(Self {
            port: rules.listen.port,
            from,
            words,
            exe: exe.map(Path::to_owned),
        })
    }

    fn by_hand(&self) -> String {
        format!(
            "check by hand that the firewall lets in TCP port {} from {} only",
            self.port,
            self.words.join(", ")
        )
    }
}

pub fn check(r: &mut Report, files: &Files, facts: &Facts) {
    let mut listens = rules_of(files).flat_map(|r| &r.listen.addresses).peekable();
    if listens.peek().is_some() && listens.all(|a| a.is_loopback()) {
        r.ok(
            ID,
            None,
            "no other computer can reach the bridge, because it listens for this computer only",
        );
        return;
    }
    let Some(need) = Need::of(files, facts.exe.as_deref()) else {
        r.warn(
            ID,
            None,
            "the firewall was not checked, because nothing is in force, so there is nobody to let in",
            REPAIR,
        );
        return;
    };
    if need.from.is_empty() {
        r.warn(
            ID,
            None,
            "the firewall was not checked, because no other computer is in force",
            "register the other computer and run cq-bridge accept, then run cq-bridge doctor again",
        );
        return;
    }
    match &facts.firewall {
        Found::Unknown(why) => r.warn(
            ID,
            None,
            format!("could not read the firewall rules: {why}"),
            need.by_hand(),
        ),
        Found::Mac { state, app } => on_mac(r, &need, state, app),
        Found::Windows(w) => on_windows(r, &need, w),
    }
}

fn on_mac(r: &mut Report, need: &Need, state: &str, app: &str) {
    let app = app.to_lowercase();
    let exe = need.exe.as_deref().unwrap_or(Path::new("cq-bridge"));
    let exe = for_shell(&exe.to_string_lossy());
    let allow = format!("sudo {MAC_TOOL} --add {exe}, then sudo {MAC_TOOL} --unblockapp {exe}");
    if state.contains("State = 0") {
        r.warn(
            ID,
            None,
            "the firewall of macOS is off, so every computer in the network can reach the port. The bridge itself answers only the listed addresses",
            format!("turn it on in System Settings > Network > Firewall, and let cq-bridge through: {allow}"),
        );
    } else if state.contains("State = 2") {
        r.warn(
            ID,
            None,
            "the firewall of macOS blocks all incoming connections",
            format!("in System Settings > Network > Firewall > Options, turn off only \"Block all incoming connections\". Then: {allow}"),
        );
    } else if !state.contains("State = 1") {
        r.warn(
            ID,
            None,
            "could not read the firewall rules: macOS gave an answer that cq-bridge does not know",
            need.by_hand(),
        );
    } else if app.contains("permitted") {
        r.ok(
            ID,
            None,
            "the firewall of macOS lets cq-bridge through. It cannot limit that to some addresses; the bridge itself does",
        );
    } else if app.contains("blocked") {
        r.warn(ID, None, "the firewall of macOS blocks cq-bridge", allow);
    } else if app.contains("not part of") {
        r.warn(
            ID,
            None,
            "the firewall of macOS has no entry for cq-bridge, so it can block it or ask you",
            allow,
        );
    } else {
        r.warn(
            ID,
            None,
            "could not read what the firewall of macOS does with cq-bridge",
            need.by_hand(),
        );
    }
}

fn on_windows(r: &mut Report, need: &Need, w: &Windows) {
    let mut is_known = true;
    for name in &w.others {
        is_known = false;
        r.warn(
            ID,
            Some(name),
            "is registered as a firewall on this computer, and could not be read",
            format!("if it is in use: {}, in its own settings", need.by_hand()),
        );
    }
    if w.has_policy {
        is_known = false;
        r.warn(
            ID,
            Some("group policy"),
            "an organisation sets firewall rules on this computer, and those were not read",
            need.by_hand(),
        );
    }
    let ours: Vec<&Rule> = w
        .rules
        .iter()
        .filter(|rule| rule.is_about(need.port, need.exe.as_deref()))
        .collect();
    // Only where the firewall is on does a rule have a meaning.
    let on: Vec<&Profile> = w.profiles.iter().filter(|p| p.is_on).collect();
    for profile in w.profiles.iter().filter(|p| !p.is_on || p.lets_in) {
        is_known = false;
        let what = if profile.is_on {
            "lets in everything that no rule blocks"
        } else {
            "is off"
        };
        r.warn(
            ID,
            Some(profile.name),
            format!("the Windows firewall {what}, in networks of the kind {}. The bridge itself answers only the listed addresses", profile.name),
            "if no other firewall is in use, put it back to its defaults for this kind of network, in Windows Security > Firewall & network protection",
        );
    }
    // What is not known of a rule can let in others too.
    let is_wide = |rule: &&&Rule| {
        rule.allows
            && (!rule.is_sure || rule.is_wider(&need.from))
            && on.iter().any(|p| rule.is_for(p.name))
    };
    let wide: Vec<&&Rule> = ours.iter().filter(is_wide).collect();
    for rule in wide.iter().take(MAX) {
        let (detail, fix) = if rule.is_wider(&need.from) {
            (
                "lets in more than the listed addresses to port",
                rule.narrower(need, w),
            )
        } else {
            (
                "has conditions that cq-bridge does not know, so it is not certain who it lets in to port",
                format!(
                    "look at the rule: Get-NetFirewallRule -Name {} in PowerShell. Then {}",
                    quote(&rule.id),
                    need.by_hand()
                ),
            )
        };
        r.warn(
            ID,
            Some(&rule.name),
            format!("this rule of the Windows firewall {detail} {}", need.port),
            fix,
        );
    }
    if let Some(more) = wide.len().checked_sub(MAX + 1) {
        r.warn(
            ID,
            None,
            format!(
                "{} more rules let in more than the listed addresses, or it is not certain",
                more + 1
            ),
            "first change the rules that are named here, then run cq-bridge doctor again",
        );
    }
    is_known &= wide.is_empty();
    let allowing = |p: &Profile| -> bool {
        need.from.iter().all(|one| {
            let mut rules = ours
                .iter()
                .filter(|r| r.allows && r.is_sure && r.is_for(p.name));
            rules.any(|r| r.has(*one))
        })
    };
    let blocking = |p: &Profile| {
        let mut rules = ours.iter().filter(|r| !r.allows && r.is_for(p.name));
        rules.find(|r| need.from.iter().any(|one| r.touches(*one)))
    };
    // The networks that it is in now. Without an answer, each can be the one.
    let now: Vec<&Profile> = on.iter().copied().filter(|p| w.is_in(p.name)).collect();
    if now.is_empty() {
        return;
    }
    let is_open =
        |p: &&Profile| !p.blocks_all && blocking(p).is_none() && (p.lets_in || allowing(p));
    let open: Vec<&str> = on.iter().copied().filter(is_open).map(|p| p.name).collect();
    let closed: Vec<&str> = now
        .iter()
        .filter(|p| !open.contains(&p.name))
        .map(|p| p.name)
        .collect();
    let kind = w.wanted_kind();
    if closed.is_empty() {
        // With a warning above, one more line would say that all is well.
        if is_known {
            let kinds: Vec<&str> = now.iter().map(|p| p.name).collect();
            r.ok(
                ID,
                None,
                format!(
                    "the Windows firewall lets in the listed addresses only, to port {}, in networks of the kind {}",
                    need.port,
                    kinds.join(" and ")
                ),
            );
        }
        return;
    }
    if !w.connected.is_empty() && open.contains(&kind) && !w.is_in(kind) {
        r.warn(
            ID,
            None,
            format!(
                "this computer is in a network of the kind {}, and the Windows firewall lets in the listed addresses only in networks of the kind {}. So no other computer can reach the bridge now",
                closed.join(" and "),
                open.join(" and ")
            ),
            w.how_to_change_network(),
        );
        return;
    }
    if closed.len() < now.len() {
        let what = if w.connected.is_empty() {
            "the kind of the network of this computer could not be read"
        } else {
            "this computer is in more than one network now"
        };
        r.warn(
            ID,
            None,
            format!(
                "the Windows firewall lets in the listed addresses to port {} in networks of the kind {}, but not of the kind {}, and {what}",
                need.port,
                open.join(" and "),
                closed.join(" and ")
            ),
            format!(
                "Get-NetConnectionProfile in PowerShell shows each network with its kind. The one between the computers must be {}. {}",
                open.join(" or "),
                CHANGE_KIND
            ),
        );
        return;
    }
    // Best the one where nothing else is in the way.
    let (allowed, others): (Vec<&Profile>, Vec<&Profile>) =
        now.iter().copied().partition(|p| allowing(p));
    let block = allowed
        .iter()
        .chain(&others)
        .filter(|p| !p.blocks_all)
        .find_map(|p| Some((p.name, blocking(p)?)));
    if let Some((kind, rule)) = block {
        r.warn(
            ID,
            Some(&rule.name),
            format!(
                "this rule of the Windows firewall blocks the bridge in networks of the kind {kind}"
            ),
            rule.no_block(need),
        );
    } else if !allowed.is_empty() || now.iter().all(|p| p.blocks_all) {
        r.warn(
            ID,
            None,
            "the Windows firewall blocks all incoming connections, also those that a rule lets in",
            "in Windows Security > Firewall & network protection, open the kind of your network and turn off only \"Block all incoming connections\"",
        );
    } else if wide
        .iter()
        .all(|rule| rule.is_sure && !rule.is_ours(need.port))
    {
        r.warn(
            ID,
            None,
            format!("no rule of the Windows firewall lets in all listed addresses to port {}", need.port),
            format!(
                "in PowerShell as administrator: New-NetFirewallRule -DisplayName cq-bridge -Direction Inbound -Action Allow -Protocol TCP -LocalPort {} -RemoteAddress {} -Profile {kind}{}",
                need.port,
                need.words.join(","),
                w.network_too()
            ),
        );
    }
}

/// For PowerShell.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

#[cfg(test)]
mod tests;
