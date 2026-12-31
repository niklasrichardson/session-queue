//! `cq-bridge`: the bridge between the queues of two computers
//! (`docs/BRIDGE.md`). So far it only reads the rules files: `check` and
//! `can`. It has no network code and changes nothing.

mod can;
mod check;
mod files;
#[cfg(test)]
mod fixtures;
mod force;
mod rules;
mod values;
// Nothing connects yet: the network part is the first to use it.
#[allow(dead_code)]
mod wire;

use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use cq::check::Report;
use cq::error::{CqError, Result, exit};
use cq::message::MsgType;
use cq::names::is_valid_name;
use cq::settings_dir;
use serde::Serialize;

use can::Question;
use files::Files;
use rules::{COMMANDS, command_name};

/// Goes up when a field of the JSON output changes its meaning.
const JSON_SCHEMA: u32 = 1;

#[derive(Parser)]
#[command(
    name = "cq-bridge",
    version,
    about = "Bridge between the cq queues of two computers. In development: it cannot connect yet"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Check the rules files and show what each rule allows. Exit 3 when
    /// one of the files has an error
    Check {
        /// Print one JSON object
        #[arg(long)]
        json: bool,
    },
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
        Cmd::Check { json } => (json, run_check(json)),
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

fn read_files() -> Result<Files> {
    let settings = settings_dir::find().map_err(CqError::error)?;
    Ok(Files::read(&settings))
}

fn run_check(json: bool) -> Result<i32> {
    /// The object of `cq doctor`, with the version of the format first.
    #[derive(Serialize)]
    struct Out<'a> {
        schema: u32,
        #[serde(flatten)]
        report: &'a Report,
    }
    let report = check::report(&read_files()?);
    if json {
        print_json(&Out {
            schema: JSON_SCHEMA,
            report: &report,
        });
    } else {
        print!("{}", report.text());
    }
    Ok(if report.failed() {
        exit::INVALID
    } else {
        exit::OK
    })
}

/// A wrong word in the question is a usage error: exit 5 would read as "no".
fn question(from: String, kind: Kind, third: String, fourth: String) -> Result<Question> {
    let name = |s: String| {
        if is_valid_name(&s) {
            Ok(s)
        } else {
            Err(CqError::usage(format!("{s:?} is not a queue name")))
        }
    };
    let from = name(from)?;
    match kind {
        Kind::To => Ok(Question::Send {
            from,
            to: name(third)?,
            kind: MsgType::from_str(&fourth, false).map_err(|_| {
                CqError::usage(format!("{fourth:?} is not a type: task, info or result"))
            })?,
        }),
        Kind::Control => Ok(Question::Control {
            from,
            command: COMMANDS
                .into_iter()
                .find(|c| command_name(*c) == third)
                .ok_or_else(|| {
                    CqError::usage(format!(
                        "{third:?} is not a command: pause, resume, stop or wake"
                    ))
                })?,
            target: name(fourth)?,
        }),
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
