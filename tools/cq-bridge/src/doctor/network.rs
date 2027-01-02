//! The port of this computer and the connections with the others: from
//! `state.json` when a bridge runs, and else by a test of its own.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::Path;
use std::thread;

use cq::bridge::values::ComputerName;
use cq::check::Report;

use super::{REPAIR, Scope, nothing_in_force};
use crate::check::ACCEPT;
use crate::files::Files;
use crate::keys::KeyFile;
use crate::net::tls::Identity;
use crate::net::{self, Tested};
use crate::rules::{Computer, Rules};
use crate::state;
use crate::status::{self, Said, age, safe, words};
use crate::values::{Address, Fingerprint};

const PORT: &str = "listen.port";
const STATE: &str = "bridge.state";
const CONNECTION: &str = "computer.connection";
const REACHABLE: &str = "computer.reachable";
const FINGERPRINT: &str = "computer.fingerprint";
const KEY_EXCHANGE: &str = "computer.key-exchange";
const ACCEPTS_US: &str = "computer.accepts-us";
const CLOCK: &str = "computer.clock";

/// More is worth a look, in seconds.
const CLOCK_WARN: u64 = 60;
/// With more, control commands are refused (section 10).
const CLOCK_FAIL: u64 = 60 * 60;

const NOT_TESTED: &str =
    "the port and the other computers were not tested, because nothing is in force";
const SEE_ADDRESSES: &str = "do what the line about this address under This computer says";

/// One remote computer, and what this one is called there.
struct Other<'a> {
    name: &'a str,
    rules: &'a Computer,
    /// The name of this computer.
    own: &'a str,
    /// Those of this computer in the rules.
    listen: &'a [Address],
    fingerprint: Option<&'a str>,
}

// --- with a running bridge ---

pub fn running(r: &mut Report, at: &Path, said: &Said, files: &Files, scope: &Scope) {
    const RESTART: &str = "look at the last lines of bridge.log in the folder bridge of the queue root, stop that cq-bridge process and start it again: cq-bridge run";
    let state = match said {
        Ok(state) => state,
        Err(unknown) if unknown.is_new => {
            r.warn(
                STATE,
                None,
                "a bridge has just started, or it cannot write in the queue root: it has not said anything yet. So its port and the other computers were not checked",
                format!("wait 10 seconds, then run cq-bridge doctor again. If it says the same after a minute: {RESTART}"),
            );
            return;
        }
        Err(unknown) => {
            r.fail(
                STATE,
                None,
                format!("a bridge runs, but {}", safe(&unknown.why)),
                RESTART,
            );
            return;
        }
    };
    if let Some(why) = status::old(state) {
        r.fail(STATE, None, format!("a bridge runs, but {why}"), RESTART);
        return;
    }
    match &state.rules.problem {
        None => r.ok(
            STATE,
            None,
            format!(
                "a bridge runs for {} since {} ago, process {}. What follows is from it, and no test connection was made",
                at.display(),
                words(age(state.started)),
                state.pid
            ),
        ),
        Some(why) => r.fail(
            STATE,
            None,
            format!("a bridge runs, and nothing is in force in it: {}", safe(why)),
            REPAIR,
        ),
    }
    if state.listening.is_empty() {
        r.warn(PORT, None, "the bridge listens on no address", REPAIR);
    }
    for l in &state.listening {
        let place = place(&safe(&l.address), l.port);
        match &l.problem {
            None => r.ok(PORT, Some(&place), "the bridge listens there"),
            Some(why) => r.fail(
                PORT,
                Some(&place),
                format!("the bridge cannot listen there: {}", safe(why)),
                no_port(ErrorKind::Other, l.port, files),
            ),
        }
    }
    let Some(rules) = &files.in_force else {
        return;
    };
    for (name, computer) in &rules.computers {
        if !scope.has(name.as_str()) {
            continue;
        }
        let other = Other {
            name: name.as_str(),
            rules: computer,
            own: rules.name.as_str(),
            listen: &rules.listen.addresses,
            fingerprint: None,
        };
        match state.computers.get(name.as_str()) {
            Some(contacts) => other.contacts(r, contacts),
            None => r.warn(
                CONNECTION,
                Some(name.as_str()),
                "the running bridge does not know this computer",
                "wait a few seconds and run cq-bridge doctor again. If that does not help, start the bridge again",
            ),
        }
    }
    prepared_only(r, files, scope);
}

impl Other<'_> {
    fn contacts(&self, r: &mut Report, now: &state::Computer) {
        let subject = Some(self.name);
        let open = match (now.incoming, now.outgoing) {
            (true, true) => "connected, in both directions",
            (true, false) => "connected, by that computer",
            (false, true) => "connected, by this computer",
            (false, false) => {
                "no connection is open now, which is normal when there is nothing to send"
            }
        };
        match now.last_contact {
            Some(time) => r.ok(
                CONNECTION,
                subject,
                format!("{open}. The last contact was {} ago", words(age(time))),
            ),
            None => r.warn(
                CONNECTION,
                subject,
                "no contact since the bridge was started",
                format!(
                    "make sure that cq-bridge runs on {} too. For a test, stop the bridge here and run cq-bridge doctor",
                    self.name
                ),
            ),
        }
        let mut failed = None;
        match &now.last_dial {
            None => r.warn(
                ACCEPTS_US,
                subject,
                "not tried yet: this computer had nothing to send there since the bridge was started",
                "for a test, stop the bridge here and run cq-bridge doctor",
            ),
            Some(dial) => {
                let when = words(age(dial.time));
                if let Some(problem) = &dial.problem {
                    // Every session can write in the state, and a fix names it.
                    let address = dial.address.as_ref().filter(|a| parse(a).is_some());
                    let address = address.map_or("an unknown address", String::as_str);
                    let found = self.blame(address, &safe(problem), false);
                    let detail = format!("the last try, {when} ago: {}", found.detail);
                    // Only the other computer can have made that contact.
                    let since = now.last_contact.filter(|t| t.get() > dial.time.get());
                    match since {
                        Some(time) => r.warn(
                            found.id,
                            subject,
                            format!("{detail}. That computer has connected to this one since then, {} ago", words(age(time))),
                            format!("if that stays: {}", found.fix),
                        ),
                        None => r.fail(found.id, subject, detail, found.fix),
                    }
                    failed = Some(found.id);
                } else {
                    r.ok(
                        ACCEPTS_US,
                        subject,
                        format!("it accepted this computer {when} ago"),
                    );
                }
            }
        }
        if let Some(login) = &now.last_login {
            if failed != Some(KEY_EXCHANGE) {
                r.ok(KEY_EXCHANGE, subject, exchange(&login.group));
            }
            clock(r, self.name, login.clock_ahead);
        }
    }
}

// --- without one ---

pub fn stopped(r: &mut Report, files: &Files, key: Option<KeyFile>, scope: &Scope) {
    let Some(rules) = &files.in_force else {
        r.ok(STATE, None, "no bridge runs here");
        let why = nothing_in_force(files).unwrap_or_default();
        r.warn(PORT, None, format!("{NOT_TESTED}: {why}"), REPAIR);
        prepared_only(r, files, scope);
        return;
    };
    r.ok(
        STATE,
        None,
        "no bridge runs here. What follows is a test by cq-bridge doctor itself",
    );
    let port = rules.listen.port;
    for address in &rules.listen.addresses {
        let place = place(&address.to_string(), port);
        match net::test_bind(address, port) {
            Ok(()) => r.ok(PORT, Some(&place), "the bridge can listen there"),
            Err(e) => r.fail(
                PORT,
                Some(&place),
                format!("the bridge cannot listen there: {e}"),
                no_port(e.kind(), port, files),
            ),
        }
    }
    r.group("Computers");
    if rules.computers.is_empty() {
        r.warn(
            REACHABLE,
            None,
            "no other computer is in force",
            format!("cq-bridge computer add --help shows how to register one. Then {ACCEPT}"),
        );
    }
    let others = rules.computers.iter();
    let computers: Vec<(&ComputerName, &Computer)> = others
        .filter(|(name, _)| scope.has(name.as_str()))
        .collect();
    let fingerprint = key.as_ref().map(|key| key.fingerprint.to_string());
    let identity = key
        .ok_or_else(|| "this computer has no key that can be used".to_owned())
        .and_then(Identity::new);
    match identity {
        Ok(identity) => {
            for (name, tested) in test(rules, &identity, &computers) {
                let other = Other {
                    name: name.as_str(),
                    rules: &rules.computers[name],
                    own: rules.name.as_str(),
                    listen: &rules.listen.addresses,
                    fingerprint: fingerprint.as_deref(),
                };
                other.tested(r, &tested);
            }
        }
        Err(why) => {
            for (name, _) in computers {
                r.warn(
                    REACHABLE,
                    Some(name.as_str()),
                    format!("not tested: {}", safe(&why)),
                    "first do what the lines about the key say, under Settings folder. Then run cq-bridge doctor again",
                );
            }
        }
    }
    prepared_only(r, files, scope);
}

/// Every address of every computer: the computers at the same time, and the
/// addresses of one after each other.
fn test<'a>(
    rules: &'a Rules,
    identity: &Identity,
    computers: &[(&'a ComputerName, &'a Computer)],
) -> Vec<(&'a ComputerName, Vec<(&'a Address, Tested)>)> {
    let one = |c: &'a Computer| {
        let call = |address: &'a Address| {
            let own = &rules.listen.addresses;
            let tested = net::test_call(own, identity, address, c.port, &c.fingerprints);
            (address, tested)
        };
        c.addresses.iter().map(call).collect()
    };
    thread::scope(|scope| {
        let all: Vec<_> = computers
            .iter()
            .map(|(name, c)| (*name, scope.spawn(move || one(c))))
            .collect();
        all.into_iter()
            .map(|(name, test)| (name, test.join().expect("a test does not panic")))
            .collect()
    })
}

impl Other<'_> {
    fn tested(&self, r: &mut Report, all: &[(&Address, Tested)]) {
        let subject = Some(self.name);
        let works = all.iter().any(|(_, t)| t.result.is_ok());
        // What one address has shown is not said again for the next one.
        let mut told = BTreeSet::new();
        for (address, tested) in all {
            let address = address.to_string();
            let place = place(&address, self.rules.port);
            let found =
                tested.result.as_ref().err().map(|failure| {
                    self.blame(&address, &failure.to_string(), tested.group.is_some())
                });
            let failed = found.as_ref().map(|f| f.id);
            let mut ok = |id: &'static str, detail: String| {
                if failed != Some(id) && told.insert((id, detail.clone())) {
                    r.ok(id, subject, detail);
                }
            };
            if failed != Some(REACHABLE) {
                ok(REACHABLE, format!("there is an answer at {place}"));
            }
            if let Some(group) = &tested.group {
                ok(
                    FINGERPRINT,
                    "it has the key that is in the rules".to_owned(),
                );
                ok(KEY_EXCHANGE, exchange(group));
            }
            match (&tested.result, found) {
                (Ok(greeting), _) => {
                    ok(
                        ACCEPTS_US,
                        format!("it accepts this computer, {}", self.own),
                    );
                    if told.insert((CLOCK, String::new())) {
                        clock(r, self.name, greeting.clock_ahead);
                    }
                }
                (Err(_), Some(f)) if works => r.warn(
                    f.id,
                    subject,
                    format!("{}. Another address of it works", f.detail),
                    f.fix,
                ),
                (Err(_), Some(f)) => r.fail(f.id, subject, f.detail, f.fix),
                (Err(_), None) => {}
            }
        }
    }
}

/// A computer that is registered here, but not in force.
fn prepared_only(r: &mut Report, files: &Files, scope: &Scope) {
    let Ok(edited) = &files.edited else {
        return;
    };
    let in_force = |name| {
        let rules = files.in_force.as_ref();
        rules.is_some_and(|r| r.computers.contains_key(name))
    };
    for name in edited.computers.keys().filter(|name| !in_force(name)) {
        if scope.has(name.as_str()) {
            r.warn(
                REACHABLE,
                Some(name.as_str()),
                "not tested, because this computer is not in force yet",
                format!("{ACCEPT}, then run cq-bridge doctor again"),
            );
        }
    }
}

// --- what a problem means ---

/// The check that failed, in words, and what to do.
struct Found {
    id: &'static str,
    detail: String,
    fix: String,
}

impl Other<'_> {
    /// What `problem` means, the text of a `net::Failure`, after a call to
    /// `address`. `knows_it` says that the other side has proved its key
    /// before.
    fn blame(&self, address: &str, problem: &str, knows_it: bool) -> Found {
        let name = self.name;
        let place = place(address, self.rules.port);
        let (code, rest) = match problem.split_once(' ') {
            Some((code, rest)) => (code, rest),
            None => (problem, ""),
        };
        let code = code.strip_prefix("code=").unwrap_or(code);
        let found = |id, detail: String, fix: String| Found { id, detail, fix };
        let refused = |detail: String| found(ACCEPTS_US, detail, self.let_us_in());
        let port = self.rules.port;
        match code {
            "no-own-address" => match self.sent_from(address) {
                None => found(
                    REACHABLE,
                    format!(
                        "nothing was sent to {address}: this computer has no address in its listen.addresses, of the same kind (IPv4 or IPv6), to send from"
                    ),
                    format!("to add one: cq-bridge listen --add ADDRESS, then {ACCEPT}"),
                ),
                // A laptop in another network, for example.
                Some(own) => found(
                    REACHABLE,
                    format!(
                        "nothing was sent to {address}: cq-bridge may send only from an address in listen.addresses ({own}), and this computer did not have it"
                    ),
                    "do what the lines about the addresses say, under This computer".to_owned(),
                ),
            },
            "connect" if rest.contains("refused") => found(
                REACHABLE,
                format!(
                    "the computer at {address} is there, but it refuses connections to port {port}"
                ),
                format!(
                    "on {name}, start the bridge: cq-bridge run. If it runs there, cq-bridge doctor on {name} shows its port and its addresses"
                ),
            ),
            "connect" if rest.contains("timed out") || rest.contains("unreachable") => found(
                REACHABLE,
                format!("no answer from {place} ({})", quoted(rest)),
                format!(
                    "make sure that {name} is on, is in the same network and has the address {address} now (ipconfig on Windows, ifconfig on macOS). If so, its firewall blocks the port: run cq-bridge doctor on {name}, which checks it"
                ),
            ),
            "connect" if rest.contains("address not available") => found(
                REACHABLE,
                format!(
                    "nothing was sent to {place}, because this computer does not have its own address now"
                ),
                SEE_ADDRESSES.to_owned(),
            ),
            "connect" => found(
                REACHABLE,
                format!("no connection to {place}: {}", quoted(rest)),
                format!(
                    "check the network of both computers, and a firewall on this one. Then run cq-bridge doctor on {name}"
                ),
            ),
            "unknown-certificate" => {
                let theirs = rest.strip_prefix("fingerprint=");
                let theirs = theirs.and_then(|f| Fingerprint::parse(f).ok());
                let expected: Vec<String> = self
                    .rules
                    .fingerprints
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                let expected = expected.join(" or ");
                let Some(theirs) = theirs else {
                    return found(
                        FINGERPRINT,
                        format!("{place} has another key than {expected}, which the rules have"),
                        format!(
                            "on {name}, run cq-bridge fingerprint. If it shows another one than the rules have, stop the bridge here and run cq-bridge doctor, which says what to do"
                        ),
                    );
                };
                found(
                    FINGERPRINT,
                    format!("{place} has the key {theirs}, and the rules have {expected}"),
                    format!(
                        "on {name}, run cq-bridge fingerprint. Only if it shows {theirs}: cq-bridge computer key {name} --add {theirs} here, and {ACCEPT}. If it shows another one, something else answers at that address: do not add it"
                    ),
                )
            }
            "no-certificate" | "more-than-one-certificate" | "bad-proof" => found(
                FINGERPRINT,
                format!(
                    "what answers at {place} does not prove that it has the right key ({code})"
                ),
                format!(
                    "make sure that the address is that of {name} and that only cq-bridge uses the port there"
                ),
            ),
            "no-common-group" => found(
                KEY_EXCHANGE,
                format!("{name} and this computer have no common key exchange"),
                "update the older cq-bridge of the two".to_owned(),
            ),
            "not-tls" | "no-common-version" | "no-common-protocol" | "tls" => found(
                KEY_EXCHANGE,
                format!(
                    "what answers at {place} does not speak the protocol of cq-bridge ({code})"
                ),
                format!(
                    "make sure that port {port} on {name} is that of cq-bridge, and that both computers have the same version of it: cq-bridge --version"
                ),
            ),
            "certificate-refused" => {
                refused(format!("{name} does not accept the key of this computer"))
            }
            "removed" => refused(format!(
                "{name} has this computer or its key no longer in force"
            )),
            "address" => found(
                ACCEPTS_US,
                format!("{name} does not accept this computer from its present address"),
                format!(
                    "on {name}: cq-bridge computer address {} --add ADDRESS, with the address of this computer, and {ACCEPT} there",
                    self.own
                ),
            ),
            "rules" => found(
                ACCEPTS_US,
                format!("the rules on {name} cannot be used now"),
                format!("run cq-bridge doctor on {name}"),
            ),
            "limit" => found(
                ACCEPTS_US,
                format!("{name} had too many connections from this computer in the last minute"),
                "wait a minute, then run cq-bridge doctor again".to_owned(),
            ),
            "stopping" => found(
                ACCEPTS_US,
                format!("the bridge on {name} was about to stop"),
                format!("when the bridge on {name} runs again, run cq-bridge doctor again"),
            ),
            "slow" => found(
                if knows_it { ACCEPTS_US } else { KEY_EXCHANGE },
                format!("{place} took the connection, and then did not answer in time"),
                format!(
                    "make sure that port {port} on {name} is that of cq-bridge. If it is, its bridge hangs or waits for its disk: see bridge.log there"
                ),
            ),
            "protocol" | "bad-frame" | "bad-order" | "too-large" => found(
                ACCEPTS_US,
                format!("{name} and this computer do not understand each other ({code})"),
                "update the older cq-bridge of the two".to_owned(),
            ),
            // Before the handshake is done, its first step is a look at our
            // address, and who is not in the rules gets no word.
            "lost" if !knows_it => Found {
                fix: format!(
                    "run cq-bridge doctor on {name}: its bridge must run with rules in force. {}",
                    self.let_us_in()
                ),
                ..refused(format!(
                    "{place} closed the connection without a word. {name} does that when the address of this computer is not in its rules, or when nothing is in force there"
                ))
            },
            _ => refused(format!(
                "{name} closed the connection after it had seen the key of this computer ({})",
                safe(problem)
            )),
        }
    }

    /// The addresses from which this computer may send to `address`: the ones
    /// of the same kind.
    fn sent_from(&self, address: &str) -> Option<String> {
        let other = parse(address)?.ip();
        let own = self
            .listen
            .iter()
            .filter(|a| a.ip().is_ipv4() == other.is_ipv4());
        let own: Vec<String> = own.map(ToString::to_string).collect();
        (!own.is_empty()).then(|| own.join(", "))
    }

    /// Both steps are at the other computer.
    fn let_us_in(&self) -> String {
        let key = match self.fingerprint {
            Some(f) => format!("the key {f}"),
            None => "the key that cq-bridge fingerprint shows here".to_owned(),
        };
        format!(
            "on {}, cq-bridge computer list must show {1} with the present address of this computer and {key}. What is missing there: cq-bridge computer address {1} --add ADDRESS or cq-bridge computer key {1} --add FINGERPRINT, and {ACCEPT} there",
            self.name, self.own
        )
    }
}

fn parse(address: &str) -> Option<Address> {
    Address::parse(address, cfg!(windows)).ok()
}

fn place(address: &str, port: u16) -> String {
    format!("{address} port {port}")
}

/// The text of `problem="…"`.
fn quoted(rest: &str) -> &str {
    let text = rest.strip_prefix("problem=").unwrap_or(rest);
    text.trim_matches('"')
}

fn exchange(group: &str) -> String {
    format!("the key exchange is {}", safe(group))
}

fn clock(r: &mut Report, name: &str, ahead: i64) {
    let apart = ahead.unsigned_abs();
    let way = if ahead < 0 { "behind" } else { "ahead of" };
    let long = words(i64::try_from(apart).unwrap_or(i64::MAX));
    let detail = format!("its clock is {long} {way} the one here");
    let fix = format!(
        "let both computers, {name} and this one, set the date, the time and the time zone from the network"
    );
    if apart <= CLOCK_WARN {
        r.ok(CLOCK, Some(name), detail);
    } else if apart <= CLOCK_FAIL {
        r.warn(CLOCK, Some(name), detail, fix);
    } else {
        r.fail(
            CLOCK,
            Some(name),
            format!("{detail}. With more than an hour, control commands are refused"),
            fix,
        );
    }
}

/// What to do when this computer cannot listen.
fn no_port(kind: ErrorKind, port: u16, files: &Files) -> String {
    let own = super::own_name(files);
    let who = if cfg!(windows) {
        format!("Get-NetTCPConnection -LocalPort {port} in PowerShell")
    } else {
        format!("lsof -nP -iTCP:{port}")
    };
    let other_port = format!(
        "take another port: cq-bridge set listen.port PORT, and {ACCEPT}. Then on each other computer: cq-bridge set computers.{own}.port PORT, and accept there"
    );
    match kind {
        ErrorKind::AddrNotAvailable => SEE_ADDRESSES.to_owned(),
        ErrorKind::AddrInUse => {
            format!("another program has the port. To find it: {who}. Stop it, or {other_port}")
        }
        ErrorKind::PermissionDenied => format!(
            "another program has the port, or the system keeps it for itself. To find a program: {who}. Else {other_port}"
        ),
        _ => format!(
            "if this computer does not have the address now, {SEE_ADDRESSES}. If another program has the port ({who}), stop it, or {other_port}"
        ),
    }
}

#[cfg(test)]
mod tests;
