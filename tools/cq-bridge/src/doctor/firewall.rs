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
    fn of(files: &Files, exe: Option<&Path>) -> Option<Self> {
        let rules = files.in_force.as_ref().or_else(|| rules_of(files).next())?;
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
    let Some(need) = Need::of(files, facts.exe.as_deref()) else {
        r.warn(
            ID,
            None,
            "the firewall was not checked, because no rules file can be read",
            REPAIR,
        );
        return;
    };
    let listens = rules_of(files).flat_map(|r| &r.listen.addresses);
    if listens.into_iter().all(|a| a.is_loopback()) {
        r.ok(
            ID,
            None,
            "no other computer can reach the bridge, because it listens for this computer only",
        );
        return;
    }
    if need.from.is_empty() {
        r.warn(
            ID,
            None,
            "the firewall was not checked, because no other computer is registered",
            "register the other computer, then run cq-bridge doctor again",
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
    let is_wide = |rule: &&&Rule| {
        rule.allows && rule.is_wider(&need.from) && on.iter().any(|p| rule.is_for(p.name))
    };
    let wide: Vec<&&Rule> = ours.iter().filter(is_wide).collect();
    for rule in wide.iter().take(MAX) {
        is_known = false;
        r.warn(
            ID,
            Some(&rule.name),
            format!(
                "this rule of the Windows firewall lets in more than the listed addresses to port {}",
                need.port
            ),
            rule.narrower(need),
        );
    }
    if let Some(more) = wide.len().checked_sub(MAX + 1) {
        r.warn(
            ID,
            None,
            format!(
                "{} more rules let in more than the listed addresses",
                more + 1
            ),
            "first change the rules that are named here, then run cq-bridge doctor again",
        );
    }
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
    let open: Vec<&&Profile> = on
        .iter()
        .filter(|p| !p.blocks_all && blocking(p).is_none() && (p.lets_in || allowing(p)))
        .collect();
    if !open.is_empty() {
        let kinds: Vec<&str> = open.iter().map(|p| p.name).collect();
        let kinds = kinds.join(" and ");
        // With a warning above, one more line would say that all is well.
        if is_known {
            r.ok(
                ID,
                None,
                format!(
                    "the Windows firewall lets in the listed addresses only, to port {}, in networks of the kind {kinds}",
                    need.port
                ),
            );
        }
        return;
    }
    if on.is_empty() {
        return;
    }
    // Best the one where nothing else is in the way.
    let (allowed, others): (Vec<&Profile>, Vec<&Profile>) =
        on.iter().copied().partition(|p| allowing(p));
    let block = allowed
        .iter()
        .chain(&others)
        .filter(|p| !p.blocks_all)
        .find_map(|p| Some((p.name, blocking(p)?)));
    if let Some((kind, rule)) = block {
        r.warn(
            ID,
            Some(&rule.name),
            format!("this rule of the Windows firewall blocks the bridge in networks of the kind {kind}"),
            format!("look at the rule first: Get-NetFirewallRule -Name {0} in PowerShell. If nothing else needs it, as administrator: Disable-NetFirewallRule -Name {0}. Then run cq-bridge doctor again, which shows how to make a rule for the listed addresses if there is none", quote(&rule.id)),
        );
    } else if !allowed.is_empty() || on.iter().all(|p| p.blocks_all) {
        r.warn(
            ID,
            None,
            "the Windows firewall blocks all incoming connections, also those that a rule lets in",
            "in Windows Security > Firewall & network protection, open the kind of your network and turn off only \"Block all incoming connections\"",
        );
    } else if let Some(rule) = ours.iter().find(|r| r.allows && !r.is_sure) {
        r.warn(
            ID,
            Some(&rule.name),
            "it is not certain that this rule of the Windows firewall lets the other computers in, because it has conditions that cq-bridge does not know",
            need.by_hand(),
        );
    } else if wide.is_empty() {
        r.warn(
            ID,
            None,
            format!("no rule of the Windows firewall lets in all listed addresses to port {}", need.port),
            format!(
                "in PowerShell as administrator: New-NetFirewallRule -DisplayName cq-bridge -Direction Inbound -Action Allow -Protocol TCP -LocalPort {} -RemoteAddress {} -Profile Private. The network must be Private: Get-NetConnectionProfile shows that",
                need.port,
                need.words.join(",")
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
