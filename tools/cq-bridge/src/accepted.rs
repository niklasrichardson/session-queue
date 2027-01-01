//! Writing the accepted copy, `state/bridge/accepted.toml` in the settings
//! folder (`docs/BRIDGE.md`, section 2.5). `rules` reads it.
//!
//! The structs are taken apart field by field, so a new field does not
//! compile until somebody decides here how it is written.

use std::fmt::{Display, Write};
use std::io;
use std::path::Path;

use cq::bridge::history::Stamp;
use cq::bridge::values::Registration;
use cq::fsutil;

use crate::rules::{
    Allow, Computer, Control, File, Limits, Listen, MAX_BYTES, QueueRoot, Rules, Session,
    command_name, parse,
};

/// Write `rules` as the accepted copy at `path`, so that it survives a power
/// cut once this returns without an error. It needs its stamp, which the
/// caller raises for another content, and every computer and session needs
/// its registration. What `parse` would refuse is not written. The caller
/// holds the rules lock.
pub fn write(path: &Path, rules: &Rules) -> io::Result<()> {
    let text = text(rules).map_err(invalid)?;
    let again = parse(text.as_bytes(), File::Accepted).map_err(|problems| {
        let problems: Vec<String> = problems.iter().map(ToString::to_string).collect();
        invalid(problems.join("; "))
    })?;
    if self::text(&again).as_ref() != Ok(&text) {
        return Err(invalid("it would not say the same when it is read".into()));
    }
    fsutil::write_durable(path, text.as_bytes())
}

/// What the file has after a write that failed.
pub enum Left {
    Old,
    New,
    /// It cannot be read, or has neither of the two.
    Unknown,
}

/// `write`, which after an error also says what the file has now.
pub fn replace(path: &Path, rules: &Rules) -> Result<(), (io::Error, Left)> {
    let read = || match fsutil::read_regular(path, MAX_BYTES) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        bytes => bytes.map(Some),
    };
    let before = read();
    write(path, rules).map_err(|e| {
        let left = match (read(), before, text(rules)) {
            (Ok(now), Ok(before), _) if now == before => Left::Old,
            (Ok(Some(now)), _, Ok(new)) if now == new.as_bytes() => Left::New,
            _ => Left::Unknown,
        };
        (e, left)
    })
}

fn invalid(problem: String) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("the new accepted copy is not valid: {problem}"),
    )
}

/// Both allow the same. The stamp and its mark, lines, the order, and the notes in
/// `scopes` do not count.
pub fn same_access(a: &Rules, b: &Rules) -> bool {
    let sorted = |rules: &Rules| {
        let mut rules = rules.clone().without_lines();
        rules.stamp = None;
        rules.uncompared = false;
        rules.scopes.clear();
        rules.listen.addresses.sort_by_key(ToString::to_string);
        for c in rules.computers.values_mut() {
            c.addresses.sort_by_key(ToString::to_string);
            c.allow_from.sort_by_key(ToString::to_string);
            c.fingerprints.sort();
        }
        for rule in &mut rules.allow {
            rule.types.sort_by_key(|t| t.as_str());
        }
        rules.allow.sort_by_key(|r| (r.from.clone(), r.to.clone()));
        rules
            .control
            .sort_by_key(|r| (r.from.clone(), command_name(r.command), r.target.clone()));
        rules
    };
    sorted(a) == sorted(b)
}

/// A JSON string is a TOML string too, but for U+007F, which TOML wants to be
/// escaped.
fn quoted(value: impl Display) -> String {
    let json = serde_json::Value::from(value.to_string()).to_string();
    json.replace('\u{7f}', "\\u007f")
}

fn list<T: Display>(values: impl IntoIterator<Item = T>) -> String {
    let values: Vec<String> = values.into_iter().map(quoted).collect();
    format!("[{}]", values.join(", "))
}

/// The text of the accepted copy. Every value is written, also one that is
/// the default, so a later version with another default reads the same.
fn text(rules: &Rules) -> Result<String, String> {
    let Rules {
        stamp,
        uncompared,
        name,
        queue_root: QueueRoot { path, line: _ },
        listen: Listen { addresses, port },
        computers,
        sessions,
        allow,
        control,
        // Notes that need no accept: only those in bridge.toml count, and
        // here they could make the file too long.
        scopes: _,
    } = rules;
    let path = path
        .to_str()
        .ok_or_else(|| format!("the queue root {} is not valid Unicode", path.display()))?;
    let Some(Stamp { id, revision }) = stamp else {
        return Err("it has no id".to_owned());
    };
    let registered = |of: &str, registration: &Option<Registration>| match registration {
        Some(r) => Ok(quoted(r.as_str())),
        None => Err(format!("{of} has no registration")),
    };
    let mut out = format!(
        "format = 1\nid = {}\nrevision = {revision}\n{}name = {}\nqueue_root = {}\n\n[listen]\naddresses = {}\nport = {port}\n",
        quoted(id.as_str()),
        if *uncompared {
            "uncompared = true\n"
        } else {
            ""
        },
        quoted(name),
        quoted(path),
        list(addresses)
    );
    let mut add = |text: String| out.write_str(&text).expect("a String takes every text");
    for (name, c) in computers {
        let Computer {
            registration,
            addresses,
            allow_from,
            port,
            fingerprints,
            limits:
                Limits {
                    expire_hours,
                    max_waiting,
                    messages_per_hour,
                },
        } = c;
        add(format!(
            "\n[computers.{name}]\nregistration = {}\naddresses = {}\nallow_from = {}\nport = {port}\nfingerprints = {}\n\
             limits = {{ expire_hours = {expire_hours}, max_waiting = {max_waiting}, messages_per_hour = {messages_per_hour} }}\n",
            registered(name.as_str(), registration)?,
            list(addresses),
            list(allow_from),
            list(fingerprints)
        ));
    }
    for (alias, s) in sessions {
        let Session {
            registration,
            computer,
            remote_name,
            line: _,
        } = s;
        add(format!(
            "\n[sessions.{alias}]\nregistration = {}\ncomputer = {}\nremote_name = {}\n",
            registered(alias, registration)?,
            quoted(computer),
            quoted(remote_name)
        ));
    }
    for rule in allow {
        let Allow {
            from,
            to,
            types,
            line: _,
        } = rule;
        add(format!(
            "\n[[allow]]\nfrom = {}\nto = {}\ntypes = {}\n",
            quoted(from),
            quoted(to),
            list(types.iter().map(|t| t.as_str()))
        ));
    }
    for rule in control {
        let Control {
            from,
            command,
            target,
            line: _,
        } = rule;
        add(format!(
            "\n[[control]]\nfrom = {}\ncommand = {}\ntarget = {}\n",
            quoted(from),
            quoted(command_name(*command)),
            quoted(target)
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{ROOT, Setup, accepted, edit, example, pc};
    use crate::force::tests::rows;

    /// Without what the copy does not keep.
    fn kept(mut rules: Rules) -> Rules {
        rules.scopes.clear();
        rules.without_lines()
    }

    #[test]
    fn what_is_written_reads_back_the_same() {
        let setup = Setup::new();
        let path = setup.accepted_path();
        let odd_root = format!("{ROOT}/it's a \u{e9} [x] # y");
        let odd = edit(&pc(), &format!("\"{ROOT}\""), &format!("\"{odd_root}\""));
        let mut marked = accepted(&pc());
        marked.uncompared = true;
        write(&path, &marked).unwrap();
        assert_eq!(kept(setup.read_accepted()), kept(marked));
        let mut texts = vec![pc(), example("mac", ROOT), odd];
        texts.extend(rows().into_iter().flat_map(|(a, b, _)| [a, b]));
        for text in texts {
            let rules = accepted(&text);
            write(&path, &rules).unwrap();
            assert_eq!(kept(setup.read_accepted()), kept(rules), "{text}");
        }
        assert_eq!(setup.temporary_files(), 0);
    }

    #[test]
    fn what_could_not_be_read_is_not_written() {
        let setup = Setup::accepted();
        let before = setup.content();
        let mut unregistered = accepted(&pc());
        unregistered
            .sessions
            .values_mut()
            .for_each(|s| s.registration = None);
        let mut relative = accepted(&pc());
        relative.queue_root.path = "queue".into();
        let mut unstamped = accepted(&pc());
        unstamped.stamp = None;
        // TOML has no larger number.
        let mut last = accepted(&pc());
        last.stamp.as_mut().unwrap().revision = i64::MAX as u64 + 1;
        // More than the reader takes.
        let mut large = accepted(&pc());
        let session = large.sessions.values().next().unwrap().clone();
        for n in 0..3000 {
            large.sessions.insert(format!("mac-{n}"), session.clone());
        }
        for rules in [unregistered, relative, unstamped, last, large] {
            let e = write(&setup.accepted_path(), &rules).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{e}");
            assert!(setup.content() == before);
        }
    }

    #[test]
    fn every_character_reads_back() {
        for c in (0..=0x3_ffff).filter_map(char::from_u32) {
            // Each alone: one that is refused must not hide behind another.
            if c.is_control() || (c as u32).is_multiple_of(97) || "\"\\'\u{feff}".contains(c) {
                let text = format!("a = {}", quoted(format!("x{c}y")));
                let table: toml::Table = text.parse().unwrap_or_else(|e| panic!("{c:?}: {e}"));
                assert_eq!(table["a"].as_str(), Some(&*format!("x{c}y")));
            }
        }
    }

    #[test]
    fn the_order_and_the_notes_are_no_access() {
        let a = accepted(&pc());
        let mut b = a.clone();
        b.scopes.clear();
        b.allow.reverse();
        b.allow.iter_mut().for_each(|r| r.types.reverse());
        b.control.reverse();
        assert!(a != b && same_access(&a, &b));
        b.control.pop();
        assert!(!same_access(&a, &b));
        for (narrow, wide, change) in rows() {
            assert!(
                !same_access(&accepted(&narrow), &accepted(&wide)),
                "{change}"
            );
        }
    }
}
