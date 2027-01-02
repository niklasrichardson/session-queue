//! `cq-bridge init`: the first `bridge.toml` and the first key
//! (`docs/BRIDGE.md`, sections 4.3 and 12.3).

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use cq::error::{CqError, Result};
use cq::fsutil::{self, DurableMoveError, MoveError, step_done};
use cq::platform::local_addresses;

use crate::check;
use crate::files::{EDITED, Files, place_problems};
use crate::folders::Folders;
use crate::keys::{CURRENT, FOLDER, KeyFile, NEXT, WITHOUT_RULES, moved, write_tmp};
use crate::output::{Done, Outcome};
use crate::rules::{File, Problem, parse};
use crate::values::Address;

pub struct Args {
    pub name: String,
    pub listen: Vec<String>,
    pub port: Option<u16>,
    /// The root that `cq` would use, unless the command names one.
    pub root: PathBuf,
}

/// Write both files, or neither. A crash between the two leaves `bridge.toml`
/// without a key: then `key new` and `key use` give it one. The other order
/// would leave a key that only stops the next `init`.
pub fn run(settings: &Path, args: &Args) -> Result<Done> {
    let root = root_path(&args.root)?;
    let text = rules_file(args, &root)?;
    let rules = parse(text.as_bytes(), File::Edited).map_err(|p| usage(&p))?;
    let problems = place_problems(&rules, settings);
    if !problems.is_empty() {
        let mut e = usage(&problems);
        e.message.push_str(&format!(
            ". The queue root is {}; --root names another one, and cq init makes a queue",
            root.display()
        ));
        return Err(e);
    }
    // Before a folder is made, and again under the lock.
    nothing_there(settings)?;
    let folders = Folders::open(settings, std::slice::from_ref(&root))?;
    nothing_there(settings)?;

    let edited = settings.join(EDITED);
    let current = folders.keys.join(CURRENT);
    let key = KeyFile::make()?;
    let tmp = write_tmp(&key, &current)?;
    step_done("init.key-written");
    let clean = |_: &CqError| {
        let _ = std::fs::remove_file(&tmp);
    };
    write_rules(settings, &edited, &text).inspect_err(clean)?;
    step_done("init.rules");
    moved(fsutil::move_durable(&tmp, &current), &current, &key)
        .inspect_err(clean)
        .map_err(|e| {
            CqError::new(
                e.code,
                format!(
                    "{} is written, but the key is not ready: {}. To see whether there is a key: cq-bridge fingerprint",
                    edited.display(),
                    e.message
                ),
            )
        })?;
    step_done("init.key");

    let mut done = Done::new(Outcome::Prepared);
    done.changes = vec![
        format!("Made {}", edited.display()),
        format!("Made {}", current.display()),
        format!("The queue root is {}", rules.queue_root.path.display()),
    ];
    done.waiting = check::waiting(&Files::read(settings));
    done.file_changed = true;
    done.fingerprint = Some(key.fingerprint);
    done.next = vec![
        "do the same on the other computer".to_owned(),
        "add the other computer: cq-bridge computer add NAME --address ADDRESS --fingerprint FINGERPRINT".to_owned(),
        "the owner runs cq-bridge accept in a terminal".to_owned(),
    ];
    Ok(done)
}

/// The rules of `bridge.toml` apply to the arguments too. The line is one of
/// a file that does not exist.
pub fn usage(problems: &[Problem]) -> CqError {
    let all: Vec<String> = problems
        .iter()
        .map(|p| {
            let p = Problem {
                line: None,
                ..p.clone()
            };
            p.to_string()
        })
        .collect();
    CqError::usage(all.join("; "))
}

/// `path` as `bridge.toml` has it: absolute, and on Windows with forward
/// slashes.
pub fn root_path(path: &Path) -> Result<PathBuf> {
    let full = std::path::absolute(path)
        .map_err(|e| CqError::usage(format!("the queue root {}: {e}", path.display())))?;
    let Some(text) = full.to_str() else {
        return Err(CqError::usage(format!(
            "the queue root {} is not valid Unicode",
            full.display()
        )));
    };
    Ok(if cfg!(windows) {
        text.replace('\\', "/").into()
    } else {
        full
    })
}

fn rules_file(args: &Args, root: &Path) -> Result<String> {
    if args.listen.is_empty() {
        return Err(CqError::usage(which_address(&args.name)));
    }
    let root = root.to_str().expect("root_path gives valid Unicode");
    // A JSON string is a TOML string too.
    let quoted = |s: &str| serde_json::Value::from(s).to_string();
    let listen: Vec<String> = args.listen.iter().map(|a| quoted(a)).collect();
    let mut out = format!(
        "# Rules of cq-bridge on this computer, made by cq-bridge init. The format is in\n\
         # docs/BRIDGE.md of cq, section 2. To check them: cq-bridge check\n\
         format = 1\n\
         name = {}\n\
         queue_root = {}\n\
         \n\
         [listen]\n\
         addresses = [{}]\n",
        quoted(&args.name),
        quoted(root),
        listen.join(", ")
    );
    if let Some(port) = args.port {
        out.push_str(&format!("port = {port}\n"));
    }
    Ok(out)
}

/// Without `--listen`: the addresses to choose from.
fn which_address(name: &str) -> String {
    let start = "--listen needs an address of this computer that the other computer can reach";
    match local_addresses() {
        Ok(all) => match private_addresses(&all).as_slice() {
            [] => format!("{start}. No private address was found"),
            found => format!(
                "{start}. Its private addresses: {}. For example: cq-bridge init --name {name} --listen {}",
                found.join(", "),
                found[0]
            ),
        },
        Err(e) => format!("{start}. They cannot be listed: {e}"),
    }
}

/// Those that `bridge.toml` accepts, as it writes them, without loopback.
/// IPv4 comes first, and an address with an interface last.
pub fn private_addresses(all: &[(IpAddr, String)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (ip, interface) in all {
        let windows = cfg!(windows);
        let address = Address::parse(&ip.to_string(), windows)
            .or_else(|_| Address::parse(&format!("{ip}%{interface}"), windows));
        if let Ok(address) = address
            && !address.is_loopback()
            && !out.contains(&address.to_string())
        {
            out.push(address.to_string());
        }
    }
    out.sort_by_key(|a| (a.contains(':'), a.contains('%')));
    out
}

/// `init` never replaces anything (exit 5).
fn nothing_there(settings: &Path) -> Result<()> {
    let edited = settings.join(EDITED);
    let current = settings.join(FOLDER).join(CURRENT);
    let next = settings.join(FOLDER).join(NEXT);
    // An error that is not "not found" counts as there.
    let there = |path: &Path| !matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    let no_rules = format!("but {EDITED} does not. {WITHOUT_RULES}");
    let (found, fix) = match (there(&edited), there(&current), there(&next)) {
        (false, false, false) => return Ok(()),
        (true, true, _) => (
            &edited,
            "and so does a key. To see its fingerprint: cq-bridge fingerprint",
        ),
        (true, false, false) => (
            &edited,
            "but there is no key. To make one: cq-bridge key new, then cq-bridge key use",
        ),
        (true, false, true) => (
            &edited,
            "but there is no key in use. To use the next one: cq-bridge key use",
        ),
        (false, true, _) => (&current, no_rules.as_str()),
        (false, false, true) => (&next, no_rules.as_str()),
    };
    Err(CqError::refused(format!(
        "{} exists already, {fix}. Nothing was changed",
        found.display()
    )))
}

/// Write `bridge.toml` where none is, in one durable move.
fn write_rules(settings: &Path, edited: &Path, text: &str) -> Result<()> {
    let failed = |e| CqError::io(format!("write {}", edited.display()), e);
    let tmp =
        fsutil::write_tmp(settings, &format!(".{EDITED}"), text.as_bytes()).map_err(failed)?;
    let result = match fsutil::move_durable(&tmp, edited) {
        Ok(()) => return Ok(()),
        // It is in its place: write the same content again.
        Err(DurableMoveError::NotDurable(_)) => {
            return fsutil::rewrite_durable(edited, settings).map(drop).map_err(|e| {
                CqError::error(format!(
                    "{} is in its place, but a power cut could undo that: {e}. There is no key yet: cq-bridge key new, then cq-bridge key use",
                    edited.display()
                ))
            });
        }
        Err(DurableMoveError::NotMoved(MoveError::Exists)) => Err(CqError::refused(format!(
            "{} exists now. Nothing was changed",
            edited.display()
        ))),
        Err(DurableMoveError::NotMoved(MoveError::Failed(e)) | DurableMoveError::Unknown(e)) => {
            Err(failed(e))
        }
        Err(DurableMoveError::NotMoved(MoveError::Gone)) => {
            Err(failed(std::io::Error::other("its temporary file is gone")))
        }
    };
    let _ = std::fs::remove_file(&tmp);
    result
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use cq::error::exit;
    use cq::faults::Disk;

    use super::*;
    use crate::fixtures::Setup;
    use crate::keys;

    #[test]
    fn it_writes_a_valid_file_and_a_key_and_never_twice() {
        let t = Setup::new();
        let mut args = t.init();
        args.listen.push("fd00::1".to_owned());
        args.port = Some(50000);
        let done = run(&t.settings(), &args).unwrap();
        let files = t.read();
        let rules = files.edited.unwrap();
        assert_eq!(rules.name.as_str(), "pc");
        assert_eq!(rules.queue_root.path, t.root());
        let listen: Vec<String> = rules
            .listen
            .addresses
            .iter()
            .map(Address::to_string)
            .collect();
        assert_eq!(listen, ["192.168.1.10", "fd00::1"]);
        assert_eq!(rules.listen.port, 50000);
        assert!(files.in_force.is_none());
        // The name, the root, two addresses and the port.
        assert_eq!((done.result, done.waiting), (Outcome::Prepared, 5));
        let own = keys::fingerprint(&t.settings(), false).unwrap();
        assert_eq!(done.fingerprint, Some(own));

        let before = t.content();
        let e = run(&t.settings(), &args).unwrap_err();
        assert_eq!(e.code, exit::REFUSED);
        assert!(t.content() == before);
    }

    #[test]
    fn it_refuses_when_only_one_of_the_files_is_there() {
        for (file, advice) in [
            ("bridge.toml", "cq-bridge key new"),
            ("keys/bridge.pem", "bridge.toml does not"),
            ("keys/bridge-next.pem", "bridge.toml does not"),
        ] {
            let t = Setup::new();
            std::fs::create_dir(t.settings().join(FOLDER)).unwrap();
            std::fs::write(t.settings().join(file), "mine").unwrap();
            let before = t.content();
            let e = run(&t.settings(), &t.init()).unwrap_err();
            assert_eq!(e.code, exit::REFUSED, "{file}");
            assert!(e.message.contains(advice), "{e}");
            assert!(t.content() == before, "{file}");
        }
    }

    #[test]
    fn wrong_arguments_change_nothing() {
        let t = Setup::new();
        let before = t.content();
        let refused = |change: &dyn Fn(&mut Args)| {
            let mut args = t.init();
            change(&mut args);
            let e = run(&t.settings(), &args).unwrap_err();
            assert_eq!(e.code, exit::USAGE, "{e}");
            assert!(!e.message.starts_with("line "), "{e}");
            e.message
        };
        assert!(refused(&|a| a.name = "my-pc".to_owned()).starts_with("name "));
        assert!(refused(&|a| a.name = "pc\"\n[x]".to_owned()).starts_with("name "));
        assert!(refused(&|a| a.listen = vec!["8.8.8.8".to_owned()]).contains("8.8.8.8"));
        assert!(refused(&|a| a.port = Some(80)).starts_with("listen.port "));
        // No queue there, and a queue that has the settings folder in it.
        assert!(refused(&|a| a.root = t.settings()).contains("cq init makes a queue"));
        let above = t.settings().parent().unwrap().to_owned();
        cq::root::Root::at(above.clone()).init().unwrap();
        assert!(refused(&|a| a.root = above.clone()).contains("inside the queue root"));
        assert!(refused(&|a| a.listen.clear()).starts_with("--listen needs"));
        assert!(!t.settings().join(EDITED).exists());
        assert!(!t.settings().join(FOLDER).exists());
        assert!(before.len() < t.content().len(), "the queue of this test");
    }

    #[test]
    fn a_crash_leaves_nothing_or_a_state_that_key_new_repairs() {
        for (step, rules, key) in [
            ("init.key-written", false, false),
            ("init.rules", true, false),
            ("init.key", true, true),
        ] {
            let t = Setup::new();
            let disk = Disk::watch();
            let run = || run(&t.settings(), &t.init());
            assert!(disk.crash_after(step, run).is_none());
            disk.power_cut();
            assert_eq!(t.settings().join(EDITED).exists(), rules, "{step}");
            let own = keys::own(&t.settings()).unwrap();
            assert_eq!(own.len(), usize::from(key), "{step}");
            if !rules {
                run().unwrap();
            } else {
                assert_eq!(run().unwrap_err().code, exit::REFUSED);
            }
            if rules && !key {
                keys::new(&t.settings(), None).unwrap();
                keys::use_next(&t.settings(), None).unwrap();
            }
            assert!(t.read().edited.is_ok());
            assert_eq!(keys::own(&t.settings()).unwrap().len(), 1);
        }
    }

    #[test]
    fn the_list_has_only_addresses_that_the_rules_accept() {
        let interface = if cfg!(windows) { "12" } else { "en0" };
        let all = [
            Ipv6Addr::LOCALHOST.into(),
            Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1).into(),
            Ipv6Addr::new(0x2a00, 0, 0, 0, 0, 0, 0, 1).into(),
            Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1).into(),
            Ipv4Addr::LOCALHOST.into(),
            Ipv4Addr::new(8, 8, 8, 8).into(),
            Ipv4Addr::new(192, 168, 1, 10).into(),
            Ipv4Addr::new(192, 168, 1, 10).into(),
        ]
        .map(|ip: IpAddr| (ip, interface.to_owned()));
        assert_eq!(
            private_addresses(&all),
            [
                "192.168.1.10".to_owned(),
                "fd00::1".to_owned(),
                format!("fe80::1%{interface}")
            ]
        );
    }
}
