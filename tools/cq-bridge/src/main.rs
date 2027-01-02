//! `cq-bridge`: the bridge between the queues of two computers
//! (`docs/BRIDGE.md`). So far it makes the rules files and the keys of this
//! computer, changes and shows the rules, lets the owner accept them, connects
//! to the other computers, and checks the whole setup.

mod accept;
mod accepted;
mod aliases;
mod can;
mod change;
mod check;
mod doctor;
mod edit;
mod files;
#[cfg(test)]
mod fixtures;
mod folders;
mod force;
mod init;
mod keys;
mod list;
mod log;
mod net;
mod output;
mod pem;
mod prune;
mod receive;
mod rules;
mod run;
mod send;
mod state;
mod status;
mod sweep;
mod update;
mod values;
mod wire;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use cq::ask::Console;
use cq::bridge::values::ComputerName;
use cq::check::Report;
use cq::error::{CqError, Result, exit};
use cq::message::MsgType;
use cq::names::is_valid_name;
use cq::root::Root;
use cq::settings_dir;
use serde::Serialize;

use can::Question;
use change::{Change, Removal, Setting};
use files::Files;
use output::{Done, shown};
use rules::{COMMANDS, Computer, Control, DEFAULT_PORT, Limits, command_name, computer_name};
use values::{Address, Fingerprint, Subnet};

/// Goes up when a field of the JSON output changes its meaning.
const JSON_SCHEMA: u32 = 1;

#[derive(Parser)]
#[command(
    name = "cq-bridge",
    version,
    about = "Bridge between the cq queues of two computers. In development, and not ready to use yet"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Make bridge.toml and the first key of this computer, and print its
    /// fingerprint. It never replaces a file
    Init {
        /// This computer's name in the rules of the other computers: 1 to 15
        /// lowercase letters and digits
        #[arg(long)]
        name: String,
        /// One or more addresses of this computer to listen on. Without
        /// this, it lists them
        #[arg(long, value_name = "ADDRESS", num_args = 1..)]
        listen: Vec<String>,
        /// The port to listen on [default: 47810]
        #[arg(long)]
        port: Option<u16>,
        /// The queue root [default: the one that cq uses]
        #[arg(long, value_name = "PATH")]
        root: Option<PathBuf>,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Print the fingerprint of this computer's key
    Fingerprint {
        /// The one of the next key, which key new made
        #[arg(long)]
        next: bool,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Change this computer's key, or repair who can read it
    Key {
        #[command(subcommand)]
        cmd: KeyCmd,
    },
    /// Check the rules files and show what each rule allows. Exit 3 when
    /// one of the files has an error
    Check {
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Change the addresses of this computer that the bridge listens on
    Listen {
        #[command(flatten)]
        value: AddOrRemove,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Change one setting, or put its default back. A lower limit and a
    /// smaller allow_from are in force at once; all else waits for accept
    Set {
        /// name, queue_root, listen.port, computers.NAME.port,
        /// computers.NAME.allow_from (subnets with a comma between them), or
        /// computers.NAME.limits. with expire_hours, max_waiting or
        /// messages_per_hour
        key: String,
        #[arg(required_unless_present = "unset", conflicts_with = "unset")]
        value: Option<String>,
        /// Put the default back
        #[arg(long)]
        unset: bool,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Register another computer, change it, or take all its access away
    Computer {
        #[command(subcommand)]
        cmd: ComputerCmd,
    },
    /// Register a session on another computer, or take its access away
    Session {
        #[command(subcommand)]
        cmd: SessionCmd,
    },
    /// Prepare a rule. It waits until the owner runs accept
    #[command(
        override_usage = "cq-bridge allow [--json] FROM to TO --types LIST [--both-ways] [--scope TEXT]
       cq-bridge allow [--json] FROM control COMMAND TARGET"
    )]
    Allow {
        #[command(flatten)]
        rule: RuleArgs,
        /// task, info or result, with commas between them
        #[arg(long, value_name = "LIST", value_delimiter = ',')]
        types: Vec<MsgType>,
        /// The same types in the other direction too
        #[arg(long)]
        both_ways: bool,
        /// A note about what the remote session may ask, or where that is
        /// written. It gives no access
        #[arg(long, value_name = "TEXT")]
        scope: Option<String>,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Take a rule away, in force at once. Without --types, all of it
    #[command(override_usage = "cq-bridge deny [--json] FROM to TO [--types LIST]
       cq-bridge deny [--json] FROM control COMMAND TARGET")]
    Deny {
        #[command(flatten)]
        rule: RuleArgs,
        /// task, info or result, with commas between them
        #[arg(long, value_name = "LIST", value_delimiter = ',')]
        types: Vec<MsgType>,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Show the owner what waits, and accept all of it. It needs a terminal,
    /// and nothing skips its questions
    Accept,
    /// Is this allowed on this computer now, and why? Exit 0 for yes, 5
    /// for no
    #[command(override_usage = "cq-bridge can [--json] FROM to TO TYPE
       cq-bridge can [--json] FROM control COMMAND TARGET")]
    Can {
        /// The session that sends or asks
        from: String,
        /// `to` for a message, `control` for a control command
        kind: Kind,
        /// TO: the session that gets the message. COMMAND: pause, resume,
        /// stop or wake
        #[arg(value_name = "TO|COMMAND")]
        third: String,
        /// TYPE: task, info or result. TARGET: a computer for pause and
        /// resume, a session for stop and wake
        #[arg(value_name = "TYPE|TARGET")]
        fourth: String,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Connect to the computers in the accepted rules, until Ctrl+C. It
    /// takes and sends messages and control commands
    Run,
    /// Show the running bridge and its connections. Exit 10 when none runs
    Status {
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Check the whole setup, and say how to fix what is wrong. It changes
    /// nothing. Without a running bridge it makes a test connection to each
    /// computer. Exit 12 when a check fails
    Doctor {
        /// Of the checks per computer, only those of this one
        #[arg(long, value_name = "NAME")]
        computer: Option<String>,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
}

#[derive(clap::Args)]
#[group(required = true, multiple = false)]
struct AddOrRemove {
    /// Prepare one more. It waits for accept
    #[arg(long, value_name = "VALUE")]
    add: Option<String>,
    /// Take one away, in force at once
    #[arg(long, value_name = "VALUE")]
    remove: Option<String>,
}

#[derive(clap::Args)]
struct RuleArgs {
    /// The session that sends or asks
    from: String,
    /// `to` for a message, `control` for a control command
    kind: Kind,
    /// TO: the session that gets the message. COMMAND: pause, resume, stop or
    /// wake
    #[arg(value_name = "TO|COMMAND")]
    third: String,
    /// A computer for pause and resume, a session for stop and wake
    target: Option<String>,
}

#[derive(Subcommand)]
enum ComputerCmd {
    /// Prepare a new computer, without any right
    Add {
        /// 1 to 15 lowercase letters and digits, as init on it has them
        name: String,
        /// One or more addresses of it
        #[arg(long, value_name = "IP", num_args = 1.., required = true)]
        address: Vec<String>,
        /// What cq-bridge fingerprint prints on it
        #[arg(long, value_name = "FP")]
        fingerprint: String,
        /// The port that it listens on [default: 47810]
        #[arg(long)]
        port: Option<u16>,
        /// Subnets that it may connect from, besides its addresses
        #[arg(long, value_name = "NET", num_args = 1..)]
        allow_from: Vec<String>,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Add or remove an address
    Address {
        name: String,
        #[command(flatten)]
        value: AddOrRemove,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Add or remove a fingerprint, for a key change
    Key {
        name: String,
        #[command(flatten)]
        value: AddOrRemove,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Show the computers, and what of them is in force
    List {
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Take a computer away with its sessions and their rules, in force at
    /// once
    Remove {
        name: String,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum SessionCmd {
    /// Prepare a new session, without any right
    Add {
        /// Its name on this computer: the name of the computer, a hyphen and
        /// more
        alias: String,
        #[arg(long, value_name = "NAME")]
        computer: String,
        /// Its queue name on that computer
        #[arg(long, value_name = "NAME")]
        remote_name: String,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Show the sessions on other computers, and which are in force
    List {
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Take a session away with its rules, in force at once
    Remove {
        alias: String,
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum KeyCmd {
    /// Make the next key and print its fingerprint. The key in use stays
    New {
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Replace the key in use with the next key
    Use {
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
    /// Take the access of other users to the keys away
    Protect {
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    To,
    Control,
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            // The other arguments are not known, but this one is easy to find.
            if e.use_stderr() && std::env::args_os().any(|a| a == "--json") {
                let text = e.to_string();
                let first = text.split("\n\n").next().unwrap_or_default();
                let first = first.strip_prefix("error: ").unwrap_or(first);
                let words: Vec<&str> = first.split_whitespace().collect();
                return failure(&CqError::usage(words.join(" ")), true);
            }
            let _ = e.print();
            // clap uses exit 2 for usage errors, which `cq` uses for another
            // error.
            let code = if e.use_stderr() {
                exit::USAGE
            } else {
                exit::OK
            };
            return ExitCode::from(code as u8);
        }
    };
    let (json, result) = match cli.cmd {
        Cmd::Init {
            name,
            listen,
            port,
            root,
            json,
        } => (json, run_init(name, listen, port, root, json)),
        Cmd::Fingerprint { next, json } => (json, run_fingerprint(next, json)),
        Cmd::Key { cmd } => run_key(&cmd),
        Cmd::Check { json } => (json, run_check(json)),
        Cmd::Listen { value, json } => {
            let change = value.change(address, Change::Listen, Removal::Listen);
            (json, run_change(change, json))
        }
        Cmd::Set {
            key,
            value,
            unset,
            json,
        } => {
            let change = if unset { Change::Unset } else { Change::Set };
            let setting = Setting::parse(&key, value.as_deref());
            (json, run_change(setting.map(change), json))
        }
        Cmd::Computer { cmd } => run_computer(cmd),
        Cmd::Session { cmd } => run_session(cmd),
        Cmd::Allow {
            rule,
            types,
            both_ways,
            scope,
            json,
        } => (json, run_change(rule.allow(types, both_ways, scope), json)),
        Cmd::Deny { rule, types, json } => (json, run_change(rule.deny(types), json)),
        Cmd::Accept => (false, run_accept()),
        Cmd::Can {
            from,
            kind,
            third,
            fourth,
            json,
        } => {
            let result = question(from, kind, third, fourth).and_then(|q| run_can(&q, json));
            (json, result)
        }
        Cmd::Run => (false, run_bridge()),
        Cmd::Status { json } => (json, run_status(json)),
        Cmd::Doctor {
            computer: name,
            json,
        } => (json, run_doctor(name.as_deref(), json)),
    };
    match result {
        Ok(code) => ExitCode::from(code as u8),
        Err(e) => failure(&e, json),
    }
}

fn failure(e: &CqError, json: bool) -> ExitCode {
    if json {
        print_json(&Failure {
            schema: JSON_SCHEMA,
            error: &e.message,
            code: e.code,
        });
    } else {
        eprintln!("cq-bridge: {e}");
    }
    ExitCode::from(e.code as u8)
}

#[derive(Serialize)]
struct Failure<'a> {
    schema: u32,
    error: &'a str,
    code: i32,
}

fn print_json(value: &impl Serialize) {
    let text = serde_json::to_string(value).expect("the output always serialises");
    println!("{text}");
}

fn settings() -> Result<PathBuf> {
    settings_dir::find().map_err(CqError::error)
}

fn read_files() -> Result<Files> {
    Ok(Files::read(&settings()?))
}

fn run_init(
    name: String,
    listen: Vec<String>,
    port: Option<u16>,
    root: Option<PathBuf>,
    json: bool,
) -> Result<i32> {
    let root = match root {
        Some(root) => root,
        None => Root::from_env()?.path().to_owned(),
    };
    let args = init::Args {
        name,
        listen,
        port,
        root,
    };
    print_done(&init::run(&settings()?, &args)?, json);
    Ok(exit::OK)
}

fn run_fingerprint(next: bool, json: bool) -> Result<i32> {
    #[derive(Serialize)]
    struct Out {
        schema: u32,
        fingerprint: String,
        next: bool,
    }
    let fingerprint = keys::fingerprint(&settings()?, next)?;
    if json {
        print_json(&Out {
            schema: JSON_SCHEMA,
            fingerprint: fingerprint.to_string(),
            next,
        });
    } else {
        println!("{}", shown(&fingerprint));
    }
    Ok(exit::OK)
}

fn run_key(cmd: &KeyCmd) -> (bool, Result<i32>) {
    let (KeyCmd::New { json } | KeyCmd::Use { json } | KeyCmd::Protect { json }) = *cmd;
    let done = settings().and_then(|settings| {
        // Only to keep the keys out of it, so it is no error without one.
        let root = Root::from_env().ok();
        let root = root.as_ref().map(Root::path);
        match cmd {
            KeyCmd::New { .. } => keys::new(&settings, root),
            KeyCmd::Use { .. } => keys::use_next(&settings, root),
            KeyCmd::Protect { .. } => keys::protect(&settings),
        }
    });
    let result = done.map(|done| {
        print_done(&done, json);
        exit::OK
    });
    (json, result)
}

fn computer(name: &str) -> Result<ComputerName> {
    computer_name(name)
        .map_err(|rule| CqError::usage(format!("{name:?}: the computer name {rule}")))
}

fn address(s: &str) -> Result<Address> {
    Address::parse(s, cfg!(windows)).map_err(|rule| CqError::usage(format!("{s:?}: {rule}")))
}

fn fingerprint(s: &str) -> Result<Fingerprint> {
    Fingerprint::parse(s).map_err(|rule| CqError::usage(format!("{s:?}: {rule}")))
}

fn queue_name(s: String) -> Result<String> {
    if is_valid_name(&s) {
        Ok(s)
    } else {
        Err(CqError::usage(format!("{s:?} is not a queue name")))
    }
}

fn control_rule(from: String, command: &str, target: String) -> Result<Control> {
    let command = COMMANDS
        .into_iter()
        .find(|c| command_name(*c) == command)
        .ok_or_else(|| {
            CqError::usage(format!(
                "{command:?} is not a command: pause, resume, stop or wake"
            ))
        })?;
    Ok(Control {
        from: queue_name(from)?,
        command,
        target: queue_name(target)?,
        line: 0,
    })
}

impl AddOrRemove {
    fn change<T>(
        self,
        read: impl Fn(&str) -> Result<T>,
        add: impl Fn(T) -> Change,
        remove: impl Fn(T) -> Removal,
    ) -> Result<Change> {
        match (self.add, self.remove) {
            (Some(value), _) => read(&value).map(add),
            (None, value) => {
                let value = value.expect("clap needs one of the two");
                read(&value).map(remove).map(Change::Remove)
            }
        }
    }
}

impl RuleArgs {
    /// The two sessions of a message rule.
    fn pair(self) -> Result<(String, String)> {
        match self.target {
            None => Ok((queue_name(self.from)?, queue_name(self.third)?)),
            Some(more) => Err(CqError::usage(format!("{more:?} is one word too many"))),
        }
    }

    fn control(self, options: bool) -> Result<Control> {
        if options {
            return Err(CqError::usage(
                "--types, --both-ways and --scope are not for a control rule",
            ));
        }
        let target = self.target.ok_or_else(|| {
            CqError::usage("a control rule needs a TARGET: a computer for pause and resume, a session for stop and wake")
        })?;
        control_rule(self.from, &self.third, target)
    }

    fn allow(self, types: Vec<MsgType>, both_ways: bool, scope: Option<String>) -> Result<Change> {
        if matches!(self.kind, Kind::Control) {
            let options = !types.is_empty() || both_ways || scope.is_some();
            return self.control(options).map(Change::Control);
        }
        if types.is_empty() {
            return Err(CqError::usage(
                "a rule needs --types with task, info or result",
            ));
        }
        let (from, to) = self.pair()?;
        Ok(Change::Allow {
            from,
            to,
            types,
            both_ways,
            scope,
        })
    }

    fn deny(self, mut types: Vec<MsgType>) -> Result<Change> {
        let removal = if matches!(self.kind, Kind::Control) {
            Removal::Control(self.control(!types.is_empty())?)
        } else {
            if types.is_empty() {
                types = vec![MsgType::Task, MsgType::Info, MsgType::Result];
            }
            let (from, to) = self.pair()?;
            Removal::Allow { from, to, types }
        };
        Ok(Change::Remove(removal))
    }
}

fn run_change(change: Result<Change>, json: bool) -> Result<i32> {
    let change = change?;
    // Only to keep the files out of it, so it is no error without one.
    let root = Root::from_env().ok();
    let done = change::run(&settings()?, root.as_ref().map(Root::path), &change)?;
    print_done(&done, json);
    Ok(exit::OK)
}

fn run_accept() -> Result<i32> {
    // Only to keep the files out of it, so it is no error without one.
    let root = Root::from_env().ok();
    let root = root.as_ref().map(Root::path);
    print!("{}", accept::run(&settings()?, root, &mut Console)?);
    Ok(exit::OK)
}

fn run_bridge() -> Result<i32> {
    // Only to keep the files out of it, so it is no error without one.
    let root = Root::from_env().ok();
    run::run(&settings()?, root.as_ref().map(Root::path))?;
    Ok(exit::OK)
}

fn run_status(json: bool) -> Result<i32> {
    // One more place to look, so it is no error without one.
    let root = Root::from_env().ok();
    let root = root.as_ref().map(Root::path);
    let status = status::status(&settings()?, root, JSON_SCHEMA)?;
    if json {
        print_json(&status);
    } else {
        print!("{}", status.text());
    }
    Ok(status.code())
}

fn run_computer(cmd: ComputerCmd) -> (bool, Result<i32>) {
    let (change, json) = match cmd {
        ComputerCmd::Add {
            name,
            address,
            fingerprint,
            port,
            allow_from,
            json,
        } => (
            new_computer(&name, &address, &fingerprint, port, &allow_from),
            json,
        ),
        ComputerCmd::Address { name, value, json } => {
            let change = computer(&name).and_then(|name| {
                let add = |a| Change::Address(name.clone(), a);
                value.change(address, add, |a| Removal::Address(name.clone(), a))
            });
            (change, json)
        }
        ComputerCmd::Key { name, value, json } => {
            let change = computer(&name).and_then(|name| {
                let add = |f| Change::Fingerprint(name.clone(), f);
                value.change(fingerprint, add, |f| Removal::Fingerprint(name.clone(), f))
            });
            (change, json)
        }
        ComputerCmd::Remove { name, json } => {
            let removal = computer(&name).map(Removal::Computer);
            (removal.map(Change::Remove), json)
        }
        ComputerCmd::List { json } => {
            let all = read_files().and_then(|files| list::computers(&files));
            let show = |all: Vec<list::Computer>| {
                print_list("computers", &all, list::Computer::text, json);
            };
            return (json, all.map(show).map(|()| exit::OK));
        }
    };
    (json, run_change(change, json))
}

fn new_computer(
    name: &str,
    addresses: &[String],
    print: &str,
    port: Option<u16>,
    allow_from: &[String],
) -> Result<Change> {
    let nets = allow_from
        .iter()
        .map(|n| Subnet::parse(n).map_err(|rule| CqError::usage(format!("{n:?}: {rule}"))));
    let new = Computer {
        registration: None,
        addresses: addresses
            .iter()
            .map(|a| address(a))
            .collect::<Result<_>>()?,
        allow_from: nets.collect::<Result<_>>()?,
        port: port.unwrap_or(DEFAULT_PORT),
        fingerprints: vec![fingerprint(print)?],
        limits: Limits::default(),
    };
    Ok(Change::Computer(computer(name)?, Box::new(new)))
}

fn run_session(cmd: SessionCmd) -> (bool, Result<i32>) {
    let (change, json) = match cmd {
        SessionCmd::Add {
            alias,
            computer: of,
            remote_name,
            json,
        } => {
            let change = computer(&of).and_then(|computer| {
                Ok(Change::Session {
                    alias: queue_name(alias)?,
                    computer,
                    remote_name: queue_name(remote_name)?,
                })
            });
            (change, json)
        }
        SessionCmd::Remove { alias, json } => {
            let removal = queue_name(alias).map(Removal::Session);
            (removal.map(Change::Remove), json)
        }
        SessionCmd::List { json } => {
            let all = read_files().and_then(|files| list::sessions(&files));
            let show = |all: Vec<list::Session>| {
                print_list("sessions", &all, list::Session::text, json);
            };
            return (json, all.map(show).map(|()| exit::OK));
        }
    };
    (json, run_change(change, json))
}

/// One JSON object with the list `what`, or the text of each.
fn print_list<T: Serialize>(what: &str, all: &[T], text: impl Fn(&T) -> String, json: bool) {
    if json {
        #[derive(Serialize)]
        struct List<'a, T> {
            schema: u32,
            #[serde(flatten)]
            all: BTreeMap<&'a str, &'a [T]>,
        }
        print_json(&List {
            schema: JSON_SCHEMA,
            all: BTreeMap::from([(what, all)]),
        });
    } else if all.is_empty() {
        println!("No {what} are registered.");
    } else {
        print!("{}", all.iter().map(text).collect::<String>());
    }
}

fn print_done(done: &Done, json: bool) {
    if json {
        print_json(done);
    } else if let Some(warning) = &done.warning {
        eprintln!("cq-bridge: {warning}");
    } else {
        print!("{}", done.text());
    }
}

fn run_check(json: bool) -> Result<i32> {
    let report = check::report(&read_files()?);
    print_report(&report, json);
    Ok(if report.failed() {
        exit::INVALID
    } else {
        exit::OK
    })
}

fn run_doctor(name: Option<&str>, json: bool) -> Result<i32> {
    let only = name.map(computer).transpose()?;
    let settings = settings_dir::find().map_err(CqError::error)?;
    let report = doctor::run(&settings, &doctor::Facts::find(), only.as_ref())?;
    print_report(&report, json);
    Ok(if report.failed() {
        exit::CHECK_FAILED
    } else {
        exit::OK
    })
}

fn print_report(report: &Report, json: bool) {
    /// The object of `cq doctor`, with the version of the format first.
    #[derive(Serialize)]
    struct Out<'a> {
        schema: u32,
        #[serde(flatten)]
        report: &'a Report,
    }
    if json {
        print_json(&Out {
            schema: JSON_SCHEMA,
            report,
        });
    } else {
        print!("{}", report.text());
    }
}

/// A wrong word in the question is a usage error: exit 5 would read as "no".
fn question(from: String, kind: Kind, third: String, fourth: String) -> Result<Question> {
    match kind {
        Kind::To => Ok(Question::Send {
            from: queue_name(from)?,
            to: queue_name(third)?,
            kind: MsgType::from_str(&fourth, false).map_err(|_| {
                CqError::usage(format!("{fourth:?} is not a type: task, info or result"))
            })?,
        }),
        Kind::Control => {
            let Control {
                from,
                command,
                target,
                line: _,
            } = control_rule(from, &third, fourth)?;
            Ok(Question::Control {
                from,
                command,
                target,
            })
        }
    }
}

fn run_can(question: &Question, json: bool) -> Result<i32> {
    #[derive(Serialize)]
    struct Out<'a> {
        schema: u32,
        allowed: bool,
        reason: &'a str,
        line: Option<usize>,
        note: Option<&'a str>,
    }
    let answer = can::answer(&read_files()?, question);
    if json {
        print_json(&Out {
            schema: JSON_SCHEMA,
            allowed: answer.allowed,
            reason: &answer.reason,
            line: answer.line,
            note: answer.note.as_deref(),
        });
    } else if answer.allowed {
        let line = answer
            .line
            .map_or_else(String::new, |n| format!(" ({}, line {n})", files::EDITED));
        println!("yes: {}{line}", answer.reason);
        if let Some(other) = &answer.other {
            println!("This is what this computer allows. {other} has its own rules.");
        }
        if let Some(note) = &answer.note {
            println!("Note: {note}.");
        }
    } else {
        println!("no: {}", answer.reason);
    }
    Ok(if answer.allowed {
        exit::OK
    } else {
        exit::REFUSED
    })
}
