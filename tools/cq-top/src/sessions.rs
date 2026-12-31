//! The Sessions screen's data: Claude Code sessions found from their transcripts in
//! `~/.claude/projects`, matched to running Claude processes and cq watchers by folder.
//! Codex chats and Antigravity CLI (Gemini) conversations get rows too; see `agents`.
//!
//! Read-only, like the rest of cq-top. Only counts, times, model names and session titles
//! are kept; message text is parsed past and never stored or shown. `git` runs with
//! optional locks off, so it never writes the index.

mod agents;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    env, fs,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Deserialize;

use super::{now_epoch, parse_ts};

/// Written to in the last 2 minutes: working.
pub const WORKING_SECS: i64 = 120;
/// Written to in the last 45 minutes: recent. Older is idle.
pub const RECENT_SECS: i64 = 45 * 60;
/// CPU use of a session's process tree that counts as working, in % of one core.
pub const WORKING_CPU: f32 = 5.0;
/// Subagent transcripts written in the last 10 minutes are counted in the Sub column.
pub const SUB_RECENT_SECS: i64 = 10 * 60;
/// A folder with no running Claude process is shown while its newest transcript is this new.
const SHOW_SECS: i64 = 24 * 3600;
/// `git` runs at most this often per folder.
const GIT_EVERY: Duration = Duration::from_secs(60);
/// A folder with no sign of change is still checked this often. This catches what leaves
/// no trace in the session or in the folder's git files, such as an edit by hand deep in
/// the tree.
const GIT_IDLE_EVERY: Duration = Duration::from_secs(15 * 60);
/// While a folder's session works but checks find no change, the time between checks
/// doubles from `GIT_EVERY` up to this.
const GIT_BACKOFF_MAX: Duration = Duration::from_secs(5 * 60);
/// The folder's git files are looked at (a few file times) at most this often per folder.
const GIT_PROBE_EVERY: Duration = Duration::from_secs(5);
/// A folder that no row has asked about for this long is no longer checked.
const GIT_FORGET: Duration = Duration::from_secs(120);
/// The background scan runs this often.
const SCAN_EVERY: Duration = Duration::from_secs(3);
/// How much of a transcript's end is read for the latest model and context, first and at most.
const TAIL_FIRST: u64 = 256 * 1024;
const TAIL_MAX: u64 = 4 * 1024 * 1024;
/// How much of a transcript's start is read for its folder and title.
const HEAD_MAX: u64 = 256 * 1024;

// ---------- prices ----------

/// USD per million tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Price {
    input: f64,
    output: f64,
    write_5m: f64,
    write_1h: f64,
    read: f64,
}

const fn p(input: f64, write_5m: f64, write_1h: f64, read: f64, output: f64) -> Price {
    Price {
        input,
        output,
        write_5m,
        write_1h,
        read,
    }
}

/// Claude API list prices, read on 28 October 2026 from
/// <https://platform.claude.com/docs/en/about-claude/pricing> ("Model pricing").
/// Keys are model names without `claude-` and without a date suffix.
/// The owner's plan is not billed per token, so the cost is an estimate of API list price.
/// Fast mode, batch and regional (1.1x) prices are not applied.
const PRICES: &[(&str, Price)] = &[
    ("fable-5-1", p(10.0, 12.5, 20.0, 0.25, 50.0)),
    ("mythos-5-1", p(10.0, 12.5, 20.0, 0.25, 50.0)),
    ("fable-5", p(10.0, 12.5, 20.0, 1.0, 50.0)),
    ("mythos-5", p(10.0, 12.5, 20.0, 1.0, 50.0)),
    ("opus-5-5", p(4.0, 5.0, 8.0, 0.20, 20.0)),
    ("opus-5", p(5.0, 6.25, 10.0, 0.50, 25.0)),
    ("opus-4-8", p(5.0, 6.25, 10.0, 0.50, 25.0)),
    ("opus-4-7", p(5.0, 6.25, 10.0, 0.50, 25.0)),
    ("opus-4-6", p(5.0, 6.25, 10.0, 0.50, 25.0)),
    ("opus-4-5", p(5.0, 6.25, 10.0, 0.50, 25.0)),
    ("opus-4-1", p(15.0, 18.75, 30.0, 1.50, 75.0)),
    ("opus-4", p(15.0, 18.75, 30.0, 1.50, 75.0)),
    ("sonnet-5-5", p(2.0, 2.5, 4.0, 0.10, 10.0)),
    ("sonnet-5", p(2.0, 2.5, 4.0, 0.20, 10.0)),
    ("sonnet-4-6", p(3.0, 3.75, 6.0, 0.30, 15.0)),
    ("sonnet-4-5", p(3.0, 3.75, 6.0, 0.30, 15.0)),
    ("sonnet-4", p(3.0, 3.75, 6.0, 0.30, 15.0)),
    ("haiku-4-5", p(1.0, 1.25, 2.0, 0.10, 5.0)),
    ("3-5-haiku", p(0.80, 1.0, 1.60, 0.08, 4.0)),
];
/// Haiku 5.5 is priced per request by prompt length (input + cache writes + cache reads).
const HAIKU_5_5_SMALL: Price = p(0.10, 0.125, 0.20, 0.01, 0.50);
const HAIKU_5_5_LARGE: Price = p(0.50, 0.625, 1.0, 0.05, 2.50);
const HAIKU_5_5_LIMIT: u64 = 100_000;

/// `claude-opus-5-5` -> `opus-5-5`; also drops a date suffix (`-20251001`) and `[1m]`.
pub fn short_model(model: &str) -> String {
    let m = model.trim().trim_end_matches("[1m]");
    let m = m.strip_prefix("claude-").unwrap_or(m);
    match m.rsplit_once('-') {
        Some((head, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => {
            head.to_string()
        }
        _ => m.to_string(),
    }
}

/// The price of one request, or `None` for a model not in the table.
pub fn price(model: &str, prompt: u64) -> Option<Price> {
    let short = short_model(model);
    if short == "haiku-5-5" {
        return Some(if prompt > HAIKU_5_5_LIMIT {
            HAIKU_5_5_LARGE
        } else {
            HAIKU_5_5_SMALL
        });
    }
    PRICES.iter().find(|(k, _)| *k == short).map(|(_, p)| *p)
}

// ---------- transcript lines ----------

#[derive(Deserialize, Default, Clone, Copy, Debug)]
/// How many of the cache writes went to the 1-hour cache; the rest are 5-minute writes.
struct CacheCreation {
    #[serde(default)]
    ephemeral_1h_input_tokens: Option<u64>,
}

/// The `usage` of one API response.
#[derive(Deserialize, Default, Clone, Copy, Debug)]
pub struct Usage {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation: Option<CacheCreation>,
}

impl Usage {
    /// What the model read: input + cache writes + cache reads. The latest one is the context.
    pub fn prompt(&self) -> u64 {
        self.input_tokens.unwrap_or(0)
            + self.cache_creation_input_tokens.unwrap_or(0)
            + self.cache_read_input_tokens.unwrap_or(0)
    }

    pub fn total(&self) -> u64 {
        self.prompt() + self.output_tokens.unwrap_or(0)
    }

    /// The cost in USD at `p`. Cache writes are split into 5-minute and 1-hour writes when
    /// the line says how; otherwise they count as 5-minute writes.
    pub fn cost(&self, p: Price) -> f64 {
        let writes = self.cache_creation_input_tokens.unwrap_or(0);
        let (w5m, w1h) = match self.cache_creation {
            Some(c) => {
                let w1h = c.ephemeral_1h_input_tokens.unwrap_or(0).min(writes);
                (writes - w1h, w1h)
            }
            None => (writes, 0),
        };
        let m = |tokens: u64, usd: f64| tokens as f64 * usd / 1_000_000.0;
        m(self.input_tokens.unwrap_or(0), p.input)
            + m(self.output_tokens.unwrap_or(0), p.output)
            + m(w5m, p.write_5m)
            + m(w1h, p.write_1h)
            + m(self.cache_read_input_tokens.unwrap_or(0), p.read)
    }
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Option<Usage>,
}

/// The parts of a transcript line cq-top uses. Everything else, message text included, is
/// skipped by the parser.
#[derive(Deserialize)]
struct Line {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    timestamp: Option<String>,
    #[serde(rename = "requestId", default)]
    request_id: Option<String>,
    #[serde(default)]
    message: Option<Message>,
}

/// One real API response: (dedupe key, time, model, usage). `<synthetic>` lines are not
/// API calls and give `None`, as does any line that is not an assistant message.
fn assistant(line: &str) -> Option<(Option<String>, Option<i64>, String, Usage)> {
    // Cheap test first: most of a transcript's bytes are tool results in user lines.
    if !line.contains("\"type\":\"assistant\"") {
        return None;
    }
    let l: Line = serde_json::from_str(line).ok()?;
    if l.kind != "assistant" {
        return None;
    }
    let msg = l.message?;
    let model = msg.model?;
    if model == "<synthetic>" {
        return None;
    }
    let usage = msg.usage?;
    let ts = l.timestamp.as_deref().and_then(iso_secs);
    Some((msg.id.or(l.request_id), ts, model, usage))
}

/// `2026-10-28T00:19:18.797Z` -> epoch seconds (the fraction is dropped).
fn iso_secs(s: &str) -> Option<i64> {
    parse_ts(s.split(['.', 'Z']).next()?)
}

/// The model and context of the newest assistant line.
#[derive(Clone, Debug, PartialEq)]
pub struct Latest {
    pub model: String,
    pub context: u64,
}

/// Running totals for one transcript file. Only bytes appended since the last read are
/// read; a file that shrank is read again from the start.
#[derive(Default, Debug)]
pub struct Tally {
    /// Bytes read so far; always just after a newline.
    offset: u64,
    /// The local midnight that `tokens` and `cost` count from.
    day: i64,
    /// Message ids already counted today: one response is written as several lines.
    seen: HashSet<String>,
    pub tokens: u64,
    pub cost: f64,
    /// A line today had a model with no price, so `cost` is incomplete.
    pub unpriced: bool,
    pub latest: Option<Latest>,
}

impl Tally {
    /// Brings the tally up to date with the file. `today` is local midnight, epoch seconds.
    pub fn update(&mut self, path: &Path, today: i64) {
        let Ok(meta) = fs::metadata(path) else {
            return;
        };
        let (len, mtime) = (meta.len(), mtime_of(&meta));
        if len < self.offset {
            *self = Tally::default();
        }
        if self.day != today {
            // Everything already read was written before this midnight; keep the offset.
            self.day = today;
            self.seen.clear();
            self.tokens = 0;
            self.cost = 0.0;
            self.unpriced = false;
        }
        if self.offset == 0 && mtime < today {
            // Nothing in the file is from today: the tail is enough.
            self.latest = tail_latest(path, len);
            self.offset = len;
            return;
        }
        let mut offset = self.offset;
        read_lines(path, &mut offset, len, |line| self.add(line));
        self.offset = offset;
    }

    fn add(&mut self, line: &str) {
        let Some((key, ts, model, usage)) = assistant(line) else {
            return;
        };
        self.latest = Some(Latest {
            model: model.clone(),
            context: usage.prompt(),
        });
        if ts.is_none_or(|t| t < self.day) {
            return;
        }
        if let Some(k) = key
            && !self.seen.insert(k)
        {
            return;
        }
        self.tokens += usage.total();
        match price(&model, usage.prompt()) {
            Some(p) => self.cost += usage.cost(p),
            None => self.unpriced = true,
        }
    }
}

/// Reads the whole lines of `path` from `offset` up to `len`, and moves `offset` past them.
fn read_lines(path: &Path, offset: &mut u64, len: u64, mut each: impl FnMut(&str)) {
    if len <= *offset {
        return;
    }
    let Ok(mut file) = fs::File::open(path) else {
        return;
    };
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return;
    }
    let mut reader = BufReader::new(file.take(len - *offset));
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            // A line still being written is read next time, whole.
            Ok(_) if buf.last() != Some(&b'\n') => break,
            Ok(n) => {
                *offset += n as u64;
                if let Ok(line) = std::str::from_utf8(&buf) {
                    each(line);
                }
            }
        }
    }
}

/// The newest assistant line in the last part of a file, reading more of it when needed.
fn tail_latest(path: &Path, len: u64) -> Option<Latest> {
    tail_find(path, len, |l| {
        assistant(l).map(|(_, _, model, usage)| Latest {
            model,
            context: usage.prompt(),
        })
    })
}

/// The newest line in the last part of a file for which `find` gives a value, reading more
/// of the file when needed, up to `TAIL_MAX`.
fn tail_find<T>(path: &Path, len: u64, find: impl Fn(&str) -> Option<T>) -> Option<T> {
    let mut file = fs::File::open(path).ok()?;
    let mut size = TAIL_FIRST;
    loop {
        let start = len.saturating_sub(size);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut buf = Vec::new();
        file.by_ref().take(len - start).read_to_end(&mut buf).ok()?;
        let text = String::from_utf8_lossy(&buf);
        let mut lines: Vec<&str> = text.split('\n').collect();
        if start > 0 {
            // The first piece is the end of a line that began before `start`.
            lines.remove(0);
        }
        if let Some(found) = lines.iter().rev().find_map(|l| find(l)) {
            return Some(found);
        }
        if start == 0 || size >= TAIL_MAX {
            return None;
        }
        size *= 4;
    }
}

#[derive(Deserialize)]
struct HeadLine {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(rename = "customTitle", default)]
    custom_title: Option<String>,
}

/// From the start of a transcript: the session's folder (the first `cwd` that encodes to
/// `encoded`, so a later `cd` does not count) and a `custom-title` line's title.
fn head_info(path: &Path, encoded: &str) -> (Option<PathBuf>, Option<String>) {
    let mut buf = Vec::new();
    if let Ok(f) = fs::File::open(path) {
        let _ = f.take(HEAD_MAX).read_to_end(&mut buf);
    }
    let text = String::from_utf8_lossy(&buf);
    let (mut folder, mut title) = (None, None);
    // The last piece may be cut short; it is skipped by the parser.
    for line in text.split('\n') {
        if !line.contains("\"cwd\"") && !line.contains("\"custom-title\"") {
            continue;
        }
        let Ok(h) = serde_json::from_str::<HeadLine>(line) else {
            continue;
        };
        if h.kind == "custom-title" && title.is_none() {
            title = h.custom_title;
        }
        if folder.is_none()
            && let Some(cwd) = h.cwd
            && same_key(&encode(Path::new(&cwd)), encoded)
        {
            folder = Some(PathBuf::from(cwd));
        }
        if folder.is_some() && title.is_some() {
            break;
        }
    }
    (folder, title)
}

// ---------- folders and names ----------

/// A project folder as Claude Code names its transcripts folder: every character that is
/// not an ASCII letter or digit becomes `-`. A trailing separator is dropped first.
pub fn encode(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.trim_end_matches(['/', '\\'])
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// The key of a working folder, as the Sessions screen matches folders.
pub fn folder_key(path: &Path) -> String {
    key(&encode(path))
}

/// Windows and macOS folders are normally not case-sensitive, so `d:\` and `D:\`, or
/// `/Users/Me/Code` and `/Users/me/code`, are the same folder. On macOS, `/var` and `/tmp`
/// link to `/private/var` and `/private/tmp`, so strip a leading `-private` before `-var` or
/// `-tmp` to match a process's canonical working folder with a transcript path.
fn key_for(encoded: &str, windows: bool, macos: bool) -> String {
    if windows {
        encoded.to_ascii_lowercase()
    } else if macos {
        let lower = encoded.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("-private")
            && (rest == "-var"
                || rest == "-tmp"
                || rest.starts_with("-var-")
                || rest.starts_with("-tmp-"))
        {
            rest.to_string()
        } else {
            lower
        }
    } else {
        encoded.to_string()
    }
}

fn key(encoded: &str) -> String {
    key_for(encoded, cfg!(windows), cfg!(target_os = "macos"))
}

fn same_key(a: &str, b: &str) -> bool {
    key(a) == key(b)
}

/// The folder's last part; for a worktree in `<repo>/.claude/worktrees/<X>`, `<repo>/<X>`.
pub fn folder_label(path: &Path) -> String {
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .filter(|c| !c.is_empty() && c != "\\" && c != "/")
        .collect();
    let n = parts.len();
    if n >= 4 && parts[n - 3] == ".claude" && parts[n - 2] == "worktrees" {
        return format!("{}/{}", parts[n - 4], parts[n - 1]);
    }
    parts.last().cloned().unwrap_or_default()
}

/// The name order: the cq name whose watcher runs in the folder, then the session's custom
/// title without a leading `RC: `, then the folder label.
pub fn display_name(watcher: Option<&str>, title: Option<&str>, folder: &str) -> String {
    if let Some(w) = watcher.filter(|w| !w.is_empty()) {
        return w.to_string();
    }
    if let Some(t) = title.map(str::trim).filter(|t| !t.is_empty()) {
        return t.strip_prefix("RC: ").unwrap_or(t).trim().to_string();
    }
    folder.to_string()
}

/// The name in `cq watch --as NAME` (or `--as=NAME`), from a process's arguments.
fn watch_name(args: &[String]) -> Option<String> {
    if !args.iter().any(|a| a == "watch") {
        return None;
    }
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--as" {
            return it.next().cloned();
        }
        if let Some(n) = a.strip_prefix("--as=") {
            return Some(n.to_string());
        }
    }
    None
}

/// The mode of a `cq watch` process, from its arguments: `--to-inbox` posts into the
/// session's inbox, `--to-codex` wakes a Codex chat, `--to-agy` an Antigravity CLI
/// conversation, else the watcher prints for a Monitor.
fn watch_mode(args: &[String]) -> cq::members::Mode {
    let has = |flag: &str| {
        args.iter()
            .any(|a| a == flag || a.strip_prefix(flag).is_some_and(|v| v.starts_with('=')))
    };
    if has("--to-codex") {
        cq::members::Mode::Codex
    } else if args.iter().any(|a| a == "--to-agy-session") {
        cq::members::Mode::AgySession
    } else if has("--to-agy") {
        cq::members::Mode::Agy
    } else if args.iter().any(|a| a == "--to-inbox") {
        cq::members::Mode::Inbox
    } else {
        cq::members::Mode::Monitor
    }
}

// ---------- the state rule ----------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum State {
    Working,
    Recent,
    #[default]
    Idle,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::Working => "working",
            State::Recent => "recent",
            State::Idle => "idle",
        }
    }
}

/// Working: a transcript or subagent transcript was written in the last 2 minutes, or the
/// session's process tree uses at least 5 % of one core. Recent: written in the last
/// 45 minutes. Idle: older. `last_write` is the newest of the transcript and its subagents.
pub fn state(now: i64, last_write: i64, cpu: Option<f32>) -> State {
    let ago = now - last_write;
    if ago <= WORKING_SECS || cpu.is_some_and(|c| c >= WORKING_CPU) {
        State::Working
    } else if ago <= RECENT_SECS {
        State::Recent
    } else {
        State::Idle
    }
}

/// An idle session with cq messages waiting or claimed: something is not being picked up.
pub fn warn(state: State, waiting: usize, claimed: usize) -> bool {
    state == State::Idle && waiting + claimed > 0
}

/// Above this many tokens in the newest reply's prompt, the context cell is a warning.
pub const CONTEXT_WARN: u64 = 150_000;
/// Above this many, the context cell is an error.
pub const CONTEXT_BAD: u64 = 250_000;

/// How full a session's context is, for the colour of its context cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    Normal,
    Warn,
    Bad,
}

/// `CONTEXT_WARN` or fewer tokens is normal, more is a warning, and more than `CONTEXT_BAD`
/// is an error.
pub fn context(tokens: u64) -> Context {
    if tokens > CONTEXT_BAD {
        Context::Bad
    } else if tokens > CONTEXT_WARN {
        Context::Warn
    } else {
        Context::Normal
    }
}

// ---------- git ----------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Change {
    Commit,
    Edit,
}

impl Change {
    pub fn label(self) -> &'static str {
        match self {
            Change::Commit => "commit",
            Change::Edit => "edit",
        }
    }
}

/// The newest of the last commit on the folder's own `HEAD` (its worktree, not the whole
/// repo) and the newest change to a file `git status` lists there. `None` outside a repo or without `git`.
pub fn last_change(folder: &Path) -> Option<(Change, i64)> {
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(folder)
            .args(args)
            // Read-only: `git status` would otherwise refresh and write the index.
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| o.stdout)
    };
    let commit = git(&["log", "-1", "--format=%ct", "HEAD"])
        .and_then(|o| String::from_utf8_lossy(&o).trim().parse::<i64>().ok())
        .map(|t| (Change::Commit, t));

    // Porcelain paths are relative to the top of the worktree.
    let top = git(&["rev-parse", "--show-toplevel"])
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o).trim()));
    let edit = top.and_then(|top| {
        let out = git(&["status", "--porcelain", "-z"])?;
        let mut fields = out.split(|b| *b == 0);
        let mut newest = None;
        while let Some(f) = fields.next() {
            if f.len() < 4 {
                continue;
            }
            // A rename or copy is followed by its old path.
            if matches!(f[0], b'R' | b'C') || matches!(f[1], b'R' | b'C') {
                fields.next();
            }
            let path = top.join(String::from_utf8_lossy(&f[3..]).trim_end_matches('/'));
            if let Ok(meta) = fs::symlink_metadata(&path) {
                newest = newest.max(Some(mtime_of(&meta)));
            }
        }
        newest.map(|t| (Change::Edit, t))
    });
    match (commit, edit) {
        (Some(c), Some(e)) => Some(if e.1 > c.1 { e } else { c }),
        (c, e) => c.or(e),
    }
}

/// Cheap signs that a folder changed, without walking its tree: the modification time and
/// size of the folder itself and of its worktree's `HEAD`, `index` and `logs/HEAD`. A
/// commit, a checkout, a reset, `git add` and a new or deleted file directly in the folder
/// change one of them. An edit deep in the tree does not.
#[derive(Clone, Debug, PartialEq)]
struct Stamp(Vec<Option<(SystemTime, u64)>>);

/// The worktree's own git folder for `folder`: the nearest `.git` above it, a folder, or a
/// file that names the folder (`gitdir: PATH`) as in a linked worktree.
fn git_dir(folder: &Path) -> Option<PathBuf> {
    folder.ancestors().find_map(|dir| {
        let dot = dir.join(".git");
        let meta = fs::metadata(&dot).ok()?;
        if meta.is_dir() {
            return Some(dot);
        }
        let text = fs::read_to_string(&dot).ok()?;
        let named = text.lines().next()?.strip_prefix("gitdir:")?.trim();
        Some(dir.join(named))
    })
}

fn stamp(folder: &Path) -> Stamp {
    let of = |p: &Path| {
        fs::metadata(p)
            .ok()
            .map(|m| (m.modified().unwrap_or(UNIX_EPOCH), m.len()))
    };
    let mut parts = vec![of(folder)];
    if let Some(dir) = git_dir(folder) {
        for name in ["HEAD", "index", "logs/HEAD"] {
            parts.push(of(&dir.join(name)));
        }
    }
    Stamp(parts)
}

#[derive(Clone, Default)]
struct GitEntry {
    checked: Option<Instant>,
    result: Option<(Change, i64)>,
    /// When a row last asked for this folder.
    asked: Option<Instant>,
    /// The newest session activity in the folder (`Row::active`) that a row has reported.
    active: i64,
    /// `active` and the stamp, as they were just before the last check.
    active_at_check: i64,
    stamp_at_check: Option<Stamp>,
    /// When the stamp was last read.
    probed: Option<Instant>,
    /// The least time between checks prompted by session activity: see `next_backoff`.
    /// Zero (never checked) counts as `GIT_EVERY`.
    backoff: Duration,
}

type GitCache = Arc<Mutex<HashMap<PathBuf, GitEntry>>>;

/// How the Last change column is filled.
enum Git {
    /// Not at all (tests).
    #[cfg(test)]
    Off,
    /// Inline, once per folder (a one-shot export).
    Inline(HashMap<PathBuf, Option<(Change, i64)>>),
    /// From a background thread: see `git_due`.
    Background(GitCache),
}

/// Whether a folder is due for a `git` check. Never within `GIT_EVERY` of the last check.
/// After that: when it was never checked, when `GIT_IDLE_EVERY` has passed, when its
/// session has written since the last check and `backoff` has passed, or when `stamp`
/// (read only if the other reasons do not apply) differs from the stamp at the last check.
fn git_due(e: &GitEntry, now: Instant, stamp: impl FnOnce() -> Stamp) -> bool {
    let Some(checked) = e.checked else {
        return true;
    };
    let since = now.saturating_duration_since(checked);
    if since < GIT_EVERY {
        return false;
    }
    since >= GIT_IDLE_EVERY
        || (e.active > e.active_at_check && since >= e.backoff)
        || e.stamp_at_check.as_ref() != Some(&stamp())
}

/// The back-off after a check: back to `GIT_EVERY` when the check found a change (a new
/// result or a changed stamp), else double, up to `GIT_BACKOFF_MAX`: 1, 2, 4, 5, 5
/// minutes.
fn next_backoff(prev: Duration, changed: bool) -> Duration {
    if changed {
        GIT_EVERY
    } else {
        (prev.max(GIT_EVERY) * 2).min(GIT_BACKOFF_MAX)
    }
}

/// Forgets folders no row has asked about for `GIT_FORGET`, and lists the others that are
/// past `GIT_EVERY`, oldest check first (never checked before all).
fn git_candidates(c: &mut HashMap<PathBuf, GitEntry>, now: Instant) -> Vec<PathBuf> {
    c.retain(|_, e| {
        e.asked
            .is_some_and(|t| now.saturating_duration_since(t) < GIT_FORGET)
    });
    let mut v: Vec<_> = c
        .iter()
        .filter(|(_, e)| {
            e.checked
                .is_none_or(|t| now.saturating_duration_since(t) >= GIT_EVERY)
        })
        .map(|(p, e)| (e.checked, p.clone()))
        .collect();
    v.sort();
    v.into_iter().map(|(_, p)| p).collect()
}

/// Runs `git` for the folders the scanner asks about, oldest check first, when `git_due`
/// says so. Before 0.7.0 it walked the whole tree (`git status`) for every folder every
/// minute, which read tens of thousands of files a minute for idle sessions.
fn git_worker(cache: GitCache) {
    loop {
        let now = Instant::now();
        let candidates = git_candidates(&mut cache.lock().unwrap_or_else(|e| e.into_inner()), now);
        let mut ran = false;
        for folder in candidates {
            let Some(e) = cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&folder)
                .cloned()
            else {
                continue;
            };
            // The stamp is read outside the lock, and at most every `GIT_PROBE_EVERY`;
            // between reads it counts as unchanged.
            let may_probe = e
                .probed
                .is_none_or(|t| now.saturating_duration_since(t) >= GIT_PROBE_EVERY);
            let mut read = None;
            let due = git_due(&e, now, || {
                if may_probe {
                    read.insert(stamp(&folder)).clone()
                } else {
                    e.stamp_at_check.clone().unwrap_or(Stamp(Vec::new()))
                }
            });
            if read.is_some()
                && let Some(entry) = cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(&folder)
            {
                entry.probed = Some(now);
            }
            if !due {
                continue;
            }
            // Read before `git` runs, so a change made during the run shows next time.
            let before = read.unwrap_or_else(|| stamp(&folder));
            let result = last_change(&folder);
            if let Some(entry) = cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(&folder)
            {
                let changed = e.result != result || e.stamp_at_check.as_ref() != Some(&before);
                entry.backoff = next_backoff(e.backoff, changed);
                entry.checked = Some(Instant::now());
                entry.result = result;
                entry.active_at_check = e.active;
                entry.stamp_at_check = Some(before);
            }
            ran = true;
            break;
        }
        if !ran {
            thread::sleep(Duration::from_secs(1));
        }
    }
}

// ---------- processes ----------

/// A core at least this busy (% of that core) counts in the busy-cores figure.
pub const BUSY_CORE: f32 = 50.0;
/// Samples kept for the CPU and Memory graphs: 6 minutes at one per scan.
pub const HISTORY: usize = 120;

/// Whole-computer figures for the CPU and Memory boxes at the top.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    /// 0 to 100, all cores together.
    pub cpu: f32,
    pub cores: usize,
    /// Cores at `BUSY_CORE` % or more.
    pub busy_cores: usize,
    pub mem_used: u64,
    pub mem_total: u64,
    pub mem_available: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    /// Claude processes and the processes below them (see `owners`): % of one core, and
    /// bytes.
    pub claude_cpu: f32,
    pub claude_mem: u64,
    pub claude_procs: usize,
    /// Codex processes and the processes below them, the same way.
    pub codex_cpu: f32,
    pub codex_mem: u64,
    pub codex_procs: usize,
}

/// `part` as a % of `total`, 0 to 100; an empty total gives 0.
fn percent(part: f64, total: f64) -> f32 {
    if total > 0.0 {
        (100.0 * part / total).clamp(0.0, 100.0) as f32
    } else {
        0.0
    }
}

impl Machine {
    /// Claude's CPU as a % of the whole computer, on the same scale as `cpu`.
    pub fn claude_share(&self) -> f32 {
        percent(f64::from(self.claude_cpu), 100.0 * self.cores as f64)
    }

    /// Codex's CPU as a % of the whole computer, on the same scale as `cpu`.
    pub fn codex_share(&self) -> f32 {
        percent(f64::from(self.codex_cpu), 100.0 * self.cores as f64)
    }

    pub fn sample(&self) -> Sample {
        let total = self.mem_total as f64;
        Sample {
            cpu: self.cpu.clamp(0.0, 100.0),
            claude_cpu: self.claude_share(),
            codex_cpu: self.codex_share(),
            mem: percent(self.mem_used as f64, total),
            claude_mem: percent(self.claude_mem as f64, total),
            codex_mem: percent(self.codex_mem as f64, total),
        }
    }

    /// The CPU box's figures: (label, value).
    pub fn cpu_figures(&self) -> [(&'static str, String); 5] {
        [
            ("Total", format!("{:.1}%", self.cpu)),
            ("Claude", format!("{:.1}%", self.claude_share())),
            ("Codex", format!("{:.1}%", self.codex_share())),
            ("Busy cores", self.busy_cores.to_string()),
            ("Cores", self.cores.to_string()),
        ]
    }

    /// The Memory box's figures: (label, value).
    pub fn mem_figures(&self) -> [(&'static str, String); 5] {
        [
            ("Used", of_gb(self.mem_used, self.mem_total)),
            ("Available", gb(self.mem_available)),
            ("Swap", of_gb(self.swap_used, self.swap_total)),
            ("Claude", gb(self.claude_mem)),
            ("Codex", gb(self.codex_mem)),
        ]
    }
}

/// One point on the graphs, every figure 0 to 100 % of the whole computer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    pub cpu: f32,
    pub claude_cpu: f32,
    pub codex_cpu: f32,
    pub mem: f32,
    pub claude_mem: f32,
    pub codex_mem: f32,
}

/// The newest `cap` samples, oldest first. Lives only in the running view.
#[derive(Debug)]
pub struct History {
    cap: usize,
    samples: VecDeque<Sample>,
}

impl History {
    pub fn new(cap: usize) -> History {
        History {
            cap: cap.max(1),
            samples: VecDeque::with_capacity(cap.max(1)),
        }
    }

    pub fn push(&mut self, s: Sample) {
        if self.samples.len() == self.cap {
            self.samples.pop_front();
        }
        self.samples.push_back(s);
    }

    pub fn to_vec(&self) -> Vec<Sample> {
        self.samples.iter().copied().collect()
    }
}

/// What the process list says, keyed by encoded folder.
#[derive(Default)]
struct Procs {
    machine: Machine,
    /// (agent, folder) -> (real folder, CPU % of one core, memory) of the agent's session
    /// processes in that folder and their descendants.
    sessions: HashMap<(Agent, String), (PathBuf, f32, u64)>,
    /// (agent, session folder) -> cq name of its watcher; see `match_watchers`.
    /// `--to-codex` and `--to-agy` watchers are not here.
    watchers: HashMap<(Option<Agent>, String), String>,
    /// The thread in `cq watch --to-codex THREAD` (an ID or a thread name) -> cq name.
    codex_threads: HashMap<String, String>,
    /// The conversation ID in `cq watch --to-agy ID` -> cq name.
    agy_conversations: HashMap<String, String>,
    /// cq name -> mode, from the arguments of its `cq watch` process.
    modes: HashMap<String, cq::members::Mode>,
}

/// One process, as far as watcher matching needs it.
struct ProcInfo {
    parent: Option<sysinfo::Pid>,
    /// A session process: Claude Code (named `claude`, not a `--type=` helper), a Codex chat
    /// in a terminal (see `codex_chat`) or the Antigravity CLI (`agy`, not a `-p` turn).
    /// `None` for any other process.
    session: Option<Agent>,
    cwd: Option<PathBuf>,
}

/// `codex` subcommands that are not a chat in a terminal: the app's servers, one-shot runs
/// (`cq watch --to-codex` runs `codex queue`) and tools.
const CODEX_NOT_CHAT: &[&str] = &[
    "app-server",
    "exec-server",
    "mcp-server",
    "exec",
    "e",
    "queue",
    "login",
    "logout",
    "mcp",
    "apply",
    "a",
    "sandbox",
    "debug",
    "completion",
    "cloud",
];

/// A `codex` process that is a chat in a terminal, from its arguments (the program first).
fn codex_chat(args: &[String]) -> bool {
    !args
        .iter()
        .skip(1)
        .any(|a| CODEX_NOT_CHAT.contains(&a.as_str()))
}

/// An `agy` process that is a conversation, not a one-shot `-p` turn such as those
/// `cq watch --to-agy` starts.
fn agy_chat(args: &[String]) -> bool {
    !args.iter().skip(1).any(|a| a == "-p")
}

/// The value of `flag` in a command line: `FLAG VALUE` or `FLAG=VALUE`.
fn flag_value(args: &[String], flag: &str) -> Option<String> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == flag {
            return it.next().cloned();
        }
        if let Some(v) = a.strip_prefix(flag).and_then(|v| v.strip_prefix('=')) {
            return Some(v.to_string());
        }
    }
    None
}

/// The thread in `cq watch --to-codex THREAD` (or `--to-codex=THREAD`).
fn codex_thread(args: &[String]) -> Option<String> {
    flag_value(args, "--to-codex")
}

/// The conversation in `cq watch --to-agy ID` (or `--to-agy=ID`).
fn agy_conversation(args: &[String]) -> Option<String> {
    flag_value(args, "--to-agy")
}

/// How far up a watcher's parents to look for its session: `cq` runs under a few shells.
const ANCESTRY_STEPS: usize = 10;

/// (agent, folder key) -> cq name, for watchers given as (watcher pid, name), first name wins.
/// A watcher belongs to the nearest session process among its parents, because `cq watch`
/// often runs in another folder than its session, and the agent is that session's. Without
/// one, it belongs to its own working folder, with no agent. The agent keeps a Claude
/// session's watcher off an Antigravity CLI row in the same folder, and the other way round.
fn match_watchers(
    table: &HashMap<sysinfo::Pid, ProcInfo>,
    watchers: impl IntoIterator<Item = (sysinfo::Pid, String)>,
) -> HashMap<(Option<Agent>, String), String> {
    let mut out = HashMap::new();
    for (pid, name) in watchers {
        let mut up = table.get(&pid).and_then(|p| p.parent);
        let mut owner = None;
        for _ in 0..ANCESTRY_STEPS {
            let Some(p) = up.and_then(|u| table.get(&u)) else {
                break;
            };
            if let (Some(agent), Some(cwd)) = (p.session, p.cwd.as_deref()) {
                owner = Some((Some(agent), cwd));
                break;
            }
            up = p.parent;
        }
        if let Some((agent, dir)) = owner.or_else(|| Some((None, table.get(&pid)?.cwd.as_deref()?)))
        {
            out.entry((agent, key(&encode(dir)))).or_insert(name);
        }
    }
    out
}

/// Who a process counts for in the CPU and Memory boxes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Claude,
    Codex,
}

/// True when `exe` lives inside a macOS application bundle named `bundle` (lower case), such
/// as `/Applications/Claude.app/Contents/...`.
fn in_macos_app(exe: Option<&Path>, bundle: &str) -> bool {
    let parts: Vec<String> = exe
        .into_iter()
        .flat_map(Path::components)
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    parts
        .windows(2)
        .any(|w| w[0] == bundle && w[1] == "contents")
}

/// True when `exe` is the macOS Claude desktop app's Electron host
/// (`.../Claude.app/Contents/MacOS/Claude`), and not a Claude Code session binary bundled
/// under `.../claude-code/<version>/[<hash>/]claude.app/Contents/MacOS/claude`.
fn is_claude_desktop_host(exe: Option<&Path>) -> bool {
    let parts: Vec<String> = exe
        .into_iter()
        .flat_map(Path::components)
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    let n = parts.len();
    n >= 4
        && parts[n - 4..] == ["claude.app", "contents", "macos", "claude"]
        && !parts.iter().any(|p| p == "claude-code")
}

/// Which agent session `stem` (lower case, without `.exe`) represents, if any.
/// `args` is called only for matching agent process names.
fn session_agent(
    stem: &str,
    exe: Option<&Path>,
    args: impl FnOnce() -> Vec<String>,
    macos: bool,
) -> Option<Agent> {
    let is_electron_helper = |a: &[String]| a.iter().any(|arg| arg.starts_with("--type="));
    match stem {
        // Electron helpers (`--type=renderer` and so on) and the macOS desktop app shell
        // (`Claude.app/Contents/MacOS/Claude`) are not sessions. Desktop sessions bundled under
        // `claude-code/.../claude.app/Contents/MacOS/claude` are sessions.
        "claude" => {
            if is_claude_desktop_host(exe) {
                return None;
            }
            let a = args();
            (!is_electron_helper(&a)).then_some(Agent::Claude)
        }
        "codex" => codex_chat(&args()).then_some(Agent::Codex),
        "agy" => agy_chat(&args()).then_some(Agent::Gemini),
        // Homebrew's `antigravity-cli` cask wraps a binary named `antigravity` on macOS.
        // Keep this macOS-only so Windows `Antigravity.exe` (the desktop app) is not matched.
        "antigravity" if macos => {
            if in_macos_app(exe, "antigravity.app") {
                return None;
            }
            let a = args();
            (!is_electron_helper(&a) && agy_chat(&a)).then_some(Agent::Gemini)
        }
        _ => None,
    }
}

/// Claude or Codex, by a process's own name (lower case, without `.exe`) and executable,
/// before its parents are looked at. Claude is a process named `claude` or inside
/// `Claude.app/Contents`. Codex is a process named `codex` or `codex-…`, or one whose
/// executable is in a folder named `OpenAI.Codex_…` (the Codex app on Windows, whose main
/// process is `ChatGPT.exe`), `OpenAI/Codex` (the programs the app installs), `.codex`
/// (Codex's home folder) or `Codex.app`.
fn own_owner(stem: &str, exe: Option<&Path>) -> Option<Owner> {
    if stem == "claude" {
        return Some(Owner::Claude);
    }
    if stem == "codex" || stem.starts_with("codex-") {
        return Some(Owner::Codex);
    }
    if in_macos_app(exe, "claude.app") {
        return Some(Owner::Claude);
    }
    let parts: Vec<String> = exe
        .into_iter()
        .flat_map(Path::components)
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    let codex = parts
        .iter()
        .any(|p| p.starts_with("openai.codex_") || p == ".codex" || p == "codex.app")
        || parts
            .windows(2)
            .any(|w| w[0] == "openai" && w[1] == "codex");
    codex.then_some(Owner::Codex)
}

/// `roots` and every process below them, each once. A process that is not a root and for
/// which `stop` is true is left out, with everything below it.
fn tree(
    roots: impl IntoIterator<Item = sysinfo::Pid>,
    children: &HashMap<sysinfo::Pid, Vec<sysinfo::Pid>>,
    stop: impl Fn(sysinfo::Pid) -> bool,
) -> HashSet<sysinfo::Pid> {
    let mut seen = HashSet::new();
    let mut stack: Vec<_> = roots.into_iter().collect();
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        let below = children.get(&pid).into_iter().flatten().copied();
        stack.extend(below.filter(|c| !stop(*c)));
    }
    seen
}

/// The processes that count for Claude and for Codex. A process counts for the nearest
/// Claude or Codex process among itself and its parents, so none counts for both: a Codex
/// started by a Claude session counts for Codex, with everything below it.
fn owners(
    own: &HashMap<sysinfo::Pid, Owner>,
    children: &HashMap<sysinfo::Pid, Vec<sysinfo::Pid>>,
) -> (HashSet<sysinfo::Pid>, HashSet<sysinfo::Pid>) {
    let walk = |who: Owner| {
        let roots = own.iter().filter(|(_, o)| **o == who).map(|(p, _)| *p);
        tree(roots, children, |p| own.get(&p).is_some_and(|o| *o != who))
    };
    let claude = walk(Owner::Claude);
    let mut codex = walk(Owner::Codex);
    // Only a parent loop (from a reused process ID) can reach a process from both sides.
    codex.retain(|p| !claude.contains(p));
    (claude, codex)
}

fn read_processes(sys: &mut sysinfo::System, heartbeat: &Path) -> Option<Procs> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, UpdateKind};
    if !sysinfo::IS_SUPPORTED_SYSTEM {
        return None;
    }
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .with_cwd(UpdateKind::OnlyIfNotSet)
            .with_cmd(UpdateKind::OnlyIfNotSet)
            .with_exe(UpdateKind::OnlyIfNotSet),
    );
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    let all = sys.processes();
    if all.is_empty() {
        return None;
    }
    let stem = |p: &sysinfo::Process| {
        let n = p.name().to_string_lossy().to_ascii_lowercase();
        n.strip_suffix(".exe").map(str::to_owned).unwrap_or(n)
    };
    let args = |p: &sysinfo::Process| -> Vec<String> {
        p.cmd()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    };
    fn cwd(p: &sysinfo::Process) -> Option<&Path> {
        p.cwd().filter(|c| !c.as_os_str().is_empty())
    }

    let mut out = Procs {
        machine: Machine {
            cpu: sys.global_cpu_usage(),
            cores: sys.cpus().len(),
            busy_cores: sys
                .cpus()
                .iter()
                .filter(|c| c.cpu_usage() >= BUSY_CORE)
                .count(),
            mem_used: sys.used_memory(),
            mem_total: sys.total_memory(),
            mem_available: sys.available_memory(),
            swap_used: sys.used_swap(),
            swap_total: sys.total_swap(),
            ..Machine::default()
        },
        ..Procs::default()
    };
    let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
    let mut roots: HashMap<(Agent, String), (PathBuf, Vec<Pid>)> = HashMap::new();
    let mut table = HashMap::new();
    let mut watchers = Vec::new();
    let mut own = HashMap::new();
    for (pid, p) in all {
        if let Some(parent) = p.parent() {
            children.entry(parent).or_default().push(*pid);
        }
        if let Some(o) = own_owner(&stem(p), p.exe()) {
            own.insert(*pid, o);
        }
        let name = stem(p);
        let agent = if name == "cq" {
            let a = args(p);
            if let Some(name) = watch_name(&a) {
                out.modes.entry(name.clone()).or_insert(watch_mode(&a));
                // A `--to-codex` or `--to-agy` watcher names its thread or
                // conversation, so it is matched by that.
                if let Some(thread) = codex_thread(&a) {
                    out.codex_threads.entry(thread).or_insert(name);
                } else if let Some(id) = agy_conversation(&a) {
                    out.agy_conversations.entry(id).or_insert(name);
                } else {
                    watchers.push((*pid, name));
                }
            }
            None
        } else {
            session_agent(&name, p.exe(), || args(p), cfg!(target_os = "macos"))
        };
        if let Some(agent) = agent
            && let Some(dir) = cwd(p)
        {
            roots
                .entry((agent, key(&encode(dir))))
                .or_insert_with(|| (dir.to_path_buf(), Vec::new()))
                .1
                .push(*pid);
        }
        let info = ProcInfo {
            parent: p.parent(),
            session: agent,
            cwd: cwd(p).map(Path::to_path_buf),
        };
        table.insert(*pid, info);
    }
    // `<root>/heartbeat/NAME.pid` names a watcher whose arguments could not be read.
    for e in fs::read_dir(heartbeat).into_iter().flatten().flatten() {
        let file = e.file_name().to_string_lossy().into_owned();
        let Some(name) = file.strip_suffix(".pid") else {
            continue;
        };
        if matches!(
            out.modes.get(name),
            Some(cq::members::Mode::Codex | cq::members::Mode::Agy | cq::members::Mode::AgySession)
        ) {
            continue;
        }
        let pid = fs::read_to_string(e.path())
            .ok()
            .and_then(|t| t.trim().parse::<u32>().ok())
            .map(Pid::from_u32);
        if let Some(pid) = pid
            && all.get(&pid).is_some_and(|p| stem(p) == "cq")
        {
            watchers.push((pid, name.to_string()));
        }
    }
    out.watchers = match_watchers(&table, watchers);
    let usage = |pids: &HashSet<Pid>| {
        pids.iter()
            .filter_map(|pid| all.get(pid))
            .fold((0.0, 0), |(cpu, mem), p| {
                (cpu + p.cpu_usage(), mem + p.memory())
            })
    };
    // Each session's CPU and memory: its session processes and everything below them.
    for (k, (dir, pids)) in roots {
        let (cpu, mem) = usage(&tree(pids, &children, |_| false));
        out.sessions.insert(k, (dir, cpu, mem));
    }
    // The CPU and Memory boxes: Claude and Codex, each with the processes below it.
    let (claude, codex) = owners(&own, &children);
    let m = &mut out.machine;
    (m.claude_cpu, m.claude_mem) = usage(&claude);
    (m.codex_cpu, m.codex_mem) = usage(&codex);
    (m.claude_procs, m.codex_procs) = (claude.len(), codex.len());
    Some(out)
}

// ---------- the scan ----------

/// Which program a row is for.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub enum Agent {
    #[default]
    Claude,
    Codex,
    /// The Antigravity CLI.
    Gemini,
    /// The Antigravity desktop app.
    GeminiApp,
}

impl Agent {
    pub fn label(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Gemini => "gemini",
            Agent::GeminiApp => "gemini-app",
        }
    }
}

/// One session: the newest transcript in a project folder, a Codex thread or an
/// Antigravity CLI or desktop app conversation.
#[derive(Clone, Debug, Default)]
pub struct Row {
    pub agent: Agent,
    pub name: String,
    /// The cq name whose watcher runs in this folder; the cq columns come from the queue.
    pub cq_name: Option<String>,
    /// The cq name of the last watcher seen in this folder while cq-top runs, kept after
    /// the watcher stops, so a name that went to sleep stays beside its session.
    pub cq_last: Option<String>,
    /// The folder key (see `folder_key`), to match a sleeping name's `members/` record.
    pub folder_key: String,
    pub state: State,
    /// Short form, such as `opus-5-5`; empty when no assistant line was found, and for
    /// Gemini rows.
    pub model: String,
    /// `None` when unknown, and for Gemini rows.
    pub context: Option<u64>,
    /// Today (since local midnight), the transcript and its subagent transcripts together.
    /// For Codex, the growth of the thread's running total; `None` for Gemini rows.
    pub tokens_today: Option<u64>,
    /// `None` when a model used today has no price. Claude rows only: the screen shows a
    /// dash for Codex and Gemini rows, which have no price table.
    pub cost_today: Option<f64>,
    /// % of one core, and bytes; `None` without a matching process.
    pub cpu: Option<f32>,
    pub mem: Option<u64>,
    /// Subagent transcripts written in the last 10 minutes. Claude rows only.
    pub subagents: usize,
    pub last_change: Option<(Change, i64)>,
    /// The newest write to the transcript or a subagent transcript.
    pub active: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    /// False until the first scan is done.
    pub ready: bool,
    /// `None` when process data could not be read: CPU and memory show `-`.
    pub machine: Option<Machine>,
    pub rows: Vec<Row>,
    /// Where the transcripts were looked for.
    pub projects: PathBuf,
    /// One sample per scan, oldest first; empty in a one-shot export.
    pub history: Vec<Sample>,
    /// cq name -> mode, from the arguments of each `cq watch` process whose arguments could
    /// be read. A watcher found only by its pid file has no entry.
    pub modes: HashMap<String, cq::members::Mode>,
}

/// Where the Sessions screen reads from.
pub struct Sources {
    /// `~/.claude/projects`, or `$CLAUDE_CONFIG_DIR/projects`.
    pub projects: PathBuf,
    /// The queue root's heartbeat folder, for `NAME.pid`.
    pub heartbeat: PathBuf,
    /// Codex's SQLite home, which holds its `state_N.sqlite`.
    pub codex_home: Option<PathBuf>,
    /// The Antigravity CLI's `conversation_summaries.db`.
    pub gemini_db: Option<PathBuf>,
    /// The Antigravity desktop app's `conversation_summaries.db`.
    pub gemini_app_db: Option<PathBuf>,
    /// Read the process list. Off in tests.
    pub processes: bool,
}

impl Sources {
    pub fn live(root: &cq::Root) -> Sources {
        let var = |k: &str| env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let home = if cfg!(windows) {
            var("USERPROFILE").or_else(|| var("HOME"))
        } else {
            var("HOME")
        };
        let config = var("CLAUDE_CONFIG_DIR").or_else(|| home.as_ref().map(|h| h.join(".claude")));
        // Found as Codex finds it: `CODEX_HOME` (default `~/.codex`), then its SQLite home.
        let codex_home = var("CODEX_HOME")
            .or_else(|| home.as_ref().map(|h| h.join(".codex")))
            .and_then(|c| {
                let sqlite = env::var_os("CODEX_SQLITE_HOME");
                cq::codex::sqlite_home_in(&c, sqlite.as_deref()).ok()
            })
            .map(|(dir, _)| dir);
        Sources {
            projects: config.map(|c| c.join("projects")).unwrap_or_default(),
            heartbeat: root.path().join("heartbeat"),
            codex_home,
            gemini_db: home.as_deref().map(agents::gemini_db),
            gemini_app_db: home.as_deref().map(agents::gemini_app_db),
            processes: true,
        }
    }
}

/// Folder facts that do not change between scans.
#[derive(Default)]
struct Folder {
    /// The real folder, once a process or a transcript has shown it.
    path: Option<PathBuf>,
    /// The transcript `head_info` last read, so it is read once per session.
    head_of: PathBuf,
    head_title: Option<String>,
    /// The cq name of the last watcher seen in this folder.
    cq_last: Option<String>,
}

pub struct Scanner {
    src: Sources,
    sys: Option<sysinfo::System>,
    git: Git,
    tallies: HashMap<PathBuf, Tally>,
    /// Folder key, or `codex:ID` / `gemini:ID` for the other agents' rows.
    folders: HashMap<String, Folder>,
    rollouts: HashMap<PathBuf, agents::RolloutTally>,
    /// Gemini conversation ID -> (step count, when it was last seen to change).
    steps: HashMap<String, (i64, i64)>,
}

fn mtime_of(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

/// The files in `dir` named `<prefix>*.jsonl`, with their mtimes.
fn jsonl_files(dir: &Path, prefix: &str) -> Vec<(PathBuf, i64)> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.starts_with(prefix) && n.ends_with(".jsonl")
        })
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            meta.is_file().then(|| (e.path(), mtime_of(&meta)))
        })
        .collect()
}

/// Folder key -> the ID of the newest item in that folder, from (folder, time, ID).
fn newest_by_folder<'a>(
    items: impl Iterator<Item = (Option<&'a Path>, i64, &'a str)>,
) -> HashMap<String, &'a str> {
    let mut out: HashMap<String, (i64, &str)> = HashMap::new();
    for (folder, at, id) in items {
        let Some(folder) = folder else {
            continue;
        };
        let e = out.entry(folder_key(folder)).or_insert((at, id));
        if at > e.0 {
            *e = (at, id);
        }
    }
    out.into_iter().map(|(k, (_, id))| (k, id)).collect()
}

/// Local midnight at the start of the day that holds `now`, in cq's local
/// time zone (`CQ_TZ`, the root's `config.toml`, the build's default, else
/// the system zone).
pub fn local_midnight(now: i64) -> i64 {
    jiff::Timestamp::from_second(now)
        .ok()
        .and_then(|t| t.to_zoned(cq::timefmt::local_zone()).start_of_day().ok())
        .map_or(now - now.rem_euclid(86_400), |z| z.timestamp().as_second())
}

impl Scanner {
    fn new(src: Sources, git: Git) -> Scanner {
        let sys = src.processes.then(sysinfo::System::new);
        Scanner {
            src,
            sys,
            git,
            tallies: HashMap::new(),
            folders: HashMap::new(),
            rollouts: HashMap::new(),
            steps: HashMap::new(),
        }
    }

    pub fn scan(&mut self) -> Report {
        let now = now_epoch();
        self.scan_at(now, local_midnight(now))
    }

    pub fn scan_at(&mut self, now: i64, today: i64) -> Report {
        let procs = match self.sys.as_mut() {
            Some(sys) => read_processes(sys, &self.src.heartbeat),
            None => None,
        };
        let mut rows = Vec::new();
        let mut used = HashSet::new();
        for e in fs::read_dir(&self.src.projects)
            .into_iter()
            .flatten()
            .flatten()
        {
            if !e.path().is_dir() {
                continue;
            }
            let encoded = e.file_name().to_string_lossy().into_owned();
            let k = key(&encoded);
            let proc = procs
                .as_ref()
                .and_then(|p| p.sessions.get(&(Agent::Claude, k.clone())));
            let Some((main, written)) = jsonl_files(&e.path(), "").into_iter().max_by_key(|f| f.1)
            else {
                continue;
            };
            if proc.is_none() && now - written > SHOW_SECS {
                continue;
            }
            rows.push(self.row(
                &e.path(),
                &encoded,
                &main,
                written,
                now,
                today,
                procs.as_ref(),
                &mut used,
            ));
        }
        self.codex_rows(now, today, procs.as_ref(), &mut rows);
        self.gemini_rows(now, procs.as_ref(), &mut rows);
        // Forget files that are no longer read, so the cache does not grow for ever.
        self.tallies.retain(|p, _| used.contains(p));
        rows.sort_by_key(|r| (r.state, std::cmp::Reverse(r.active)));
        let modes = procs.as_ref().map(|p| p.modes.clone()).unwrap_or_default();
        Report {
            ready: true,
            machine: procs.map(|p| p.machine),
            rows,
            projects: self.src.projects.clone(),
            history: Vec::new(),
            modes,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn row(
        &mut self,
        dir: &Path,
        encoded: &str,
        main: &Path,
        written: i64,
        now: i64,
        today: i64,
        procs: Option<&Procs>,
        used: &mut HashSet<PathBuf>,
    ) -> Row {
        let k = key(encoded);
        let proc = procs.and_then(|p| p.sessions.get(&(Agent::Claude, k.clone())));
        let session_dir = dir.join(main.file_stem().unwrap_or_default());

        // The real folder: a matching process's working folder, else the transcript's own.
        let folder = self.folders.entry(k.clone()).or_default();
        if let Some((path, _, _)) = proc {
            folder.path = Some(path.clone());
        }
        if folder.head_of != main {
            let (path, title) = head_info(main, encoded);
            folder.head_of = main.to_path_buf();
            folder.head_title = title;
            if folder.path.is_none() {
                folder.path = path;
            }
        }
        let path = folder.path.clone();
        let title = fs::read_to_string(session_dir.join("custom-title.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.get("customTitle")?.as_str().map(str::to_owned))
            .or_else(|| folder.head_title.clone());

        // Today's sums: the transcript and every subagent transcript written today.
        let tally = self.tallies.entry(main.to_path_buf()).or_default();
        tally.update(main, today);
        used.insert(main.to_path_buf());
        let latest = tally.latest.clone();
        let (mut tokens, mut cost, mut unpriced) = (tally.tokens, tally.cost, tally.unpriced);
        let subs = jsonl_files(&session_dir.join("subagents"), "agent-");
        for (sub, mtime) in &subs {
            if *mtime < today {
                continue;
            }
            let t = self.tallies.entry(sub.clone()).or_default();
            t.update(sub, today);
            used.insert(sub.clone());
            tokens += t.tokens;
            cost += t.cost;
            unpriced |= t.unpriced;
        }
        let active = subs.iter().map(|s| s.1).fold(written, i64::max);
        let cpu = proc.map(|p| p.1);

        // A watcher under this folder's Claude session, else one started in the folder.
        let watcher = procs
            .and_then(|p| {
                let w = |agent| p.watchers.get(&(agent, k.clone()));
                w(Some(Agent::Claude)).or_else(|| w(None))
            })
            .cloned();
        let seen = &mut self.folders.entry(k.clone()).or_default().cq_last;
        if watcher.is_some() {
            seen.clone_from(&watcher);
        }
        let cq_last = seen.clone();
        let label = path
            .as_deref()
            .map(folder_label)
            .unwrap_or_else(|| encoded.to_string());
        let last_change = path.and_then(|p| self.last_change(p, active));
        Row {
            agent: Agent::Claude,
            name: display_name(watcher.as_deref(), title.as_deref(), &label),
            cq_name: watcher,
            cq_last,
            folder_key: k,
            state: state(now, active, cpu),
            model: latest
                .as_ref()
                .map(|l| short_model(&l.model))
                .unwrap_or_default(),
            context: latest.map(|l| l.context),
            tokens_today: Some(tokens),
            cost_today: (!unpriced).then_some(cost),
            cpu,
            mem: proc.map(|p| p.2),
            subagents: subs.iter().filter(|s| now - s.1 <= SUB_RECENT_SECS).count(),
            last_change,
            active,
        }
    }

    /// One row per Codex thread written in the last 24 hours, named by a running
    /// `cq watch --to-codex` watcher, or newest in a folder where a Codex chat runs in a
    /// terminal. That chat's process counts for the newest thread in its folder only.
    fn codex_rows(&mut self, now: i64, today: i64, procs: Option<&Procs>, rows: &mut Vec<Row>) {
        let threads = self
            .src
            .codex_home
            .as_deref()
            .and_then(agents::codex_state_db)
            .map(|db| agents::codex_threads(&db))
            .unwrap_or_default();
        let newest = newest_by_folder(
            threads
                .iter()
                .map(|t| (t.folder.as_deref(), t.updated, t.id.as_str())),
        );
        // A watcher names its thread by ID or by exact name.
        let watcher_of = |t: &agents::CodexThread| {
            let named = &procs?.codex_threads;
            [Some(&t.id), t.name.as_ref(), t.title.as_ref()]
                .into_iter()
                .flatten()
                .find_map(|n| named.get(n))
                .cloned()
        };
        let mut used = HashSet::new();
        for t in &threads {
            let k = t.folder.as_deref().map(folder_key).unwrap_or_default();
            let proc = procs
                .and_then(|p| p.sessions.get(&(Agent::Codex, k.clone())))
                .filter(|_| newest.get(&k) == Some(&t.id.as_str()));
            let watcher = watcher_of(t);
            if proc.is_none() && watcher.is_none() && now - t.updated > SHOW_SECS {
                continue;
            }
            let written = fs::metadata(&t.rollout).map_or(0, |m| mtime_of(&m));
            let tally = self.rollouts.entry(t.rollout.clone()).or_default();
            tally.update(&t.rollout, today);
            used.insert(t.rollout.clone());
            let (context, tokens) = (tally.context, tally.tokens());
            let row = self.agent_row(
                Agent::Codex,
                &t.id,
                t.folder.clone(),
                t.title.as_deref(),
                watcher,
                proc,
                now,
                written.max(t.updated),
            );
            rows.push(Row {
                model: t.model.clone(),
                context,
                tokens_today: Some(tokens),
                ..row
            });
        }
        self.rollouts.retain(|p, _| used.contains(p));
    }

    /// One row per Antigravity CLI or desktop app conversation changed in the last 24
    /// hours, named by a running `cq watch --to-agy` watcher, or (CLI only) newest in a
    /// folder where `agy` or a cq watcher runs. Activity only: model, context, tokens and
    /// cost are dashes (see `agents`).
    fn gemini_rows(&mut self, now: i64, procs: Option<&Procs>, rows: &mut Vec<Row>) {
        let convs = agents::gemini_all(
            self.src.gemini_db.as_deref(),
            self.src.gemini_app_db.as_deref(),
        );
        // An `agy` process or its watcher goes to the newest CLI conversation in its folder.
        let newest = newest_by_folder(
            convs
                .iter()
                .filter(|c| !c.app)
                .map(|c| (c.folder.as_deref(), c.modified, c.id.as_str())),
        );
        let mut seen = HashSet::new();
        for c in &convs {
            // A step count that grew since the last scan is activity now, even if the
            // modified time has not caught up.
            let steps = self
                .steps
                .entry(c.id.clone())
                .or_insert((c.steps, c.modified));
            if steps.0 != c.steps {
                *steps = (c.steps, now);
            }
            let active = c.modified.max(steps.1);
            seen.insert(c.id.clone());
            let agent = if c.app {
                Agent::GeminiApp
            } else {
                Agent::Gemini
            };
            let k = c.folder.as_deref().map(folder_key).unwrap_or_default();
            let is_newest = newest.get(&k) == Some(&c.id.as_str());
            let proc = procs
                .and_then(|p| p.sessions.get(&(Agent::Gemini, k.clone())))
                .filter(|_| is_newest);
            let watcher = procs
                .and_then(|p| p.agy_conversations.get(&c.id))
                .or_else(|| {
                    procs
                        .and_then(|p| p.watchers.get(&(Some(Agent::Gemini), k.clone())))
                        .filter(|_| is_newest && !k.is_empty())
                })
                .cloned();
            if proc.is_none() && watcher.is_none() && now - active > SHOW_SECS {
                continue;
            }
            let row = self.agent_row(
                agent,
                &c.id,
                c.folder.clone(),
                c.title.as_deref(),
                watcher,
                proc,
                now,
                active,
            );
            rows.push(row);
        }
        self.steps.retain(|id, _| seen.contains(id));
    }

    /// The cells a Codex or Gemini row shares with a Claude row. `id` keys the cq name last
    /// seen beside the row.
    #[allow(clippy::too_many_arguments)]
    fn agent_row(
        &mut self,
        agent: Agent,
        id: &str,
        folder: Option<PathBuf>,
        title: Option<&str>,
        watcher: Option<String>,
        proc: Option<&(PathBuf, f32, u64)>,
        now: i64,
        active: i64,
    ) -> Row {
        let seen = &mut self
            .folders
            .entry(format!("{}:{id}", agent.label()))
            .or_default()
            .cq_last;
        if watcher.is_some() {
            seen.clone_from(&watcher);
        }
        let cq_last = seen.clone();
        // Without a folder, the start of the ID.
        let label = folder
            .as_deref()
            .map(folder_label)
            .unwrap_or_else(|| id.chars().take(8).collect());
        let cpu = proc.map(|p| p.1);
        Row {
            agent,
            name: display_name(watcher.as_deref(), title, &label),
            cq_name: watcher,
            cq_last,
            folder_key: folder.as_deref().map(folder_key).unwrap_or_default(),
            state: state(now, active, cpu),
            cpu,
            mem: proc.map(|p| p.2),
            last_change: folder.and_then(|f| self.last_change(f, active)),
            active,
            ..Row::default()
        }
    }

    /// `active` is the row's newest session activity: a newer value makes the git thread
    /// check the folder again.
    fn last_change(&mut self, folder: PathBuf, active: i64) -> Option<(Change, i64)> {
        match &mut self.git {
            #[cfg(test)]
            Git::Off => None,
            Git::Inline(done) => *done.entry(folder).or_insert_with_key(|f| last_change(f)),
            Git::Background(cache) => {
                let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
                let e = c.entry(folder).or_default();
                e.asked = Some(Instant::now());
                e.active = e.active.max(active);
                e.result
            }
        }
    }
}

/// Collects session data on background threads, so a key press never waits on a scan.
pub struct Collector {
    latest: Arc<Mutex<Report>>,
    /// The threads, by name. They loop for ever, so one that has finished has panicked.
    workers: Vec<(&'static str, thread::JoinHandle<()>)>,
}

impl Collector {
    pub fn start(src: Sources) -> Collector {
        let latest = Arc::new(Mutex::new(Report::default()));
        let cache = GitCache::default();
        let git_cache = cache.clone();
        let git = thread::spawn(move || git_worker(git_cache));
        let out = latest.clone();
        let scan = thread::spawn(move || {
            let mut sc = Scanner::new(src, Git::Background(cache));
            sc.prime();
            let mut history = History::new(HISTORY);
            loop {
                let mut r = sc.scan();
                if let Some(m) = &r.machine {
                    history.push(m.sample());
                }
                r.history = history.to_vec();
                *out.lock().unwrap_or_else(|e| e.into_inner()) = r;
                thread::sleep(SCAN_EVERY);
            }
        });
        Collector {
            latest,
            workers: vec![("session scan", scan), ("git", git)],
        }
    }

    /// The name of a thread that has stopped (it panicked), if any. Its data would
    /// otherwise stay at the last scan without notice.
    pub fn stopped(&self) -> Option<&'static str> {
        self.workers
            .iter()
            .find(|(_, w)| w.is_finished())
            .map(|(name, _)| *name)
    }

    pub fn latest(&self) -> Report {
        self.latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Scanner {
    /// A first process read, so the next one can measure CPU use over an interval.
    fn prime(&mut self) {
        if let Some(sys) = self.sys.as_mut() {
            let _ = read_processes(sys, &self.src.heartbeat);
            thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(500)));
        }
    }
}

/// One full scan for an export, with `git` run inline.
pub fn collect_once(src: Sources) -> Report {
    let mut sc = Scanner::new(src, Git::Inline(HashMap::new()));
    sc.prime();
    sc.scan()
}

/// A scanner that reads no processes and runs no `git`, for tests.
/// A collector over the given threads, with no data, for tests.
#[cfg(test)]
pub fn test_collector(workers: Vec<(&'static str, thread::JoinHandle<()>)>) -> Collector {
    Collector {
        latest: Arc::default(),
        workers,
    }
}

#[cfg(test)]
pub fn test_scanner(projects: &Path) -> Scanner {
    Scanner::new(
        Sources {
            projects: projects.to_path_buf(),
            heartbeat: PathBuf::new(),
            codex_home: None,
            gemini_db: None,
            gemini_app_db: None,
            processes: false,
        },
        Git::Off,
    )
}

// ---------- figures for the screen ----------

/// `950`, `135k`, `66.3M`.
pub fn count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{}k", n / 1_000),
        1_000_000..=999_999_999 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{:.1}B", n as f64 / 1e9),
    }
}

/// `850M`, `1.2G`.
pub fn bytes(n: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = n as f64 / MB;
    if mb < 1000.0 {
        format!("{mb:.0}M")
    } else {
        format!("{:.1}G", mb / 1024.0)
    }
}

/// `37.4 GB`, in GiB as Task Manager and `top` count them.
pub fn gb(n: u64) -> String {
    format!("{:.1} GB", n as f64 / f64::from(1u32 << 30))
}

/// `37.4 / 63.9 GB`.
pub fn of_gb(part: u64, total: u64) -> String {
    let g = |n: u64| n as f64 / f64::from(1u32 << 30);
    format!("{:.1} / {:.1} GB", g(part), g(total))
}

/// `$12.34`, or `?` when a model had no price.
pub fn usd(cost: Option<f64>) -> String {
    cost.map_or("?".into(), |c| format!("${c:.2}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// 2026-10-28T00:00:00Z, standing in for local midnight.
    const TODAY: i64 = 1_793_145_600;

    fn assistant_line(
        id: &str,
        ts: &str,
        model: &str,
        input: u64,
        write: u64,
        read: u64,
        out: u64,
    ) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"req_{id}","message":{{"id":"{id}","model":"{model}","content":[{{"type":"text","text":"SECRET-TEXT"}}],"usage":{{"input_tokens":{input},"cache_creation_input_tokens":{write},"cache_read_input_tokens":{read},"output_tokens":{out},"cache_creation":{{"ephemeral_1h_input_tokens":{write},"ephemeral_5m_input_tokens":0}}}}}}}}"#
        ) + "\n"
    }

    /// Sets a file's mtime, so tests do not depend on the clock.
    fn touch(path: &Path, epoch: i64) {
        let f = fs::File::options().write(true).open(path).unwrap();
        f.set_modified(UNIX_EPOCH + Duration::from_secs(epoch as u64))
            .unwrap();
    }

    fn append(path: &Path, text: &str) {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    #[test]
    fn folders_encode_like_claude_code() {
        assert_eq!(
            encode(Path::new(
                r"D:\Code\projects\webapp\.claude\worktrees\webapp-bugs-queue-0646a8\"
            )),
            "D--Code-projects-webapp--claude-worktrees-webapp-bugs-queue-0646a8"
        );
        assert_eq!(
            encode(Path::new("/home/me/my_app.v2/")),
            "-home-me-my-app-v2"
        );
        assert!(same_key(
            "D--Code",
            if cfg!(any(windows, target_os = "macos")) {
                "d--code"
            } else {
                "D--Code"
            }
        ));
    }

    #[test]
    fn key_normalisation_follows_platform_rules() {
        // Windows folds case only.
        assert_eq!(key_for("D--Code", true, false), "d--code");
        assert_eq!(
            key_for("-private-tmp-demo", true, false),
            "-private-tmp-demo"
        );
        // Linux preserves case and path prefixes.
        assert_eq!(key_for("-Home-Me-Code", false, false), "-Home-Me-Code");
        assert_eq!(
            key_for("-private-tmp-demo", false, false),
            "-private-tmp-demo"
        );
        // macOS folds case and strips leading `-private` before `-tmp` or `-var`.
        assert_eq!(key_for("-Users-Me-Code", false, true), "-users-me-code");
        assert_eq!(
            key_for(&encode(Path::new("/private/tmp/demo")), false, true),
            key_for(&encode(Path::new("/tmp/demo")), false, true)
        );
        assert_eq!(
            key_for(&encode(Path::new("/private/var/folders/x")), false, true),
            key_for(&encode(Path::new("/var/folders/x")), false, true)
        );
        assert_eq!(
            key_for(&encode(Path::new("/private/tmp")), false, true),
            key_for(&encode(Path::new("/tmp")), false, true)
        );
        assert_ne!(
            key_for(&encode(Path::new("/private/variable/x")), false, true),
            key_for(&encode(Path::new("/variable/x")), false, true)
        );
    }

    #[test]
    fn names_follow_watcher_then_title_then_folder() {
        assert_eq!(
            display_name(Some("webapp-dev"), Some("RC: Webapp"), "x"),
            "webapp-dev"
        );
        assert_eq!(
            display_name(None, Some("RC: Session Messaging"), "x"),
            "Session Messaging"
        );
        assert_eq!(display_name(None, Some("Plain title"), "x"), "Plain title");
        assert_eq!(display_name(Some(""), Some("  "), "repo/wt"), "repo/wt");
        let wt = Path::new("D:/Code/projects/webapp/.claude/worktrees/bugs-0646a8");
        assert_eq!(folder_label(wt), "webapp/bugs-0646a8");
        assert_eq!(folder_label(Path::new("D:/Code/toolkit")), "toolkit");
        assert_eq!(
            watch_name(&["cq".into(), "watch".into(), "--as".into(), "w1".into()]),
            Some("w1".into())
        );
        assert_eq!(
            watch_name(&["cq".into(), "watch".into(), "--as=w2".into()]),
            Some("w2".into())
        );
        assert_eq!(
            watch_name(&["cq".into(), "send".into(), "--as".into(), "w1".into()]),
            None
        );
    }

    #[test]
    fn to_inbox_in_the_arguments_makes_an_inbox_watcher() {
        use cq::members::Mode;
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            watch_mode(&args(&["cq", "watch", "--as", "w1"])),
            Mode::Monitor
        );
        // As the Bash tool starts it in the background.
        assert_eq!(
            watch_mode(&args(&[
                r"D:\cq\cq.exe",
                "watch",
                "--as",
                "w1",
                "--to-inbox",
                "--takeover"
            ])),
            Mode::Inbox
        );
        assert_eq!(
            watch_mode(&args(&[
                "cq",
                "watch",
                "--as",
                "w1",
                "--to-codex",
                "019a-thread"
            ])),
            Mode::Codex
        );
        assert_eq!(
            watch_mode(&args(&["cq", "watch", "--as", "w1", "--to-agy", "conv-1"])),
            Mode::Agy
        );
        assert_eq!(
            watch_mode(&args(&["cq", "watch", "--as", "w1", "--to-agy=conv-1"])),
            Mode::Agy
        );
        assert_eq!(
            watch_mode(&args(&["cq", "watch", "--as", "w1", "--to-agyx"])),
            Mode::Monitor
        );
        assert_eq!(
            watch_mode(&args(&["cq", "watch", "--as", "w1", "--to-agy-session"])),
            Mode::AgySession
        );
    }

    #[test]
    fn a_watcher_belongs_to_the_session_above_it() {
        use sysinfo::Pid;
        let mut table = HashMap::new();
        let mut add = |pid: u32, parent: Option<u32>, session: bool, cwd: Option<&str>| {
            let info = ProcInfo {
                parent: parent.map(Pid::from_u32),
                session: session.then_some(Agent::Claude),
                cwd: cwd.map(PathBuf::from),
            };
            table.insert(Pid::from_u32(pid), info);
        };
        // The app, a session under it, three shells, then `cq watch` in another folder. The
        // Bash tool's background `cq watch --to-inbox` has the same shape on Windows.
        add(1, None, true, Some("C:/Apps/Claude"));
        add(
            2,
            Some(1),
            true,
            Some("D:/Code/tools/.claude/worktrees/wt-1"),
        );
        add(3, Some(2), false, Some("D:/Code/tools"));
        add(4, Some(3), false, None);
        add(5, Some(4), false, None);
        add(10, Some(5), false, Some("D:/Code/queue"));
        // A session without a readable folder is skipped for the one above it.
        add(20, None, true, Some("D:/Code/app"));
        add(21, Some(20), true, None);
        add(22, Some(21), false, Some("D:/Code/elsewhere"));
        // No session above: the watcher's own folder.
        add(30, None, false, Some("D:/Code/solo"));
        // Too far from its session: more than ANCESTRY_STEPS shells.
        add(40, None, true, Some("D:/Code/far"));
        for pid in 41..41 + ANCESTRY_STEPS as u32 {
            add(pid, Some(pid - 1), false, None);
        }
        let deep = 41 + ANCESTRY_STEPS as u32;
        add(deep, Some(deep - 1), false, Some("D:/Code/deep"));
        // A parent loop ends.
        add(80, Some(81), false, None);
        add(81, Some(80), false, None);
        add(82, Some(81), false, Some("D:/Code/loop"));

        let names = [
            (10, "queue-admin"),
            (22, "w1"),
            (30, "solo"),
            (deep, "deep"),
            (82, "l"),
        ];
        let mut got = match_watchers(
            &table,
            names
                .iter()
                .map(|(p, n)| (Pid::from_u32(*p), n.to_string())),
        )
        .into_iter()
        .map(|((agent, k), n)| (k, n, agent))
        .collect::<Vec<_>>();
        got.sort();
        let want = [
            ("D:/Code/app", "w1"),
            ("D:/Code/deep", "deep"),
            ("D:/Code/loop", "l"),
            ("D:/Code/solo", "solo"),
            ("D:/Code/tools/.claude/worktrees/wt-1", "queue-admin"),
        ];
        let mut want = want
            .iter()
            .map(|(d, n)| {
                // Found under a session, or else in the watcher's own folder.
                let agent = ["w1", "queue-admin"].contains(n).then_some(Agent::Claude);
                (key(&encode(Path::new(d))), n.to_string(), agent)
            })
            .collect::<Vec<_>>();
        want.sort();
        assert_eq!(got, want);

        // Under an Antigravity CLI process: that agent's, apart from a Claude session's.
        table.insert(
            Pid::from_u32(90),
            ProcInfo {
                parent: None,
                session: Some(Agent::Gemini),
                cwd: Some(PathBuf::from("D:/Code/app")),
            },
        );
        table.insert(
            Pid::from_u32(91),
            ProcInfo {
                parent: Some(Pid::from_u32(90)),
                session: None,
                cwd: None,
            },
        );
        let both = [(22, "w1"), (91, "gem")];
        let got = match_watchers(&table, both.map(|(p, n)| (Pid::from_u32(p), n.to_string())));
        let app = key(&encode(Path::new("D:/Code/app")));
        assert_eq!(got[&(Some(Agent::Claude), app.clone())], "w1");
        assert_eq!(got[&(Some(Agent::Gemini), app)], "gem");

        // The first name for a folder wins: the arguments come before heartbeat files.
        let two = [(10, "from-args"), (10, "from-heartbeat")];
        let got = match_watchers(&table, two.map(|(p, n)| (Pid::from_u32(p), n.to_string())));
        assert_eq!(got.values().collect::<Vec<_>>(), ["from-args"]);
    }

    #[test]
    fn claude_and_codex_processes_are_told_apart() {
        let own = |stem: &str, exe: &str| own_owner(stem, Some(Path::new(exe)));
        assert_eq!(
            own("claude", "C:/Apps/Claude/claude.exe"),
            Some(Owner::Claude)
        );
        // The Claude desktop app and its helpers on macOS.
        assert_eq!(
            own(
                "claude helper (renderer)",
                "/Applications/Claude.app/Contents/Frameworks/Claude Helper (Renderer).app/Contents/MacOS/Claude Helper (Renderer)"
            ),
            Some(Owner::Claude)
        );
        assert_eq!(own("helper", "/Users/me/claude.app/helper"), None);
        // The Codex CLI, its helpers and the macOS app, by name.
        assert_eq!(own("codex", "/usr/local/bin/codex"), Some(Owner::Codex));
        assert_eq!(own("codex-code-mode-host", ""), Some(Owner::Codex));
        assert_eq!(
            own_owner("codex-computer-use-swift", None),
            Some(Owner::Codex)
        );
        // The Codex app on Windows, by its package folder; any case.
        let app = "C:/Program Files/WindowsApps/OpenAI.Codex_1.0.0.0_x64__abc/app/ChatGPT.exe";
        assert_eq!(own("chatgpt", app), Some(Owner::Codex));
        assert_eq!(own("chatgpt", &app.to_uppercase()), Some(Owner::Codex));
        // Programs the Codex app installs, and Codex's home folder.
        let runtime = "C:/Users/me/AppData/Local/OpenAI/Codex/runtimes/node/bin/node.exe";
        assert_eq!(own("node", runtime), Some(Owner::Codex));
        let plugin = "C:/Users/me/.codex/plugins/cache/host/extension-host.exe";
        assert_eq!(own("extension-host", plugin), Some(Owner::Codex));
        assert_eq!(
            own(
                "codex helper",
                "/Applications/Codex.app/Contents/MacOS/Codex Helper"
            ),
            Some(Owner::Codex)
        );
        // Not Codex: the ChatGPT app, other programs, look-alike names.
        let chatgpt =
            "C:/Program Files/WindowsApps/OpenAI.ChatGPT-Desktop_1.0.0.0_x64__abc/app/ChatGPT.exe";
        assert_eq!(own("chatgpt", chatgpt), None);
        assert_eq!(own("node", "C:/Program Files/nodejs/node.exe"), None);
        assert_eq!(own("codexer", "D:/Code/my-project/codexer.exe"), None);
        assert_eq!(own("node", "D:/Code/my-project/codex/node.exe"), None);
        assert_eq!(own_owner("bash", None), None);
    }

    #[test]
    fn session_agent_distinguishes_macos_apps_and_homebrew_agy() {
        let a = |s: &[&str]| {
            let v: Vec<String> = s.iter().map(|x| (*x).to_string()).collect();
            move || v
        };
        // Claude Code CLI and desktop-bundled session binaries (with or without `<hash>`) match;
        // the macOS Electron host shell and its helpers do not.
        assert_eq!(
            session_agent(
                "claude",
                Some(Path::new(
                    "/opt/homebrew/Caskroom/claude-code/2.1.330/claude"
                )),
                a(&["claude"]),
                true,
            ),
            Some(Agent::Claude)
        );
        assert_eq!(
            session_agent(
                "claude",
                Some(Path::new(
                    "/Users/me/Library/Application Support/Claude/claude-code/2.1.358/claude.app/Contents/MacOS/claude"
                )),
                a(&["claude"]),
                true,
            ),
            Some(Agent::Claude)
        );
        assert_eq!(
            session_agent(
                "claude",
                Some(Path::new(
                    "/Users/me/Library/Application Support/Claude/claude-code/2.1.358/2e91923ba1d1/claude.app/Contents/MacOS/claude"
                )),
                a(&["claude"]),
                true,
            ),
            Some(Agent::Claude)
        );
        assert_eq!(
            session_agent(
                "claude",
                Some(Path::new("/Applications/Claude.app/Contents/MacOS/Claude")),
                a(&["Claude"]),
                true,
            ),
            None
        );
        assert_eq!(
            session_agent(
                "claude",
                Some(Path::new("/opt/homebrew/bin/claude")),
                a(&["claude", "--type=renderer"]),
                true,
            ),
            None
        );
        // Homebrew's `agy` wrapper execs a binary named `antigravity` on macOS.
        let brew_agy =
            Path::new("/opt/homebrew/Caskroom/antigravity-cli/1.5.25,4542227695927296/antigravity");
        assert_eq!(
            session_agent(
                "antigravity",
                Some(brew_agy),
                a(&["antigravity", "--conversation", "c1"]),
                true,
            ),
            Some(Agent::Gemini)
        );
        assert_eq!(
            session_agent(
                "antigravity",
                Some(brew_agy),
                a(&["antigravity", "--conversation", "c1", "-p", "hi"]),
                true,
            ),
            None
        );
        // Antigravity desktop app on macOS and Windows is not a CLI session.
        assert_eq!(
            session_agent(
                "antigravity",
                Some(Path::new(
                    "/Applications/Antigravity.app/Contents/MacOS/Antigravity"
                )),
                a(&["Antigravity"]),
                true,
            ),
            None
        );
        assert_eq!(
            session_agent(
                "antigravity",
                Some(Path::new(
                    r"C:\Users\me\AppData\Local\Programs\Antigravity\Antigravity.exe"
                )),
                a(&["Antigravity.exe"]),
                false,
            ),
            None
        );
        // Non-agent processes do not call the args closure.
        assert_eq!(
            session_agent(
                "zsh",
                Some(Path::new("/bin/zsh")),
                || panic!("args closure should not run for non-agent processes"),
                true,
            ),
            None
        );
    }

    #[test]
    fn each_process_counts_for_the_nearest_claude_or_codex_above_it() {
        use sysinfo::Pid;
        let p = Pid::from_u32;
        let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
        let mut link =
            |parent: u32, child: u32| children.entry(p(parent)).or_default().push(p(child));
        // A Claude session (1) runs a shell (2), which runs cargo (3) and the Codex CLI (4);
        // Codex runs node (5). The Codex app (10) runs a helper (11) and a Claude CLI (12),
        // which runs git (13). A shell (20) owned by neither runs a tool (21).
        for (parent, child) in [
            (1, 2),
            (2, 3),
            (2, 4),
            (4, 5),
            (10, 11),
            (10, 12),
            (12, 13),
            (20, 21),
        ] {
            link(parent, child);
        }
        // A parent loop through a Claude and a Codex process.
        link(30, 31);
        link(31, 30);
        let own: HashMap<Pid, Owner> = [
            (1, Owner::Claude),
            (4, Owner::Codex),
            (10, Owner::Codex),
            (11, Owner::Codex),
            (12, Owner::Claude),
            (30, Owner::Claude),
            (31, Owner::Codex),
        ]
        .into_iter()
        .map(|(n, o)| (p(n), o))
        .collect();
        let (claude, codex) = owners(&own, &children);
        let sorted = |s: HashSet<Pid>| {
            let mut v: Vec<usize> = s.into_iter().map(|p| p.as_u32() as usize).collect();
            v.sort();
            v
        };
        assert_eq!(sorted(claude), [1, 2, 3, 12, 13, 30]);
        assert_eq!(sorted(codex), [4, 5, 10, 11, 31]);
    }

    #[test]
    fn context_colours_change_above_150k_and_250k() {
        assert_eq!(context(0), Context::Normal);
        assert_eq!(context(CONTEXT_WARN), Context::Normal);
        assert_eq!(context(150_000), Context::Normal);
        assert_eq!(context(150_001), Context::Warn);
        assert_eq!(context(250_000), Context::Warn);
        assert_eq!(context(250_001), Context::Bad);
        assert_eq!(context(CONTEXT_BAD + 1), Context::Bad);
    }

    #[test]
    fn the_state_rule() {
        let now = 10_000;
        assert_eq!(state(now, now - 60, None), State::Working);
        assert_eq!(state(now, now - WORKING_SECS, Some(0.0)), State::Working);
        assert_eq!(state(now, now - 600, Some(1.0)), State::Recent);
        assert_eq!(state(now, now - RECENT_SECS, None), State::Recent);
        assert_eq!(state(now, now - RECENT_SECS - 1, None), State::Idle);
        // A busy process tree makes an old transcript "working".
        assert_eq!(
            state(now, now - 5 * 3600, Some(WORKING_CPU)),
            State::Working
        );
        assert_eq!(state(now, now - 5 * 3600, Some(4.9)), State::Idle);
        // Only idle sessions with cq messages warn.
        assert!(warn(State::Idle, 1, 0));
        assert!(warn(State::Idle, 0, 2));
        assert!(!warn(State::Idle, 0, 0));
        assert!(!warn(State::Recent, 3, 1));
        assert!(!warn(State::Working, 3, 1));
        // Working sorts first, then recent, then idle.
        assert!(State::Working < State::Recent && State::Recent < State::Idle);
    }

    #[test]
    fn models_are_shortened_and_priced() {
        assert_eq!(short_model("claude-opus-5-5"), "opus-5-5");
        assert_eq!(short_model("claude-haiku-4-5-20251001"), "haiku-4-5");
        assert_eq!(short_model("claude-sonnet-4-5[1m]"), "sonnet-4-5");
        assert_eq!(
            price("claude-opus-5-5", 0),
            Some(p(4.0, 5.0, 8.0, 0.20, 20.0))
        );
        assert_eq!(price("claude-haiku-5-5", 100_000), Some(HAIKU_5_5_SMALL));
        assert_eq!(price("claude-haiku-5-5", 100_001), Some(HAIKU_5_5_LARGE));
        assert_eq!(price("gpt-9", 0), None);
        // 1M of each at Opus 5.5: 4 + 20 + 8 (1 h writes) + 0.20.
        let u = Usage {
            input_tokens: Some(1_000_000),
            output_tokens: Some(1_000_000),
            cache_creation_input_tokens: Some(1_000_000),
            cache_read_input_tokens: Some(1_000_000),
            cache_creation: Some(CacheCreation {
                ephemeral_1h_input_tokens: Some(1_000_000),
            }),
        };
        assert!((u.cost(price("claude-opus-5-5", 0).unwrap()) - 32.2).abs() < 1e-9);
        // Without the split, writes count as 5-minute writes.
        let u = Usage {
            cache_creation: None,
            ..u
        };
        assert!((u.cost(price("claude-opus-5-5", 0).unwrap()) - 29.2).abs() < 1e-9);
    }

    #[test]
    fn tally_dedupes_skips_synthetic_and_starts_at_midnight() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("s.jsonl");
        let mut text = String::new();
        // Yesterday: not counted, but still the latest model until a newer line.
        text += &assistant_line(
            "m0",
            "2026-10-27T23:59:59.999Z",
            "claude-sonnet-4-5",
            5,
            5,
            5,
            5,
        );
        // One response written as three lines with the same message id.
        for _ in 0..3 {
            text += &assistant_line(
                "m1",
                "2026-10-28T00:00:00.100Z",
                "claude-opus-5-5",
                2,
                1000,
                100_000,
                500,
            );
        }
        text += r#"{"type":"user","timestamp":"2026-10-28T00:01:00.000Z","message":{"content":"hello"}}"#;
        text += "\n";
        text += &assistant_line("s1", "2026-10-28T00:02:00.000Z", "<synthetic>", 0, 0, 0, 0);
        fs::write(&f, &text).unwrap();
        touch(&f, TODAY + 3600);

        let mut t = Tally::default();
        t.update(&f, TODAY);
        assert_eq!(t.tokens, 2 + 1000 + 100_000 + 500);
        let want = (2.0 * 4.0 + 500.0 * 20.0 + 1000.0 * 8.0 + 100_000.0 * 0.2) / 1e6;
        assert!((t.cost - want).abs() < 1e-12);
        assert!(!t.unpriced);
        assert_eq!(
            t.latest,
            Some(Latest {
                model: "claude-opus-5-5".into(),
                context: 101_002
            })
        );

        // Appended lines are read on the next update, a half-written one only once whole.
        let line = assistant_line(
            "m2",
            "2026-10-28T09:00:00Z",
            "claude-mystery-1",
            10,
            0,
            0,
            10,
        );
        let (a, b) = line.split_at(40);
        append(&f, a);
        touch(&f, TODAY + 9 * 3600);
        t.update(&f, TODAY);
        assert_eq!(t.tokens, 101_502);
        append(&f, b);
        touch(&f, TODAY + 9 * 3600);
        t.update(&f, TODAY);
        assert_eq!(t.tokens, 101_522);
        // An unknown model makes the cost unknown.
        assert!(t.unpriced);
        assert_eq!(t.latest.as_ref().unwrap().context, 10);

        // A new day starts the sums again without re-reading old lines.
        t.update(&f, TODAY + 86_400);
        assert_eq!((t.tokens, t.unpriced), (0, false));

        // A file that shrank is read again from the start.
        fs::write(
            &f,
            assistant_line("m9", "2026-10-29T08:00:00Z", "claude-opus-5-5", 1, 0, 0, 1),
        )
        .unwrap();
        touch(&f, TODAY + 86_400 + 8 * 3600);
        t.update(&f, TODAY + 86_400);
        assert_eq!(t.tokens, 2);
    }

    #[test]
    fn an_old_file_is_read_from_its_tail() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("old.jsonl");
        let mut text = assistant_line("a", "2026-10-20T10:00:00Z", "claude-opus-4-5", 1, 2, 3, 4);
        // Enough later lines that the first one is outside the first tail read.
        let filler = format!(
            "{{\"type\":\"user\",\"message\":{{\"content\":\"{}\"}}}}\n",
            "x".repeat(1000)
        );
        for _ in 0..400 {
            text += &filler;
        }
        fs::write(&f, &text).unwrap();
        // Last written three days ago.
        touch(&f, TODAY - 3 * 86_400);
        let mut t = Tally::default();
        t.update(&f, TODAY);
        assert_eq!(t.tokens, 0);
        assert_eq!(
            t.latest,
            Some(Latest {
                model: "claude-opus-4-5".into(),
                context: 6
            })
        );
    }

    /// A projects folder with one session and one subagent.
    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let folder = PathBuf::from("D:/Code/demo/.claude/worktrees/wt-1");
        let proj = dir.path().join(encode(&folder));
        let sid = "1111-2222";
        fs::create_dir_all(proj.join(sid).join("subagents")).unwrap();
        let cwd = folder.to_string_lossy();
        let mut text = format!(
            "{{\"type\":\"custom-title\",\"customTitle\":\"RC: Head title\"}}\n\
             {{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":\"hi\"}}}}\n"
        );
        text += &assistant_line(
            "m1",
            "2026-10-28T08:00:00Z",
            "claude-opus-5-5",
            1,
            0,
            99,
            10,
        );
        fs::write(proj.join(format!("{sid}.jsonl")), text).unwrap();
        fs::write(
            proj.join(sid).join("subagents").join("agent-a1.jsonl"),
            assistant_line(
                "x1",
                "2026-10-28T08:01:00Z",
                "claude-haiku-4-5",
                100,
                0,
                0,
                100,
            ),
        )
        .unwrap();
        // Not a transcript.
        fs::write(
            proj.join(sid).join("subagents").join("agent-a1.meta.json"),
            "{}",
        )
        .unwrap();
        (dir, proj)
    }

    #[test]
    fn codex_and_gemini_rows_come_from_their_databases() {
        let dir = tempfile::tempdir().unwrap();
        let now = now_epoch();
        let codex = dir.path().join("codex");
        let work = dir.path().join("demo");
        fs::create_dir_all(&codex).unwrap();
        fs::create_dir_all(&work).unwrap();
        let rollout = codex.join("rollout-1.jsonl");
        append(
            &rollout,
            r#"{"timestamp":"2026-11-02T09:00:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":5000,"total_tokens":5100},"last_token_usage":{"input_tokens":4000,"cached_input_tokens":3900,"total_tokens":4050}}}}"#,
        );
        append(&rollout, "\n");
        let conn = rusqlite::Connection::open(codex.join("state_5.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TABLE threads (id TEXT, rollout_path TEXT, cwd TEXT, title TEXT, name TEXT, \
             model TEXT, updated_at_ms INTEGER, archived INTEGER, source TEXT)",
        )
        .unwrap();
        let add = |id: &str, rollout: &Path, name: Option<&str>, at: i64, source: &str| {
            conn.execute(
                "INSERT INTO threads VALUES (?1, ?2, ?3, 'Codex title', ?4, 'gpt-demo', ?5, 0, ?6)",
                rusqlite::params![
                    id,
                    rollout.to_string_lossy(),
                    work.to_string_lossy(),
                    name,
                    at * 1000,
                    source
                ],
            )
            .unwrap();
        };
        add("t-new", &rollout, Some("demo-codex"), now - 60, "vscode");
        add(
            "t-old",
            &codex.join("none.jsonl"),
            None,
            now - 3 * 86_400,
            "cli",
        );
        add(
            "t-sub",
            &rollout,
            None,
            now - 60,
            r#"{"subagent":{"other":"review"}}"#,
        );
        drop(conn);

        let gemini = dir.path().join("conversation_summaries.db");
        let conn = rusqlite::Connection::open(&gemini).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT, title TEXT, preview TEXT, \
             step_count INTEGER, last_modified_time datetime, workspace_uris TEXT, \
             parent_conversation_id TEXT, nesting_depth INTEGER)",
        )
        .unwrap();
        let at = |secs: i64| {
            jiff::Timestamp::from_second(secs)
                .unwrap()
                .strftime("%Y-%m-%d %H:%M:%S%.f+00:00")
                .to_string()
        };
        for (id, title, modified) in [("g-new", "Demo chat", now - 600), ("g-old", "Old", 0)] {
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, 'SECRET-TEXT', 3, ?3, \
                 '[\"file:///C:/work/demo\"]', '', 0)",
                rusqlite::params![id, title, at(modified)],
            )
            .unwrap();
        }
        drop(conn);
        // The desktop app's database: its own conversation, and the CLI's listed again.
        let app = dir.path().join("app.db");
        let conn = rusqlite::Connection::open(&app).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT, title TEXT, preview TEXT, \
             step_count INTEGER, last_modified_time datetime, workspace_uris TEXT, \
             parent_conversation_id TEXT, nesting_depth INTEGER, source TEXT)",
        )
        .unwrap();
        for (id, title, source) in [
            ("g-new", "", "CORTEX_TRAJECTORY_SOURCE_CLI"),
            ("a-new", "App chat", ""),
        ] {
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, 'SECRET-TEXT', 3, ?3, \
                 '[\"file:///C:/work/demo\"]', '', 0, ?4)",
                rusqlite::params![id, title, at(now - 600), source],
            )
            .unwrap();
        }
        drop(conn);

        let mut sc = Scanner::new(
            Sources {
                projects: dir.path().join("projects"),
                heartbeat: PathBuf::new(),
                codex_home: Some(codex),
                gemini_db: Some(gemini.clone()),
                gemini_app_db: Some(app.clone()),
                processes: false,
            },
            Git::Off,
        );
        // "Today" from the epoch: every line counts.
        let r = sc.scan_at(now, 0);
        let names: Vec<(&str, Agent)> = r.rows.iter().map(|r| (r.name.as_str(), r.agent)).collect();
        assert_eq!(
            names,
            [
                ("demo-codex", Agent::Codex),
                ("Demo chat", Agent::Gemini),
                ("App chat", Agent::GeminiApp)
            ]
        );
        assert_eq!(r.rows[2].agent.label(), "gemini-app");
        let c = &r.rows[0];
        assert_eq!(c.state, State::Working);
        assert_eq!(c.model, "gpt-demo");
        // Cached input is part of `input_tokens`, so it is not added again.
        assert_eq!((c.context, c.tokens_today), (Some(4_000), Some(5_100)));
        assert_eq!(c.cost_today, None);
        assert_eq!(c.folder_key, folder_key(&work));
        let g = &r.rows[1];
        assert_eq!(g.state, State::Recent);
        assert_eq!(
            (g.model.as_str(), g.context, g.tokens_today),
            ("", None, None)
        );
        assert!(!format!("{r:?}").contains("SECRET"));

        // A step count that grows is activity now, before the modified time moves.
        let conn = rusqlite::Connection::open(&gemini).unwrap();
        conn.execute(
            "UPDATE conversation_summaries SET step_count = 4 WHERE conversation_id = 'g-new'",
            [],
        )
        .unwrap();
        drop(conn);
        let r = sc.scan_at(now + 5, 0);
        assert_eq!(r.rows[1].state, State::Working);
    }

    /// A desktop app row keeps the cq name it was seen with after the watcher stops, so the
    /// sleeping name still goes with it (see `draw::session_watcher`).
    #[test]
    fn desktop_app_row_keeps_its_last_cq_name() {
        let mut sc = Scanner::new(
            Sources {
                projects: PathBuf::new(),
                heartbeat: PathBuf::new(),
                codex_home: None,
                gemini_db: None,
                gemini_app_db: None,
                processes: false,
            },
            Git::Off,
        );
        let folder = Some(PathBuf::from("/work/demo"));
        let running = sc.agent_row(
            Agent::GeminiApp,
            "a-new",
            folder.clone(),
            Some("App chat"),
            Some("demo-agy".into()),
            None,
            100,
            100,
        );
        assert_eq!(running.cq_name.as_deref(), Some("demo-agy"));
        let sleeping = sc.agent_row(
            Agent::GeminiApp,
            "a-new",
            folder.clone(),
            Some("App chat"),
            None,
            None,
            200,
            100,
        );
        assert_eq!(sleeping.cq_name, None);
        assert_eq!(sleeping.cq_last.as_deref(), Some("demo-agy"));
        // The CLI row with the same ID keeps its own.
        let cli = sc.agent_row(Agent::Gemini, "a-new", folder, None, None, None, 200, 100);
        assert_eq!(cli.cq_last, None);
    }

    #[test]
    fn codex_chats_and_watched_threads_are_read_from_arguments() {
        let args = |s: &str| s.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert!(codex_chat(&args("codex")));
        assert!(codex_chat(&args("codex resume --last")));
        assert!(!codex_chat(&args("codex -c x=1 app-server --listen stdio")));
        assert!(!codex_chat(&args("codex queue --thread t1 --message hi")));
        assert_eq!(
            codex_thread(&args("cq watch --as demo-codex --to-codex t1")),
            Some("t1".into())
        );
        assert_eq!(
            codex_thread(&args("cq watch --as demo-codex --to-codex=t2")),
            Some("t2".into())
        );
        assert_eq!(codex_thread(&args("cq watch --as demo --to-inbox")), None);
        assert_eq!(
            agy_conversation(&args("cq watch --as demo-agy --to-agy c1")),
            Some("c1".into())
        );
        assert_eq!(
            agy_conversation(&args("cq watch --as demo-agy --to-agy=c2")),
            Some("c2".into())
        );
        assert_eq!(
            agy_conversation(&args("cq watch --as demo --to-codex t1")),
            None
        );
        assert!(agy_chat(&args("agy")));
        assert!(agy_chat(&args("agy --conversation c1")));
        assert!(!agy_chat(&args(
            "agy --conversation c1 -p hi --output-format json"
        )));
        let a = Path::new("/work/a");
        let newest =
            newest_by_folder([(Some(a), 5, "x"), (Some(a), 9, "y"), (None, 99, "z")].into_iter());
        assert_eq!(newest.get(&folder_key(a)), Some(&"y"));
        assert_eq!(newest.len(), 1);
    }

    #[test]
    fn a_scan_sums_the_session_and_its_subagents() {
        let (dir, proj) = fixture();
        let now = now_epoch();
        let mut sc = test_scanner(dir.path());
        // Files were just written, so "today" can be any time before now.
        let r = sc.scan_at(now, TODAY);
        assert!(r.ready && r.machine.is_none());
        assert_eq!(r.rows.len(), 1);
        let row = &r.rows[0];
        assert_eq!(row.name, "Head title");
        assert_eq!(row.cq_name, None);
        assert_eq!(row.state, State::Working);
        assert_eq!(row.model, "opus-5-5");
        assert_eq!(row.context, Some(100));
        assert_eq!(row.tokens_today, Some(110 + 200));
        assert_eq!(row.subagents, 1);
        assert_eq!((row.cpu, row.mem), (None, None));
        let want = (4.0 + 99.0 * 0.2 + 10.0 * 20.0 + 100.0 * 1.0 + 100.0 * 5.0) / 1e6;
        assert!((row.cost_today.unwrap() - want).abs() < 1e-12);

        // The title file wins over the transcript's own title line.
        fs::write(
            proj.join("1111-2222").join("custom-title.json"),
            r#"{"customTitle":"RC: File title"}"#,
        )
        .unwrap();
        assert_eq!(sc.scan_at(now, TODAY).rows[0].name, "File title");

        // Without a title, the folder label; and a day later, idle and hidden.
        fs::remove_file(proj.join("1111-2222").join("custom-title.json")).unwrap();
        let text = fs::read_to_string(proj.join("1111-2222.jsonl")).unwrap();
        fs::write(
            proj.join("1111-2222.jsonl"),
            text.lines().skip(1).collect::<Vec<_>>().join("\n") + "\n",
        )
        .unwrap();
        let mut sc = test_scanner(dir.path());
        assert_eq!(sc.scan_at(now, TODAY).rows[0].name, "demo/wt-1");
        assert_eq!(
            sc.scan_at(now + RECENT_SECS + 60, TODAY).rows[0].state,
            State::Idle
        );
        assert!(sc.scan_at(now + SHOW_SECS + 60, TODAY).rows.is_empty());
    }

    #[test]
    fn last_change_is_the_worktrees_own() {
        let dir = tempfile::tempdir().unwrap();
        let (main, wt) = (dir.path().join("main"), dir.path().join("wt"));
        fs::create_dir(&main).unwrap();
        let git = |cwd: &Path, at: i64, args: &[&str]| {
            let date = format!("@{at} +0000");
            Command::new("git")
                .current_dir(cwd)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_DATE", &date)
                .output()
                .is_ok_and(|o| o.status.success())
        };
        if !git(&main, 0, &["init", "-q", "-b", "main"]) {
            eprintln!("no git: skipped");
            return;
        }
        fs::write(main.join("a.txt"), "a").unwrap();
        assert!(git(&main, 0, &["add", "a.txt"]));
        assert!(git(&main, 1_700_000_000, &["commit", "-q", "-m", "a"]));
        let wt_arg = wt.to_string_lossy().into_owned();
        assert!(git(
            &main,
            0,
            &["worktree", "add", "-q", "-b", "b", &wt_arg]
        ));
        assert!(git(
            &wt,
            1_700_000_500,
            &["commit", "-q", "--allow-empty", "-m", "b"]
        ));

        // The newer commit on the other worktree's branch does not count here.
        assert_eq!(last_change(&main), Some((Change::Commit, 1_700_000_000)));
        assert_eq!(last_change(&wt), Some((Change::Commit, 1_700_000_500)));
        // An uncommitted edit newer than the commit wins, in its own worktree only.
        fs::write(main.join("a.txt"), "edited").unwrap();
        touch(&main.join("a.txt"), 1_700_000_900);
        assert_eq!(last_change(&main), Some((Change::Edit, 1_700_000_900)));
        assert_eq!(last_change(&wt), Some((Change::Commit, 1_700_000_500)));
    }

    #[test]
    fn git_check_is_due_only_on_a_sign_of_change() {
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let same = || Stamp(vec![None]);
        let changed = || Stamp(vec![Some((UNIX_EPOCH, 1))]);
        // Never checked: due.
        assert!(git_due(&GitEntry::default(), t0, same));
        let e = GitEntry {
            checked: Some(t0),
            active: 100,
            active_at_check: 100,
            stamp_at_check: Some(same()),
            ..GitEntry::default()
        };
        // Within `GIT_EVERY`: never, whatever changed.
        let busy = GitEntry {
            active: 200,
            ..e.clone()
        };
        assert!(!git_due(&busy, at(59), changed));
        // After it: the session wrote, or the stamp changed.
        assert!(git_due(&busy, at(60), same));
        assert!(git_due(&e, at(60), changed));
        // No sign of change: not due, and the stamp is read only as a last resort.
        assert!(!git_due(&e, at(600), same));
        assert!(git_due(&busy, at(60), || panic!("stamp read")));
        // While backing off, session activity waits for the back-off; a stamp change does
        // not.
        let backing_off = GitEntry {
            backoff: Duration::from_secs(240),
            ..busy.clone()
        };
        assert!(!git_due(&backing_off, at(239), same));
        assert!(git_due(&backing_off, at(240), same));
        assert!(git_due(&backing_off, at(60), changed));
        // Still checked every `GIT_IDLE_EVERY`.
        assert!(!git_due(&e, at(GIT_IDLE_EVERY.as_secs() - 1), same));
        assert!(git_due(&e, at(GIT_IDLE_EVERY.as_secs()), same));
    }

    #[test]
    fn git_backoff_doubles_to_five_minutes_and_resets_on_a_change() {
        let mins = |d: Duration| d.as_secs() / 60;
        let mut b = Duration::ZERO;
        let mut seen = Vec::new();
        for _ in 0..5 {
            b = next_backoff(b, false);
            seen.push(mins(b));
        }
        assert_eq!(seen, [2, 4, 5, 5, 5]);
        assert_eq!(next_backoff(b, true), GIT_EVERY);
        assert_eq!(next_backoff(Duration::ZERO, true), GIT_EVERY);
    }

    #[test]
    fn git_candidates_forget_unasked_folders_and_put_the_oldest_first() {
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let entry = |asked: u64, checked: Option<u64>| GitEntry {
            asked: Some(at(asked)),
            checked: checked.map(at),
            ..GitEntry::default()
        };
        let mut c = HashMap::from([
            (PathBuf::from("recent"), entry(200, Some(150))),
            (PathBuf::from("old"), entry(200, Some(10))),
            (PathBuf::from("older"), entry(200, Some(5))),
            (PathBuf::from("new"), entry(200, None)),
            (
                PathBuf::from("gone"),
                entry(200 - GIT_FORGET.as_secs(), None),
            ),
        ]);
        let got = git_candidates(&mut c, at(200));
        let names: Vec<_> = got.iter().map(|p| p.to_string_lossy()).collect();
        assert_eq!(names, ["new", "older", "old"]);
        assert!(!c.contains_key(Path::new("gone")));
        assert!(c.contains_key(Path::new("recent")));
    }

    #[test]
    fn background_rows_report_when_they_asked_and_their_activity() {
        let dir = tempfile::tempdir().unwrap();
        let cache = GitCache::default();
        let mut sc = test_scanner(dir.path());
        sc.git = Git::Background(cache.clone());
        let f = PathBuf::from("x");
        assert_eq!(sc.last_change(f.clone(), 50), None);
        sc.last_change(f.clone(), 40);
        let c = cache.lock().unwrap();
        assert_eq!(c[&f].active, 50);
        assert!(c[&f].asked.is_some());
    }

    #[test]
    fn git_stamp_sees_commits_checkouts_and_new_top_level_files() {
        let dir = tempfile::tempdir().unwrap();
        let (main, wt) = (dir.path().join("main"), dir.path().join("wt"));
        fs::create_dir_all(main.join("deep/er")).unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            Command::new("git")
                .current_dir(cwd)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .is_ok_and(|o| o.status.success())
        };
        if !git(&main, &["init", "-q", "-b", "main"]) {
            eprintln!("no git: skipped");
            return;
        }
        fs::write(main.join("deep/er/a.txt"), "a").unwrap();
        assert!(git(&main, &["add", "."]));
        assert!(git(&main, &["commit", "-q", "-m", "a"]));
        let wt_arg = wt.to_string_lossy().into_owned();
        assert!(git(&main, &["worktree", "add", "-q", "-b", "b", &wt_arg]));
        // File times can be coarse: wait before each change.
        let pause = || thread::sleep(Duration::from_millis(1100));

        let s0 = stamp(&main);
        assert_eq!(s0.0.len(), 4, "folder, HEAD, index, logs/HEAD");
        // cq-top's own check changes nothing it looks at.
        last_change(&main);
        assert_eq!(stamp(&main), s0);
        // An edit deep in the tree is not seen (the session's activity or
        // `GIT_IDLE_EVERY` covers it).
        pause();
        fs::write(main.join("deep/er/a.txt"), "edited").unwrap();
        fs::write(main.join("deep/er/new.txt"), "n").unwrap();
        assert_eq!(stamp(&main), s0);
        // A new file at the top is.
        fs::write(main.join("top.txt"), "t").unwrap();
        let s1 = stamp(&main);
        assert_ne!(s1, s0);
        // A commit is, and a commit in another worktree is not seen here.
        let w0 = stamp(&wt);
        assert_eq!(w0.0.len(), 4, "linked worktree has its own git files");
        pause();
        assert!(git(&main, &["commit", "-q", "-am", "b"]));
        let s2 = stamp(&main);
        assert_ne!(s2, s1);
        assert_eq!(stamp(&wt), w0);
        // A branch switch is.
        pause();
        assert!(git(&main, &["switch", "-q", "-c", "c"]));
        assert_ne!(stamp(&main), s2);
        // A folder below the top uses the same git files.
        assert_eq!(stamp(&main.join("deep")).0[1..], stamp(&main).0[1..]);
    }

    #[test]
    fn history_keeps_the_newest_samples_in_order() {
        let at = |n: f32| Sample {
            cpu: n,
            ..Sample::default()
        };
        let mut h = History::new(3);
        assert!(h.to_vec().is_empty());
        h.push(at(1.0));
        h.push(at(2.0));
        assert_eq!(h.to_vec(), [at(1.0), at(2.0)]);
        h.push(at(3.0));
        h.push(at(4.0));
        h.push(at(5.0));
        assert_eq!(h.to_vec(), [at(3.0), at(4.0), at(5.0)]);
        // A capacity of 0 still keeps the newest sample.
        let mut one = History::new(0);
        one.push(at(1.0));
        one.push(at(2.0));
        assert_eq!(one.to_vec(), [at(2.0)]);
    }

    #[test]
    fn machine_figures_are_short_and_share_one_scale() {
        let m = Machine {
            cpu: 12.84,
            cores: 32,
            busy_cores: 3,
            mem_used: 40_157_247_078,  // 37.4 GiB
            mem_total: 68_611_850_240, // 63.9 GiB
            mem_available: 28_454_603_162,
            swap_used: 0,
            swap_total: 4 << 30,
            claude_cpu: 160.0,
            claude_mem: 7 << 30,
            claude_procs: 26,
            codex_cpu: 99.2,
            codex_mem: 820 << 20,
            codex_procs: 40,
        };
        let cpu = m.cpu_figures().map(|(l, v)| format!("{l} {v}"));
        assert_eq!(
            cpu,
            [
                "Total 12.8%",
                "Claude 5.0%",
                "Codex 3.1%",
                "Busy cores 3",
                "Cores 32"
            ]
        );
        let mem = m.mem_figures().map(|(l, v)| format!("{l} {v}"));
        assert_eq!(
            mem,
            [
                "Used 37.4 / 63.9 GB",
                "Available 26.5 GB",
                "Swap 0.0 / 4.0 GB",
                "Claude 7.0 GB",
                "Codex 0.8 GB"
            ]
        );
        // 160 % of one core on 32 cores is 5 % of the computer.
        let s = m.sample();
        assert!((s.claude_cpu - 5.0).abs() < 1e-4 && (s.codex_cpu - 3.1).abs() < 1e-4);
        assert!((s.mem - 58.53).abs() < 0.01 && (s.claude_mem - 10.95).abs() < 0.01);
        assert!((s.codex_mem - 1.25).abs() < 0.01);
        // Nothing known gives zeros, not NaN.
        assert_eq!(Machine::default().sample(), Sample::default());
    }

    #[test]
    fn figures_are_short() {
        assert_eq!(count(950), "950");
        assert_eq!(count(135_312), "135k");
        assert_eq!(count(66_300_000), "66.3M");
        assert_eq!(bytes(850 * 1024 * 1024), "850M");
        assert_eq!(bytes(1288 * 1024 * 1024), "1.3G");
        assert_eq!(usd(Some(12.346)), "$12.35");
        assert_eq!(usd(None), "?");
    }
}
