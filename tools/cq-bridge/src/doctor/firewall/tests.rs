use cq::check::Status::{self, Ok as OK, Warn as WARN};

use super::super::tests::{all, facts, one, run_with, says};
use super::*;
use crate::fixtures::{Setup, edit};

/// The PC, which lets in the Mac at 192.168.1.20 to port 47810.
fn with(found: Found) -> Report {
    let t = Setup::accepted();
    let mut f = facts(&t);
    f.firewall = found;
    let r = run_with(&t, &f);
    assert!(all(&r, ID).iter().all(|c| c.status != Status::Fail));
    r
}

fn profiles() -> Vec<Profile> {
    let profile = |name| Profile {
        name,
        is_on: true,
        blocks_all: false,
        lets_in: false,
    };
    ["Private", "Public", "Domain"].map(profile).into()
}

fn windows(rules: &[&str]) -> Windows {
    let parse = |(i, text): (usize, &&str)| {
        let text = format!("v2.33|Active=TRUE|Dir=In|{text}|Name=rule {i}|");
        Rule::parse(&format!("{{{i}}}"), &text)
    };
    Windows {
        rules: rules.iter().enumerate().filter_map(parse).collect(),
        profiles: profiles(),
        has_policy: false,
        others: Vec::new(),
        connected: vec!["Private"],
    }
}

fn on(w: Windows) -> Report {
    with(Found::Windows(Box::new(w)))
}

const GOOD: &str = "Action=Allow|Protocol=6|Profile=Private|LPort=47810|RA4=192.168.1.20";

#[test]
fn a_rule_for_the_listed_addresses_is_ok() {
    for rule in [
        GOOD,
        "Action=Allow|Protocol=6|LPort=47810|RA4=192.168.1.20/255.255.255.255",
        "Action=Allow|LPort2_10=47000-48000|RA42=192.168.1.20-192.168.1.20",
        "Action=Allow|Protocol=6|App=c:/tools/CQ-BRIDGE.exe|RA4=192.168.1.20/32|Edge=TRUE",
    ] {
        let r = on(windows(&[rule]));
        assert_eq!(one(&r, ID).status, OK, "{rule}: {:?}", one(&r, ID));
    }
    let text = &one(&on(windows(&[GOOD])), ID).detail.clone();
    assert!(text.ends_with("networks of the kind Private"), "{text}");
}

/// The same rules, in networks of other kinds.
#[test]
fn a_rule_for_another_kind_of_network_is_not_ok() {
    let at = |rules: &[&str], connected: &[&'static str]| {
        let mut w = windows(rules);
        w.connected = connected.to_vec();
        on(w)
    };
    let r = at(&[GOOD], &["Public"]);
    says(&r, ID, WARN, "in a network of the kind Public");
    says(&r, ID, WARN, "must be Private: Get-NetConnectionProfile");
    // Windows makes such a rule when somebody cancels its question. To take
    // it away would not help here.
    let cancelled = "Action=Block|Protocol=6|Profile=Public|App=C:/Tools/cq-bridge.exe";
    let r = at(&[GOOD, cancelled], &["Public"]);
    says(&r, ID, WARN, "must be Private");
    assert_eq!(all(&r, ID).len(), 1);
    // Nobody knows which one the other computer is in.
    for (connected, words) in [
        (&["Private", "Public"][..], "more than one network"),
        (&[], "could not be read"),
    ] {
        let r = at(&[GOOD], connected);
        says(&r, ID, WARN, words);
        says(&r, ID, WARN, "must be Private. To change");
        assert!(all(&r, ID).iter().all(|c| c.status == WARN));
    }
    let everywhere = GOOD.replace("Profile=Private|", "");
    for connected in [&["Private", "Public"][..], &["Public"], &[]] {
        assert_eq!(one(&at(&[&everywhere], connected), ID).status, OK);
    }
    // A new rule is for the right kind, and says what else it needs.
    let r = at(&[], &["Domain"]);
    says(&r, ID, WARN, "-Profile Domain");
    assert!(!r.text().contains("Get-NetConnectionProfile"));
    for rules in [&[][..], &["Action=Allow|Protocol=6|LPort=47810"]] {
        let r = at(rules, &["Public"]);
        let fix = "-RemoteAddress 192.168.1.20 -Profile Private. This computer is in a network of the kind Public now. For this rule, the network of the bridge must be Private: Get-NetConnectionProfile";
        says(&r, ID, WARN, fix);
    }
    // Where the firewall is off, the line about that is enough.
    let mut w = windows(&[GOOD]);
    w.profiles[1].is_on = false;
    w.connected = vec!["Public"];
    says(&on(w), ID, WARN, "is off");
}

#[test]
fn only_who_is_in_force_gets_a_rule() {
    let t = Setup::new();
    t.write_edited(&t.pc());
    let mut f = facts(&t);
    f.firewall = Found::Windows(Box::new(windows(&[])));
    let r = run_with(&t, &f);
    says(&r, ID, WARN, "nothing is in force");
    assert!(!r.text().contains("192.168.1.20 -Profile"));
    crate::fixtures::accept(&t, &t.pc());
    t.update().unwrap();
    says(
        &run_with(&t, &f),
        ID,
        WARN,
        "-RemoteAddress 192.168.1.20 -Profile Private",
    );
}

#[test]
fn a_rule_that_is_not_for_the_bridge_does_not_count() {
    for rule in [
        "Action=Allow|Protocol=17|LPort=47810|RA4=192.168.1.20",
        "Action=Allow|Protocol=6|LPort=47811|RA4=192.168.1.20",
        "Action=Allow|Protocol=6|LPort=RPC|RA4=192.168.1.20",
        "Action=Allow|Protocol=6|App=C:/other.exe|RA4=192.168.1.20",
        "Action=Allow|Protocol=6|Svc=dns|LPort=47810|RA4=192.168.1.20",
        "Action=Allow|Protocol=6|LPort=47810|RA4=192.168.1.21",
        "Action=Allow|Protocol=6|LPort=47810|RA6=fd00::1",
    ] {
        let r = on(windows(&[rule]));
        let fix = "New-NetFirewallRule -DisplayName cq-bridge -Direction Inbound -Action Allow -Protocol TCP -LocalPort 47810 -RemoteAddress 192.168.1.20 -Profile Private";
        if rule.contains("192.168.1.21") || rule.contains("fd00") {
            says(&r, ID, WARN, "more than the listed addresses");
        } else {
            says(&r, ID, WARN, fix);
        }
    }
    for text in ["Active=FALSE|Dir=In|", "Active=TRUE|Dir=Out|"] {
        assert!(Rule::parse("x", &format!("v2.33|Action=Allow|{text}")).is_none());
    }
}

#[test]
fn a_rule_that_lets_in_more_is_said_with_its_command() {
    for from in [
        "",
        "|RA4=LocalSubnet",
        "|RA4=192.168.1.0/24",
        // A word that is not known here, also next to a good address.
        "|RA4=Internet",
        "|RA4=192.168.1.20|RA4=Internet",
    ] {
        let rule = format!("Action=Allow|Protocol=6|LPort=47810{from}");
        let r = on(windows(&[GOOD, &rule]));
        let fix = "Set-NetFirewallRule -Name '{1}' -RemoteAddress 192.168.1.20 -Profile Private";
        says(&r, ID, WARN, fix);
        assert_eq!(one(&r, ID).subject.as_deref(), Some("rule 1"));
    }
    // One for every program and port can have other uses.
    let r = on(windows(&["Action=Allow|Protocol=6"]));
    says(&r, ID, WARN, "look first at what needs it");
}

#[test]
fn what_blocks_the_bridge_is_said() {
    let block = "Action=Block|Protocol=6|App=C:/Tools/cq-bridge.exe";
    says(
        &on(windows(&[GOOD, block])),
        ID,
        WARN,
        "Disable-NetFirewallRule -Name '{1}'",
    );
    // One that other programs need stays as it is.
    for block in [
        "Action=Block|Protocol=6",
        "Action=Block|Protocol=6|LPort2_10=40000-50000",
        "Action=Block|RA4=192.168.1.20",
    ] {
        let r = on(windows(&[GOOD, block]));
        says(&r, ID, WARN, "not for cq-bridge alone");
        assert!(!r.text().contains("Disable-NetFirewallRule"), "{block}");
    }
    // Where it does not matter it is right.
    let public = format!("{block}|Profile=Public");
    assert_eq!(one(&on(windows(&[GOOD, &public])), ID).status, OK);
    let mut w = windows(&[GOOD]);
    for p in &mut w.profiles {
        p.blocks_all = true;
    }
    says(&on(w), ID, WARN, "blocks all incoming connections");
}

#[test]
fn what_is_not_known_is_never_ok() {
    let unsure = format!("{GOOD}|LUAuth=O:LSD:(A;;CC;;;S-1-5-84-0-0-0-0-0)");
    for rules in [&[&*unsure][..], &[GOOD, &unsure]] {
        let r = on(windows(rules));
        says(&r, ID, WARN, "not certain");
        assert!(all(&r, ID).iter().all(|c| c.status == WARN), "{rules:?}");
    }
    says(
        &with(Found::Unknown("no right".to_owned())),
        ID,
        WARN,
        "could not read",
    );
    let mut policy = windows(&[GOOD]);
    policy.has_policy = true;
    let mut other = windows(&[GOOD]);
    other.others.push("Some Firewall".to_owned());
    let mut off = windows(&[GOOD]);
    off.profiles[1].is_on = false;
    let mut open = windows(&[GOOD]);
    open.profiles[0].lets_in = true;
    for (w, words) in [
        (policy, "were not read"),
        (other, "could not be read"),
        (off, "is off"),
        (open, "everything that no rule blocks"),
    ] {
        let r = on(w);
        says(&r, ID, WARN, words);
        assert!(all(&r, ID).iter().all(|c| c.status == WARN));
    }
}

/// The answers are those that Apple's tool is known to give. No Mac has
/// shown them to this test.
#[test]
fn the_firewall_of_macos_has_an_answer_for_each_state() {
    let mac = |state: &str, app: &str| {
        with(Found::Mac {
            state: state.to_owned(),
            app: app.to_owned(),
        })
    };
    let on = "Firewall is enabled. (State = 1)";
    let permitted = "Incoming connection to the application is permitted";
    says(&mac(on, permitted), ID, OK, "cannot limit that");
    says(
        &mac(on, "Incoming connection to the application is blocked"),
        ID,
        WARN,
        "--unblockapp",
    );
    says(
        &mac(on, "The application is not part of the firewall"),
        ID,
        WARN,
        "no entry",
    );
    says(&mac(on, "?"), ID, WARN, "could not read");
    says(&mac("?", permitted), ID, WARN, "could not read");
    says(
        &mac("Firewall is disabled. (State = 0)", permitted),
        ID,
        WARN,
        "is off",
    );
    says(
        &mac("(State = 2)", permitted),
        ID,
        WARN,
        "blocks all incoming",
    );
}

#[test]
fn without_another_computer_there_is_nothing_to_let_in() {
    let t = Setup::new();
    let text = t.pc();
    let own = &text[..text.find("[computers.").unwrap()];
    t.write_edited(own);
    says(&run_with(&t, &facts(&t)), ID, WARN, "nothing is in force");
    crate::fixtures::accept(&t, own);
    t.update().unwrap();
    says(
        &run_with(&t, &facts(&t)),
        ID,
        WARN,
        "no other computer is in force",
    );
    let t = Setup::new();
    t.write_edited(&edit(own, "192.168.1.10", "127.0.0.1"));
    says(&run_with(&t, &facts(&t)), ID, OK, "this computer only");
}

/// What this computer really has, without a look at what that is.
#[test]
fn the_real_firewall_can_be_read_without_rights() {
    let found = Found::read(std::env::current_exe().ok().as_deref());
    if cfg!(windows) {
        let Found::Windows(w) = found else {
            panic!("the rules cannot be read");
        };
        assert_eq!(w.profiles.len(), 3);
        assert!(!w.rules.is_empty());
        // A computer without a network has none.
        let kinds = ["Domain", "Private", "Public"];
        assert!(w.connected.iter().all(|k| kinds.contains(k)));
    }
}
