//! The trusted inputs of `cq watch --to-agy-session`, built once at start,
//! and the `Link` to the launching Antigravity session.
//!
//! Nothing here reads `std::env` or `Root::from_env`. The root is the
//! build's `CQ_DEFAULT_ROOT`; the policy is the `[agy-session.NAME]` table
//! of its `config.toml`; the binary and the address are tied to the
//! launching session's own process. The root, `config.toml`, `cq.exe` and
//! the agentapi program, and every folder above them, must not be writable
//! from the sandbox.
//! Every refusal is exit 64, before any queue write.
//!
//! The language server address and the CSRF token are never printed,
//! logged or recorded; no error here holds the address.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::config::{self, Config};
use crate::error::{CqError, Result};
use crate::exchange::imp;
#[cfg(windows)]
use crate::exchange::valid_sid;
use crate::message::breaks_line;
use crate::names::check_name;
use crate::root::Root;
use crate::wake::{AGENTAPI_VAR, CONVERSATION_VAR, Link};

/// The process names of an Antigravity session: the CLI and the App's
/// language server.
#[cfg(windows)]
const LAUNCHERS: [&str; 2] = ["agy.exe", "language_server.exe"];
#[cfg(target_os = "macos")]
const LAUNCHERS: [&str; 3] = ["language_server", "antigravity", "agy"];
/// The most parents walked to find the launching session.
const MAX_DEPTH: usize = 32;
/// The largest `config.toml` read.
const CONFIG_CAP: usize = 64 * 1024;
/// The longest a reachability connect may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest deadline the policy may set.
const MAX_MINUTES: u64 = 24 * 60;

/// The `[agy-session.NAME]` table, read strictly: an unknown key or a bad
/// value is exit 64.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// Optional: `CONVERSATION_VAR` is the source; this is used only when
    /// that is missing, and must match it when both are set.
    pub conversation: Option<String>,
    pub allow_from: Vec<String>,
    /// Windows only (in v1, exactly one): the SID the exchange folder grants
    /// write to. The root checks refuse a write grant to it too. Empty on
    /// macOS (where setting it is exit 64).
    pub sandbox_sids: Vec<String>,
    /// Optional absolute exchange folder override. Default:
    /// `CQ_ROOT/agy-exchange/NAME`.
    pub exchange: Option<PathBuf>,
    pub ack_minutes: u64,
    pub reply_minutes: u64,
    pub resume_minutes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    conversation: Option<String>,
    allow_from: Vec<String>,
    #[serde(default)]
    sandbox_sids: Vec<String>,
    exchange: Option<PathBuf>,
    #[serde(default = "ack_default")]
    ack_minutes: u64,
    #[serde(default = "reply_default")]
    reply_minutes: u64,
    #[serde(default = "resume_default")]
    resume_minutes: u64,
}

fn ack_default() -> u64 {
    15
}
fn reply_default() -> u64 {
    60
}
fn resume_default() -> u64 {
    10
}

impl Policy {
    /// The `[agy-session.NAME]` table in `text`.
    pub fn parse(text: &str, name: &str) -> Result<Policy> {
        let bad = |why: String| {
            CqError::usage(format!("[agy-session.{name}] in {}: {why}", config::FILE))
        };
        let table: toml::Table =
            toml::from_str(text).map_err(|e| bad(format!("not valid TOML ({})", e.message())))?;
        let value = table
            .get("agy-session")
            .and_then(|t| t.get(name))
            .ok_or_else(|| bad("there is no such table; add it to use session mode".into()))?;
        let t: Table = value
            .clone()
            .try_into()
            .map_err(|e: toml::de::Error| bad(e.message().to_owned()))?;
        if t.conversation.as_deref().is_some_and(|c| !one_line(c)) {
            return Err(bad("conversation must be one non-empty line".into()));
        }
        if t.allow_from.is_empty() {
            return Err(bad("allow_from must name at least one sender".into()));
        }
        for n in &t.allow_from {
            check_name("an allow_from name", n).map_err(|e| bad(e.message))?;
        }
        #[cfg(windows)]
        match t.sandbox_sids.as_slice() {
            [sid] if valid_sid(sid) => {}
            [_] => return Err(bad("sandbox_sids holds an invalid SID".into())),
            _ => return Err(bad("sandbox_sids must hold exactly one SID".into())),
        }
        #[cfg(not(windows))]
        if !t.sandbox_sids.is_empty() {
            return Err(bad("sandbox_sids is Windows only".into()));
        }
        if t.exchange.as_ref().is_some_and(|p| !p.is_absolute()) {
            return Err(bad("exchange must be an absolute path".into()));
        }
        for (key, m) in [
            ("ack_minutes", t.ack_minutes),
            ("reply_minutes", t.reply_minutes),
            ("resume_minutes", t.resume_minutes),
        ] {
            if !(1..=MAX_MINUTES).contains(&m) {
                return Err(bad(format!("{key} must be 1 to {MAX_MINUTES}")));
            }
        }
        Ok(Policy {
            conversation: t.conversation,
            allow_from: t.allow_from,
            sandbox_sids: t.sandbox_sids,
            exchange: t.exchange,
            ack_minutes: t.ack_minutes,
            reply_minutes: t.reply_minutes,
            resume_minutes: t.resume_minutes,
        })
    }
}

/// One process in a snapshot.
#[derive(Debug, Clone)]
pub struct Entry {
    pub pid: u32,
    pub parent: u32,
    /// The executable's file name.
    pub name: String,
}

/// An open process.
pub trait Process {
    /// The creation time, in Windows file time units.
    fn created(&self) -> u64;
    /// The full path of its image.
    fn image(&self) -> io::Result<PathBuf>;
    /// It has not exited.
    fn alive(&self) -> bool;
}

/// What session mode asks the OS. Tests use a fake.
pub trait System {
    fn processes(&self) -> io::Result<Vec<Entry>>;
    fn open(&self, pid: u32) -> io::Result<Box<dyn Process>>;
    /// The listening TCP sockets and the process that owns each.
    fn listeners(&self) -> io::Result<Vec<(SocketAddr, u32)>>;
    /// True when nothing on the machine listens on `addr` (connect fails with
    /// `ConnectionRefused`). On macOS, unprivileged `lsof` skips other users'
    /// sockets, so for a multi-IP address (`localhost`) where the launcher
    /// binds one family only, this checks that no other user holds the other.
    fn port_free(&self, _addr: SocketAddr) -> bool {
        true
    }
}

/// Where the inputs come from. Only `main` builds the real one.
pub struct Sources<'a> {
    /// The build's `CQ_DEFAULT_ROOT`.
    pub build_root: Option<PathBuf>,
    /// This `cq.exe`.
    pub exe: PathBuf,
    /// This process.
    pub pid: u32,
    /// Reads one environment variable. Asked only for the address and the
    /// cross-check variables.
    pub env: &'a dyn Fn(&str) -> Option<OsString>,
    pub system: Box<dyn System>,
}

/// Everything session mode uses, checked. No `Debug`: the link holds the
/// address.
pub struct SessionInputs {
    pub root: Root,
    pub policy: Policy,
    /// The other settings in the pinned `config.toml`, and its warning.
    pub settings: Config,
    pub warning: Option<String>,
    /// The conversation every wake goes to. `conversation_of` picks its
    /// source; nothing else reads it from the policy or the environment.
    pub conversation: String,
    /// The launching session's image, run as `agentapi`.
    pub agentapi: PathBuf,
    /// The launching session's process ID.
    pub launcher: u32,
    /// Optional rewritten `ANTIGRAVITY_LS_ADDRESS` pinned to the checked IP
    /// (for example `127.0.0.1:PORT` when `localhost` resolves to both IPv4
    /// and IPv6 and the launcher binds IPv4 only). Never printed or logged.
    pub wake_address: Option<String>,
    pub link: SessionLink,
    /// The root, `config.toml`, `cq` and agentapi program folders, held
    /// open for the watcher's life.
    pub pins: Vec<imp::Dir>,
}

impl SessionInputs {
    pub fn build(name: &str, src: Sources) -> Result<SessionInputs> {
        let path = src.build_root.filter(|p| p.is_absolute()).ok_or_else(|| {
            CqError::usage(
                "this cq was built without an absolute CQ_DEFAULT_ROOT, which session mode needs; \
                 rebuild it with CQ_DEFAULT_ROOT set",
            )
        })?;
        let config_path = path.join(config::FILE);
        // A first pass with the checks that need no policy, to read it.
        pin(&path, false, None, &[], "the queue root")?;
        let (_, first) = pin(&config_path, true, Some(CONFIG_CAP), &[], "config.toml")?;
        let first = first.unwrap_or_default();
        let text = config::text_of(&first)
            .map_err(|why| CqError::usage(format!("{}: {why}", config::FILE)))?;
        let policy = Policy::parse(text, name)?;

        // The full checks, with the policy's sandbox SIDs, on what stays
        // pinned.
        let sids = &policy.sandbox_sids;
        let mut pins = pin(&path, false, None, sids, "the queue root")?.0;
        let (more, bytes) = pin(&config_path, true, Some(CONFIG_CAP), sids, "config.toml")?;
        pins.extend(more);
        if bytes.as_deref() != Some(first.as_slice()) {
            return Err(CqError::usage(format!(
                "{} changed while cq read it; start again",
                config::FILE
            )));
        }
        if src.exe.as_os_str().to_string_lossy().contains(' ') {
            return Err(CqError::usage(
                "the cq path holds a space; install cq in a folder without spaces",
            ));
        }
        #[cfg(windows)]
        pins.extend(pin(&src.exe, true, None, sids, "cq.exe")?.0);
        #[cfg(not(windows))]
        {
            let (cq_pins, _cq_file) = imp::pin_program(&src.exe, sids).map_err(|e| {
                CqError::usage(format!(
                    "cq fails the session-mode checks: {e}. Its path must have no links or \
                     junctions and must not be writable from the sandbox"
                ))
            })?;
            pins.extend(cq_pins);
        }
        let root = Root::pinned(path);
        if !root.ready() {
            return Err(CqError::usage(
                "the queue root is not initialised; run `cq init` first",
            ));
        }

        let conversation = conversation_of(&policy, src.env)?;
        let (launcher, process, agentapi) = find_launcher(&*src.system, src.pid)?;
        if let Some(named) = (src.env)(AGENTAPI_VAR).filter(|v| !v.is_empty())
            && !same_file(Path::new(&named), &agentapi)
        {
            return Err(CqError::usage(format!(
                "{AGENTAPI_VAR} names another program than the launching session's own; \
                 session mode runs only that one"
            )));
        }
        // The program every wake runs gets the program checks, and stays
        // pinned: each wake first checks that its path still opens this file.
        let (more, image) = imp::pin_program(&agentapi, sids).map_err(|e| {
            CqError::usage(format!(
                "the agentapi program (the launching session's own) fails the session-mode \
                 checks: {e}. Its path must have no links or junctions and must not be \
                 writable from the sandbox"
            ))
        })?;
        pins.extend(more);
        let raw_address = (src.env)(crate::wake::ADDRESS_VAR)
            .and_then(|v| v.into_string().ok())
            .ok_or_else(|| {
                CqError::usage(format!(
                    "{} is not set; start the watcher from an Antigravity session",
                    crate::wake::ADDRESS_VAR
                ))
            })?;
        let address = Address::parse(&raw_address).ok_or_else(|| {
            CqError::usage(format!(
                "{} is not a loopback host and port",
                crate::wake::ADDRESS_VAR
            ))
        })?;
        let listeners = src
            .system
            .listeners()
            .map_err(|e| CqError::usage(format!("list the listening sockets: {e}")))?;
        if let Some(why) = address.problem_with(&listeners, launcher, &*src.system) {
            return Err(CqError::usage(format!(
                "{} does not belong to the launching session: {why}",
                crate::wake::ADDRESS_VAR
            )));
        }
        let wake_address = address.pinned_localhost(&raw_address, &listeners, launcher);

        let (settings, warning) = Config::from_bytes(&first, root.path());
        Ok(SessionInputs {
            root,
            policy,
            settings,
            warning,
            conversation,
            wake_address,
            link: SessionLink {
                process,
                pid: launcher,
                address,
                system: src.system,
                image,
                program: agentapi.clone(),
            },
            agentapi,
            launcher,
            pins,
        })
    }
}

/// `exchange::imp::pin_trusted`, with a refusal as exit 64.
fn pin(
    path: &Path,
    file: bool,
    read: Option<usize>,
    sids: &[String],
    what: &str,
) -> Result<(Vec<imp::Dir>, Option<Vec<u8>>)> {
    imp::pin_trusted(path, file, read, sids).map_err(|e| {
        CqError::usage(format!(
            "{what} fails the session-mode checks: {e}. Its path must have no links or \
             junctions and must not be writable from the sandbox"
        ))
    })
}

fn one_line(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(breaks_line)
}

/// The one place that picks where the conversation ID comes from.
/// `CONVERSATION_VAR` is the source: Antigravity sets it, and the session
/// cannot change the environment of a command it runs (live test S1). The
/// policy's `conversation` is the fallback when the variable is missing,
/// and must match it when both are set. Neither: exit 64.
pub fn conversation_of(policy: &Policy, env: &dyn Fn(&str) -> Option<OsString>) -> Result<String> {
    let var = match env(CONVERSATION_VAR).filter(|v| !v.is_empty()) {
        None => None,
        Some(v) => Some(
            v.into_string()
                .ok()
                .filter(|v| one_line(v))
                .ok_or_else(|| {
                    CqError::usage(format!("{CONVERSATION_VAR} is not one line of text"))
                })?,
        ),
    };
    match (var, &policy.conversation) {
        (Some(v), Some(c)) if v != *c => Err(CqError::usage(format!(
            "{CONVERSATION_VAR} names another conversation than `conversation` in {}",
            config::FILE
        ))),
        (Some(v), _) => Ok(v),
        (None, Some(c)) => Ok(c.clone()),
        (None, None) => Err(CqError::usage(format!(
            "{CONVERSATION_VAR} is not set and {} has no `conversation`; start the watcher \
             from an Antigravity session",
            config::FILE
        ))),
    }
}

#[cfg(windows)]
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy()),
        _ => false,
    }
}

#[cfg(not(windows))]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// The nearest `agy.exe` or `language_server.exe` above `pid`, its open
/// process and its image. Each parent must have started before its child,
/// so a reused process ID is not taken for a parent.
fn find_launcher(system: &dyn System, pid: u32) -> Result<(u32, Box<dyn Process>, PathBuf)> {
    let none = || {
        #[cfg(windows)]
        let names = "agy.exe or language_server.exe";
        #[cfg(not(windows))]
        let names = "language_server, antigravity or agy";
        CqError::usage(format!(
            "no {names} above this process; start the watcher from an Antigravity session"
        ))
    };
    let entries = system
        .processes()
        .map_err(|e| CqError::usage(format!("list the processes: {e}")))?;
    let entries: HashMap<u32, Entry> = entries.into_iter().map(|e| (e.pid, e)).collect();
    let open = |pid: u32| {
        system
            .open(pid)
            .map_err(|e| CqError::usage(format!("open process {pid}: {e}")))
    };
    let mut child = open(pid)?;
    let mut child_pid = pid;
    for _ in 0..MAX_DEPTH {
        let Some(parent) = entries.get(&child_pid).map(|e| e.parent) else {
            break;
        };
        let Some(entry) = entries
            .get(&parent)
            .filter(|_| parent != 0 && parent != child_pid)
        else {
            break;
        };
        let process = open(parent)?;
        if process.created() >= child.created() {
            return Err(CqError::usage(format!(
                "process {parent} started after its child {child_pid}, so it is not its parent; \
                 the parent chain is broken"
            )));
        }
        if LAUNCHERS.iter().any(|l| entry.name.eq_ignore_ascii_case(l)) {
            let image = process
                .image()
                .map_err(|e| CqError::usage(format!("read the image of process {parent}: {e}")))?;
            let file = image.file_name().map(|f| f.to_string_lossy().into_owned());
            if !file.is_some_and(|f| f.eq_ignore_ascii_case(&entry.name)) {
                return Err(CqError::usage(format!(
                    "process {parent}'s image is not {}",
                    entry.name
                )));
            }
            return Ok((parent, process, image));
        }
        child = process;
        child_pid = parent;
    }
    Err(none())
}

/// A loopback language server address: the IPs a connect may reach, and
/// the port. No `Debug`, so it is never printed.
pub struct Address {
    ips: Vec<IpAddr>,
    port: u16,
}

impl Address {
    /// `[scheme://]host:port[/...]` with host `127.0.0.1`, `localhost` or
    /// `[::1]`.
    fn parse(text: &str) -> Option<Address> {
        let rest = text.split_once("://").map_or(text, |(_, r)| r);
        let host_port = rest.split('/').next()?;
        let (host, port) = host_port.rsplit_once(':')?;
        let port = port.parse::<u16>().ok().filter(|p| *p != 0)?;
        let v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let ips = match host {
            "127.0.0.1" => vec![v4],
            "[::1]" => vec![v6],
            h if h.eq_ignore_ascii_case("localhost") => vec![v4, v6],
            _ => return None,
        };
        Some(Address { ips, port })
    }

    /// When `raw` uses `localhost` and `listeners` shows `pid` owns only one
    /// loopback family (`127.0.0.1` or `::1`), rewrite `localhost` in `raw` to
    /// that checked literal IP so `agentapi` connects directly to it without
    /// re-resolving `localhost`.
    fn pinned_localhost(
        &self,
        raw: &str,
        listeners: &[(SocketAddr, u32)],
        pid: u32,
    ) -> Option<String> {
        if self.ips.len() != 2 {
            return None;
        }
        let mut has_v4 = false;
        let mut has_v6 = false;
        for (at, owner) in listeners {
            if *owner != pid || at.port() != self.port {
                continue;
            }
            if at.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST)
                || at.ip() == IpAddr::V4(Ipv4Addr::UNSPECIFIED)
            {
                has_v4 = true;
            } else if at.ip() == IpAddr::V6(Ipv6Addr::LOCALHOST)
                || at.ip() == IpAddr::V6(Ipv6Addr::UNSPECIFIED)
            {
                has_v6 = true;
            }
        }
        let literal = match (has_v4, has_v6) {
            (true, false) => "127.0.0.1",
            (false, true) => "[::1]",
            _ => return None,
        };
        let (scheme, rest) = match raw.split_once("://") {
            Some((s, r)) => (Some(s), r),
            None => (None, raw),
        };
        let (host_port, suffix) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let (host, port) = host_port.rsplit_once(':')?;
        if !host.eq_ignore_ascii_case("localhost") {
            return None;
        }
        Some(match scheme {
            Some(s) => format!("{s}://{literal}:{port}{suffix}"),
            None => format!("{literal}:{port}{suffix}"),
        })
    }

    /// Why `listeners` show the address is not `pid`'s: another process
    /// listens where a connect could land, or nothing does.
    #[cfg(test)]
    #[cfg_attr(not(windows), allow(dead_code))]
    fn problem(&self, listeners: &[(SocketAddr, u32)], pid: u32) -> Option<&'static str> {
        self.problem_with_probe(listeners, pid, |_| true)
    }

    /// Like `problem`, and for any IP in `self.ips` not covered by `pid`
    /// (for example `::1` when `localhost` resolves to both `127.0.0.1` and
    /// `::1` and the launcher binds IPv4 only), checks `system.port_free` so
    /// another user's socket hidden from unprivileged `lsof` is still caught.
    fn problem_with(
        &self,
        listeners: &[(SocketAddr, u32)],
        pid: u32,
        system: &dyn System,
    ) -> Option<&'static str> {
        self.problem_with_probe(listeners, pid, |addr| system.port_free(addr))
    }

    fn problem_with_probe(
        &self,
        listeners: &[(SocketAddr, u32)],
        pid: u32,
        port_free: impl Fn(SocketAddr) -> bool,
    ) -> Option<&'static str> {
        let mut covered = vec![false; self.ips.len()];
        for (at, owner) in listeners {
            if at.port() != self.port {
                continue;
            }
            let mut matched = false;
            for (i, ip) in self.ips.iter().enumerate() {
                if at.ip() == *ip || (at.ip().is_unspecified() && at.is_ipv4() == ip.is_ipv4()) {
                    matched = true;
                    if *owner == pid {
                        covered[i] = true;
                    }
                }
            }
            if matched && *owner != pid {
                return Some("another process listens on it");
            }
        }
        if !covered.iter().any(|&c| c) {
            return Some("nothing listens on it");
        }
        for (ip, &owned) in self.ips.iter().zip(&covered) {
            if !owned && !port_free(SocketAddr::new(*ip, self.port)) {
                return Some("another process listens on it");
            }
        }
        None
    }
}

/// The launching session, as the watcher checks it while it runs.
pub struct SessionLink {
    process: Box<dyn Process>,
    pid: u32,
    address: Address,
    system: Box<dyn System>,
    /// The agentapi program, held open, and its path.
    image: imp::ProgramPin,
    program: PathBuf,
}

impl Link for SessionLink {
    fn alive(&mut self) -> bool {
        self.process.alive()
    }

    fn reachable(&mut self) -> bool {
        self.address.ips.iter().any(|ip| {
            TcpStream::connect_timeout(&SocketAddr::new(*ip, self.address.port), CONNECT_TIMEOUT)
                .is_ok()
        })
    }

    fn owned(&mut self) -> bool {
        self.system.listeners().is_ok_and(|l| {
            self.address
                .problem_with(&l, self.pid, &*self.system)
                .is_none()
        })
    }

    fn program(&mut self) -> bool {
        imp::same_program(&self.image, &self.program).unwrap_or(false)
    }
}

/// The OS itself.
pub struct Os;

/// Parse `/usr/sbin/lsof -nP -iTCP -sTCP:LISTEN -F pnt` output into
/// `(SocketAddr, pid)` for every listening TCP socket.
///
/// Uses `lsof` rather than `netstat` because on macOS 27 `/usr/sbin/netstat`
/// silently produces empty output when spawned by an ad-hoc-signed binary
/// (such as a source-built `cq`). `-F pnt` emits one tagged field per line
/// (`p<pid>`, `f<fd>`, `tIPv4`/`tIPv6`, `n<addr>:<port>`), avoiding column-
/// width and process-name-space ambiguity. Fails closed on malformed lines.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn parse_lsof_listeners(output: &str) -> io::Result<Vec<(SocketAddr, u32)>> {
    let mut out = Vec::new();
    let mut pid: Option<u32> = None;
    let mut family: Option<&str> = None;

    for line in output.lines() {
        let Some((tag, rest)) = line.split_at_checked(1) else {
            continue;
        };
        match tag {
            "p" => {
                let p = rest
                    .parse::<u32>()
                    .map_err(|_| io::Error::other(format!("bad pid {rest:?} in lsof output")))?;
                pid = Some(p);
                family = None;
            }
            "f" => {
                family = None;
            }
            "t" => {
                family = Some(rest);
            }
            "n" => {
                let owner = pid
                    .ok_or_else(|| io::Error::other("lsof output had address before process ID"))?;
                let (host, port_str) = rest
                    .rsplit_once(':')
                    .ok_or_else(|| io::Error::other(format!("bad lsof address {rest:?}")))?;
                let port = port_str
                    .parse::<u16>()
                    .ok()
                    .filter(|&p| p != 0)
                    .ok_or_else(|| {
                        io::Error::other(format!("bad port in lsof address {rest:?}"))
                    })?;

                if host == "*" {
                    match family {
                        Some("IPv4") => {
                            out.push((SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port), owner));
                        }
                        // An IPv6 wildcard (`*:PORT`) on macOS can be dual-stack
                        // and also accept IPv4 connections, so record both families.
                        _ => {
                            out.push((SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port), owner));
                            out.push((SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), port), owner));
                        }
                    }
                } else if let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
                {
                    let bare = inner.split('%').next().unwrap_or(inner);
                    let ip: Ipv6Addr = bare
                        .parse()
                        .map_err(|_| io::Error::other(format!("bad IPv6 address {host:?}")))?;
                    out.push((SocketAddr::new(ip.into(), port), owner));
                } else if family == Some("IPv6") {
                    let bare = host.split('%').next().unwrap_or(host);
                    let ip: Ipv6Addr = bare
                        .parse()
                        .map_err(|_| io::Error::other(format!("bad IPv6 address {host:?}")))?;
                    out.push((SocketAddr::new(ip.into(), port), owner));
                } else {
                    let ip: Ipv4Addr = host
                        .parse()
                        .map_err(|_| io::Error::other(format!("bad IPv4 address {host:?}")))?;
                    out.push((SocketAddr::new(ip.into(), port), owner));
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

#[cfg(windows)]
mod os {
    use std::ffi::OsString;
    use std::io;
    use std::mem::{offset_of, size_of, zeroed};
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::PathBuf;
    use std::ptr::{null_mut, read_unaligned};

    use windows_sys::Win32::Foundation::{
        ERROR_INSUFFICIENT_BUFFER, FILETIME, HANDLE, INVALID_HANDLE_VALUE, NO_ERROR, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
    };

    use super::{Entry, Os, Process, System};

    const AF_INET: u32 = 2;
    const AF_INET6: u32 = 23;

    fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            // SAFETY: successful Win32 call returned a new owned handle.
            Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
        }
    }

    fn wide_name(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    struct OsProcess {
        h: OwnedHandle,
        created: u64,
    }

    impl Process for OsProcess {
        fn created(&self) -> u64 {
            self.created
        }

        fn image(&self) -> io::Result<PathBuf> {
            let mut buf = vec![0u16; 32768];
            let mut len = buf.len() as u32;
            // SAFETY: buf holds len u16 values; len is updated to the
            // length used.
            let ok = unsafe {
                QueryFullProcessImageNameW(
                    self.h.as_raw_handle(),
                    PROCESS_NAME_WIN32,
                    buf.as_mut_ptr(),
                    &mut len,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(PathBuf::from(OsString::from_wide(&buf[..len as usize])))
        }

        fn alive(&self) -> bool {
            // SAFETY: valid handle with SYNCHRONIZE access; a zero wait only
            // checks.
            unsafe { WaitForSingleObject(self.h.as_raw_handle(), 0) == WAIT_TIMEOUT }
        }
    }

    /// The listeners of `family`: the rows from byte `rows` on, each read
    /// by `row`.
    fn table<R>(
        family: u32,
        rows: usize,
        row: impl Fn(&R) -> (SocketAddr, u32),
    ) -> io::Result<Vec<(SocketAddr, u32)>> {
        let mut size = 0u32;
        let mut buf: Vec<u64> = Vec::new();
        loop {
            // SAFETY: buf holds `size` bytes (or is empty with size 0, which
            // only asks for the size).
            let err = unsafe {
                GetExtendedTcpTable(
                    if buf.is_empty() {
                        null_mut()
                    } else {
                        buf.as_mut_ptr().cast()
                    },
                    &mut size,
                    0,
                    family,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };
            match err {
                NO_ERROR if !buf.is_empty() => break,
                NO_ERROR | ERROR_INSUFFICIENT_BUFFER => {
                    buf = vec![0u64; (size as usize).div_ceil(8) + 1];
                    size = (buf.len() * 8) as u32;
                }
                e => return Err(io::Error::from_raw_os_error(e as i32)),
            }
        }
        let bytes = buf.as_ptr().cast::<u8>();
        let len = size as usize;
        if len < 4 {
            return Err(io::Error::other("short TCP table"));
        }
        // SAFETY: the table starts with its u32 row count.
        let n = unsafe { read_unaligned(bytes.cast::<u32>()) } as usize;
        if rows + n * size_of::<R>() > len {
            return Err(io::Error::other("short TCP table"));
        }
        Ok((0..n)
            .map(|i| {
                // SAFETY: checked above that row i lies inside the buffer.
                let r: R = unsafe { read_unaligned(bytes.add(rows + i * size_of::<R>()).cast()) };
                row(&r)
            })
            .collect())
    }

    fn port(raw: u32) -> u16 {
        u16::from_be((raw & 0xFFFF) as u16)
    }

    impl System for Os {
        fn processes(&self) -> io::Result<Vec<Entry>> {
            // SAFETY: plain FFI call; the result is checked.
            let snap = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })?;
            // SAFETY: a plain-data struct; zero is a valid value.
            let mut e: PROCESSENTRY32W = unsafe { zeroed() };
            e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut out = Vec::new();
            // SAFETY: valid snapshot handle and a sized entry.
            let mut ok = unsafe { Process32FirstW(snap.as_raw_handle(), &mut e) };
            while ok != 0 {
                out.push(Entry {
                    pid: e.th32ProcessID,
                    parent: e.th32ParentProcessID,
                    name: wide_name(&e.szExeFile),
                });
                // SAFETY: as above.
                ok = unsafe { Process32NextW(snap.as_raw_handle(), &mut e) };
            }
            Ok(out)
        }

        fn open(&self, pid: u32) -> io::Result<Box<dyn Process>> {
            // SAFETY: plain FFI call; the result is checked.
            let h = owned(unsafe {
                OpenProcess(
                    PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                    0,
                    pid,
                )
            })?;
            let zero = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
            // SAFETY: valid handle with query access; four out structs.
            let ok = unsafe {
                GetProcessTimes(
                    h.as_raw_handle(),
                    &mut created,
                    &mut exited,
                    &mut kernel,
                    &mut user,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let created =
                (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
            Ok(Box::new(OsProcess { h, created }))
        }

        fn listeners(&self) -> io::Result<Vec<(SocketAddr, u32)>> {
            let mut out = table::<MIB_TCPROW_OWNER_PID>(
                AF_INET,
                offset_of!(MIB_TCPTABLE_OWNER_PID, table),
                |r| {
                    let ip = Ipv4Addr::from(r.dwLocalAddr.to_ne_bytes());
                    (
                        SocketAddr::new(ip.into(), port(r.dwLocalPort)),
                        r.dwOwningPid,
                    )
                },
            )?;
            out.extend(table::<MIB_TCP6ROW_OWNER_PID>(
                AF_INET6,
                offset_of!(MIB_TCP6TABLE_OWNER_PID, table),
                |r| {
                    let ip = Ipv6Addr::from(r.ucLocalAddr);
                    (
                        SocketAddr::new(ip.into(), port(r.dwLocalPort)),
                        r.dwOwningPid,
                    )
                },
            )?);
            Ok(out)
        }
    }
}

#[cfg(target_os = "macos")]
mod os {
    use std::ffi::OsStr;
    use std::io::{self, Read};
    use std::net::SocketAddr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::{Entry, Os, Process, System, parse_lsof_listeners};
    use crate::platform;

    /// Maximum size of a path returned by `proc_pidpath` (`MAXPATHLEN * 4`).
    const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;
    /// Hard cap on `/usr/sbin/lsof` stdout so a runaway pipe cannot exhaust memory.
    const LSOF_CAP: usize = 4 * 1024 * 1024;
    /// Hard timeout on `/usr/sbin/lsof`.
    const LSOF_TIMEOUT: Duration = Duration::from_secs(5);

    fn proc_pidpath(pid: u32) -> io::Result<PathBuf> {
        let raw = libc::pid_t::try_from(pid)
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| io::Error::other(format!("invalid pid {pid}")))?;
        let mut buf = vec![0u8; PROC_PIDPATHINFO_MAXSIZE];
        // SAFETY: `buf` holds `PROC_PIDPATHINFO_MAXSIZE` writable bytes.
        let n = unsafe { libc::proc_pidpath(raw, buf.as_mut_ptr().cast(), buf.len() as u32) };
        if n <= 0 {
            return Err(io::Error::last_os_error());
        }
        buf.truncate(n as usize);
        Ok(PathBuf::from(OsStr::from_bytes(&buf)))
    }

    fn proc_parent(pid: u32) -> Option<u32> {
        let raw = libc::pid_t::try_from(pid).ok().filter(|&p| p > 0)?;
        // SAFETY: `proc_bsdinfo` is plain data; zeroed is valid.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: `info` is valid for `size` bytes.
        let n = unsafe {
            libc::proc_pidinfo(raw, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
        };
        (n == size).then_some(info.pbi_ppid)
    }

    struct OsProcess {
        pid: u32,
        created: u64,
    }

    impl Process for OsProcess {
        fn created(&self) -> u64 {
            self.created
        }

        fn image(&self) -> io::Result<PathBuf> {
            if !self.alive() {
                return Err(io::Error::other(format!(
                    "process {} exited or its PID was reused",
                    self.pid
                )));
            }
            proc_pidpath(self.pid)
        }

        fn alive(&self) -> bool {
            platform::start_token(self.pid) == Some(self.created)
        }
    }

    impl System for Os {
        fn processes(&self) -> io::Result<Vec<Entry>> {
            // `proc_listallpids(NULL, 0)` returns a PID count (libproc already
            // divides by `sizeof(pid_t)`), not a byte count. Retry with a
            // larger buffer if the snapshot fills the buffer.
            // SAFETY: null buffer asks for the current PID count.
            let est = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
            if est <= 0 {
                return Err(io::Error::last_os_error());
            }
            let mut cap = (est as usize).max(64) + 128;
            let mut pids: Vec<libc::pid_t>;
            let count = loop {
                pids = vec![0; cap];
                // SAFETY: `pids` holds `cap` writable `pid_t` values.
                let n = unsafe {
                    libc::proc_listallpids(
                        pids.as_mut_ptr().cast(),
                        (pids.len() * std::mem::size_of::<libc::pid_t>()) as libc::c_int,
                    )
                };
                if n <= 0 {
                    return Err(io::Error::last_os_error());
                }
                let n = n as usize;
                if n < pids.len() || cap >= 1_048_576 {
                    break n.min(pids.len());
                }
                cap *= 2;
            };
            let mut out = Vec::with_capacity(count);
            for &raw in &pids[..count] {
                if raw <= 0 {
                    continue;
                }
                let pid = raw as u32;
                let Some(parent) = proc_parent(pid) else {
                    continue;
                };
                // Use full `proc_pidpath` file name, never the 16-byte `pbi_comm`.
                let Ok(path) = proc_pidpath(pid) else {
                    continue;
                };
                let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                    continue;
                };
                out.push(Entry { pid, parent, name });
            }
            Ok(out)
        }

        fn open(&self, pid: u32) -> io::Result<Box<dyn Process>> {
            let created = platform::start_token(pid)
                .ok_or_else(|| io::Error::other(format!("cannot inspect process {pid}")))?;
            Ok(Box::new(OsProcess { pid, created }))
        }

        fn port_free(&self, addr: SocketAddr) -> bool {
            matches!(
                std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500)),
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused
            )
        }

        fn listeners(&self) -> io::Result<Vec<(SocketAddr, u32)>> {
            let mut child = Command::new("/usr/sbin/lsof")
                .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-F", "pnt"])
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            let mut stdout = child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("lsof stdout missing"))?;
            let reader = thread::spawn(move || -> io::Result<Vec<u8>> {
                let mut buf = Vec::new();
                stdout
                    .by_ref()
                    .take(LSOF_CAP as u64 + 1)
                    .read_to_end(&mut buf)?;
                Ok(buf)
            });
            let deadline = Instant::now() + LSOF_TIMEOUT;
            let status = loop {
                match child.try_wait()? {
                    Some(s) => break s,
                    None if Instant::now() >= deadline => {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = reader.join();
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "lsof timed out"));
                    }
                    None => thread::sleep(Duration::from_millis(20)),
                }
            };
            let bytes = reader
                .join()
                .map_err(|_| io::Error::other("lsof reader panicked"))??;
            if bytes.len() > LSOF_CAP {
                return Err(io::Error::other("lsof output exceeded size limit"));
            }
            // lsof exits 1 with empty output when no listening TCP sockets match.
            if !status.success() {
                if status.code() == Some(1) && bytes.is_empty() {
                    return Ok(Vec::new());
                }
                return Err(io::Error::other(format!("lsof exited with {status}")));
            }
            let text = String::from_utf8(bytes)
                .map_err(|_| io::Error::other("lsof output is not UTF-8"))?;
            parse_lsof_listeners(&text)
        }
    }
}

#[cfg(all(test, windows))]
mod tests;

#[cfg(test)]
mod common_tests {
    use super::*;

    const MACOS_LSOF: &str = "\
p699
f11
tIPv4
n*:50165
f12
tIPv6
n*:50165
p25208
f7
tIPv4
n127.0.0.1:59025
f107
tIPv4
n127.0.0.1:59047
p20460
f33
tIPv6
n[::1]:7679
p42
f5
tIPv6
n[fe80::1%lo0]:1234
p9001
f6
n*:8080
";

    #[test]
    fn parse_lsof_handles_v4_v6_wildcards_zones_and_unknown_family() {
        let listeners = parse_lsof_listeners(MACOS_LSOF).unwrap();
        assert_eq!(
            listeners,
            vec![
                (SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 50165), 699),
                (SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 50165), 699),
                (SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 50165), 699),
                (SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 59025), 25208),
                (SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 59047), 25208),
                (SocketAddr::new(Ipv6Addr::LOCALHOST.into(), 7679), 20460),
                (
                    SocketAddr::new("fe80::1".parse::<Ipv6Addr>().unwrap().into(), 1234),
                    42
                ),
                (SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 8080), 9001),
                (SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 8080), 9001),
            ]
        );
    }

    #[test]
    fn localhost_uncovered_family_fails_when_other_user_listens() {
        let addr = Address::parse("http://localhost:59047").unwrap();
        let v4_only = [(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 59047), 25208)];
        // When [::1]:59047 is free (ConnectionRefused), IPv4-only launcher passes.
        assert_eq!(addr.problem_with_probe(&v4_only, 25208, |_| true), None);
        // When another user holds [::1]:59047 (hidden from unprivileged lsof), refused.
        let why = addr.problem_with_probe(&v4_only, 25208, |a| !a.is_ipv6());
        assert_eq!(why, Some("another process listens on it"));
        // Pinning localhost to the checked IPv4 literal avoids re-resolving localhost.
        assert_eq!(
            addr.pinned_localhost("http://localhost:59047", &v4_only, 25208)
                .as_deref(),
            Some("http://127.0.0.1:59047")
        );
        let addr_bare = Address::parse("localhost:59047").unwrap();
        assert_eq!(
            addr_bare
                .pinned_localhost("localhost:59047", &v4_only, 25208)
                .as_deref(),
            Some("127.0.0.1:59047")
        );
    }

    #[test]
    fn parse_lsof_fails_closed_on_malformed_lines() {
        assert!(parse_lsof_listeners("n127.0.0.1:5000\n").is_err());
        assert!(parse_lsof_listeners("pnotapid\nn127.0.0.1:5000\n").is_err());
        assert!(parse_lsof_listeners("p123\ntIPv4\nn127.0.0.1:0\n").is_err());
        assert!(parse_lsof_listeners("p123\ntIPv4\nnnotanip:5000\n").is_err());
    }

    #[test]
    fn policy_exchange_must_be_absolute() {
        let sids = if cfg!(windows) {
            "sandbox_sids = [\"S-1-15-3-1024-1-2-3-4-5-6-7-8\"]\n"
        } else {
            ""
        };
        let abs = if cfg!(windows) {
            "C:/ex/w"
        } else {
            "/tmp/ex/w"
        };
        let ok = format!("[agy-session.w]\nallow_from = [\"lead\"]\n{sids}exchange = \"{abs}\"\n");
        let p = Policy::parse(&ok, "w").unwrap();
        assert_eq!(p.exchange, Some(PathBuf::from(abs)));

        let rel = format!("[agy-session.w]\nallow_from = [\"lead\"]\n{sids}exchange = \"rel/w\"\n");
        assert!(Policy::parse(&rel, "w").is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn policy_refuses_sandbox_sids_off_windows() {
        let text = "\
[agy-session.w]
allow_from = [\"lead\"]
sandbox_sids = [\"S-1-15-3-1024-1-2-3-4-5-6-7-8\"]
";
        let e = Policy::parse(text, "w").unwrap_err();
        assert!(e.message.contains("Windows only"), "{}", e.message);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use std::fs;
    use std::net::TcpListener;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::error::exit;
    use crate::wake::ADDRESS_VAR;

    const NAME: &str = "w";
    const SELF: u32 = 100;
    const SHELL: u32 = 50;
    const SERVER: u32 = 40;
    const PORT: u16 = 5000;

    struct FakeProcess {
        created: u64,
        image: PathBuf,
    }

    impl Process for FakeProcess {
        fn created(&self) -> u64 {
            self.created
        }
        fn image(&self) -> io::Result<PathBuf> {
            Ok(self.image.clone())
        }
        fn alive(&self) -> bool {
            true
        }
    }

    #[derive(Clone)]
    struct FakeSystem {
        procs: Vec<(u32, u32, &'static str, u64)>,
        listeners: Vec<(SocketAddr, u32)>,
        server_image: PathBuf,
    }

    impl FakeSystem {
        fn new(server_name: &'static str, server_image: PathBuf) -> Self {
            FakeSystem {
                procs: vec![
                    (SELF, SHELL, "cq", 30),
                    (SHELL, SERVER, "zsh", 20),
                    (SERVER, 1, server_name, 10),
                    (1, 0, "launchd", 1),
                ],
                listeners: vec![(SocketAddr::from(([127, 0, 0, 1], PORT)), SERVER)],
                server_image,
            }
        }
    }

    impl System for FakeSystem {
        fn processes(&self) -> io::Result<Vec<Entry>> {
            Ok(self
                .procs
                .iter()
                .map(|&(pid, parent, name, _)| Entry {
                    pid,
                    parent,
                    name: name.into(),
                })
                .collect())
        }
        fn open(&self, pid: u32) -> io::Result<Box<dyn Process>> {
            let &(_, _, name, created) = self
                .procs
                .iter()
                .find(|p| p.0 == pid)
                .ok_or_else(|| io::Error::other("no such process"))?;
            let image = if pid == SERVER {
                self.server_image.clone()
            } else {
                PathBuf::from(format!("/usr/bin/{name}"))
            };
            Ok(Box::new(FakeProcess { created, image }))
        }
        fn listeners(&self) -> io::Result<Vec<(SocketAddr, u32)>> {
            Ok(self.listeners.clone())
        }
    }

    const POLICY: &str = r#"
[agy-session.w]
conversation = "conv-1"
allow_from = ["lead"]
reply_minutes = 30
"#;

    struct Fixture {
        _tmp: tempfile::TempDir,
        base: PathBuf,
    }

    impl Fixture {
        fn new(launcher_name: &str) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let base = fs::canonicalize(tmp.path()).unwrap();
            fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
            let root = base.join("root");
            Root::at(root.clone()).init().unwrap();
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
            let cfg = root.join(config::FILE);
            fs::write(&cfg, POLICY).unwrap();
            fs::set_permissions(&cfg, fs::Permissions::from_mode(0o600)).unwrap();
            let bin = base.join("bin");
            fs::create_dir(&bin).unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
            let cq = bin.join("cq");
            fs::write(&cq, b"cq-bin").unwrap();
            fs::set_permissions(&cq, fs::Permissions::from_mode(0o755)).unwrap();
            let server = bin.join(launcher_name);
            fs::write(&server, b"server-bin").unwrap();
            fs::set_permissions(&server, fs::Permissions::from_mode(0o755)).unwrap();
            Fixture { _tmp: tmp, base }
        }

        fn root(&self) -> PathBuf {
            self.base.join("root")
        }

        fn cq(&self) -> PathBuf {
            self.base.join("bin/cq")
        }

        fn server(&self, name: &str) -> PathBuf {
            self.base.join("bin").join(name)
        }
    }

    fn build_with(
        fx: &Fixture,
        launcher_name: &'static str,
        exe: PathBuf,
    ) -> Result<SessionInputs> {
        let server = fx.server(launcher_name);
        let env = |k: &str| match k {
            ADDRESS_VAR => Some(format!("127.0.0.1:{PORT}").into()),
            CONVERSATION_VAR => Some("conv-1".into()),
            AGENTAPI_VAR => Some(server.as_os_str().to_owned()),
            _ => None,
        };
        SessionInputs::build(
            NAME,
            Sources {
                build_root: Some(fx.root()),
                exe,
                pid: SELF,
                env: &env,
                system: Box::new(FakeSystem::new(launcher_name, server.clone())),
            },
        )
    }

    #[test]
    fn macos_session_inputs_accepts_all_launchers_and_catches_program_tamper() {
        for launcher in ["language_server", "antigravity", "agy"] {
            let fx = Fixture::new(launcher);
            let mut inputs = build_with(&fx, launcher, fx.cq()).unwrap();
            assert_eq!(inputs.conversation, "conv-1");
            assert!(inputs.link.program(), "{launcher}");

            // Same-size rewrite updates ctime and must be caught even with identical size.
            std::thread::sleep(Duration::from_millis(5));
            fs::write(fx.server(launcher), b"SERVER-BIN").unwrap();
            assert!(
                !inputs.link.program(),
                "{launcher}: same-size rewrite not caught"
            );
        }
    }

    #[test]
    fn macos_session_inputs_refuses_symlink_cq_and_hardlinked_config() {
        let fx = Fixture::new("language_server");
        let link = fx.base.join("bin/cq-link");
        symlink(fx.cq(), &link).unwrap();
        let e = build_with(&fx, "language_server", link).err().unwrap();
        assert_eq!(e.code, exit::USAGE);
        assert!(e.message.contains("symbolic link"), "{}", e.message);

        // Hard-linking config.toml raises st_nlink to 2 and is refused.
        let cfg = fx.root().join(config::FILE);
        fs::hard_link(&cfg, fx.base.join("cfg-hardlink")).unwrap();
        let e = build_with(&fx, "language_server", fx.cq()).err().unwrap();
        assert_eq!(e.code, exit::USAGE);
        assert!(e.message.contains("hard links"), "{}", e.message);
    }

    #[test]
    fn macos_admin_group_rule_on_program_vs_root_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(tmp.path()).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let fd: std::os::fd::OwnedFd = fs::File::open(&dir).unwrap().into();
        // SAFETY: no arguments.
        let me = unsafe { libc::geteuid() };
        // SAFETY: zeroed stat is valid.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        st.st_uid = me;
        st.st_mode = libc::S_IFDIR | 0o775;
        st.st_gid = 80; // admin

        // Accepted on a program's ancestor folder.
        imp::check_session_dir(&fd, &st, Some(me), &dir, true).unwrap();
        // Refused on root / config.toml (allow_admin_group = false).
        assert!(imp::check_session_dir(&fd, &st, Some(me), &dir, false).is_err());
        // Refused for staff (gid 20) even on a program's ancestor folder.
        st.st_gid = 20;
        assert!(imp::check_session_dir(&fd, &st, Some(me), &dir, true).is_err());
        // Refused when world-writable even with gid 80.
        st.st_gid = 80;
        st.st_mode = libc::S_IFDIR | 0o777;
        assert!(imp::check_session_dir(&fd, &st, Some(me), &dir, true).is_err());
    }

    #[test]
    fn macos_session_paths_refuse_acls_and_symlinks_and_accept_tmp_system_link() {
        let fx = Fixture::new("language_server");
        // A symlink parent folder is refused with "symbolic link".
        let linked_parent = fx.base.join("bin-link");
        symlink(fx.base.join("bin"), &linked_parent).unwrap();
        let e = build_with(&fx, "language_server", linked_parent.join("cq"))
            .err()
            .unwrap();
        assert_eq!(e.code, exit::USAGE);
        assert!(e.message.contains("symbolic link"), "{}", e.message);

        // An ACL allowing write on the queue root is refused.
        let chmod = |p: &Path, args: &[&str]| {
            let out = std::process::Command::new("/bin/chmod")
                .args(args)
                .arg(p)
                .output()
                .unwrap();
            assert!(out.status.success());
        };
        chmod(&fx.root(), &["+a", "everyone allow add_file"]);
        let e = build_with(&fx, "language_server", fx.cq()).err().unwrap();
        assert_eq!(e.code, exit::USAGE);
        assert!(e.message.contains("ACL"), "{}", e.message);
        chmod(&fx.root(), &["-N"]);

        // An ACL allowing write on a program's parent folder is refused.
        chmod(&fx.base.join("bin"), &["+a", "everyone allow add_file"]);
        let e = build_with(&fx, "language_server", fx.cq()).err().unwrap();
        assert_eq!(e.code, exit::USAGE);
        assert!(e.message.contains("ACL"), "{}", e.message);
        chmod(&fx.base.join("bin"), &["-N"]);

        // The root-owned `/tmp` -> `private/tmp` system symlink is accepted.
        let in_tmp = tempfile::tempdir_in("/tmp").unwrap();
        fs::set_permissions(in_tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let via_tmp = PathBuf::from("/tmp").join(in_tmp.path().file_name().unwrap());
        imp::pin_trusted(&via_tmp, false, None, &[]).unwrap();
    }

    #[test]
    fn macos_os_finds_this_process_and_its_listener() {
        let me = std::process::id();
        // SAFETY: no arguments.
        let ppid = unsafe { libc::getppid() } as u32;
        let procs = Os.processes().unwrap();
        assert!(procs.iter().any(|p| p.pid == me));
        assert!(
            procs.iter().any(|p| p.pid == ppid),
            "expected parent pid {ppid} in processes snapshot"
        );
        let proc = Os.open(me).unwrap();
        assert!(proc.alive());
        assert!(proc.image().unwrap().is_file());

        let sock = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = sock.local_addr().unwrap();
        let listeners = Os.listeners().unwrap();
        assert!(
            listeners.contains(&(addr, me)),
            "expected ({addr}, {me}) in listeners"
        );
    }
}
