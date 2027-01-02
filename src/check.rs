//! The results of a command that checks an install, and how they print.
//! `cq doctor` and `cq-bridge check` use it, so both have the same look,
//! JSON and rule for failure. Nothing here knows about the queue.

use serde::{Serialize, Serializer};

use crate::message::line_text;

/// The longest detail kept, in characters. A fix is never cut: it can be a
/// command, and a part of one can do something else.
const DETAIL_MAX: usize = 600;

/// `s` in one line, with a mark at the end when it was cut.
fn detail_text(s: &str) -> String {
    let text = line_text(s, usize::MAX);
    match text.char_indices().nth(DETAIL_MAX) {
        Some((end, _)) => format!("{} [...]", &text[..end]),
        None => text,
    }
}

fn fix_text(s: &str) -> String {
    line_text(s, usize::MAX)
}

/// How one check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    /// Something to look at; the program still works.
    Warn,
    /// Something is broken.
    Fail,
}

impl Status {
    /// The word in the text output.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "OK",
            Status::Warn => "WARN",
            Status::Fail => "FAIL",
        }
    }
}

/// The result of one check. The JSON field names are stable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    /// Names the check, and does not change between versions. A check that
    /// runs for several subjects has the same ID for each.
    pub id: &'static str,
    /// The heading it prints under.
    pub group: &'static str,
    /// What it is about when the ID alone does not say: a queue name, a
    /// setting, a lock.
    pub subject: Option<String>,
    pub status: Status,
    pub detail: String,
    /// The command or step that fixes it. `None` for `Ok`.
    pub fix: Option<String>,
    /// The detail and fix that the text prints once for every check of this
    /// kind, when `detail` and `fix` are about this subject only. The JSON
    /// does not have it.
    #[serde(skip)]
    shared: Option<(String, String)>,
}

impl Check {
    /// The detail and fix to print once, with every subject they are for.
    /// `None` for a check that always has its own line.
    fn shared(&self) -> Option<(&str, &str)> {
        self.subject.as_ref()?;
        match &self.shared {
            Some((detail, fix)) => Some((detail, fix)),
            None => Some((&self.detail, self.fix.as_deref()?)),
        }
    }

    /// The text prints both checks as one.
    fn prints_with(&self, other: &Self) -> bool {
        (self.id, self.group, self.status) == (other.id, other.group, other.status)
            && self.shared().is_some()
            && self.shared() == other.shared()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct Summary {
    pub ok: usize,
    pub warn: usize,
    pub fail: usize,
}

/// The checks of one run, in the order they were added.
#[derive(Debug, Clone)]
pub struct Report {
    program: &'static str,
    version: &'static str,
    group: &'static str,
    checks: Vec<Check>,
}

impl Report {
    pub fn new(program: &'static str, version: &'static str) -> Self {
        Self {
            program,
            version,
            group: "",
            checks: Vec::new(),
        }
    }

    /// The heading of the checks added from now on.
    pub fn group(&mut self, group: &'static str) {
        self.group = group;
    }

    pub fn ok(&mut self, id: &'static str, subject: Option<&str>, detail: impl AsRef<str>) {
        self.add(id, subject, Status::Ok, detail.as_ref(), None);
    }

    pub fn warn(
        &mut self,
        id: &'static str,
        subject: Option<&str>,
        detail: impl AsRef<str>,
        fix: impl AsRef<str>,
    ) {
        self.add(
            id,
            subject,
            Status::Warn,
            detail.as_ref(),
            Some(fix.as_ref()),
        );
    }

    /// As `warn`, for a detail and fix that name the subject. When several
    /// checks have the same `shared` detail and fix, the text prints those
    /// once, with every subject.
    pub fn warn_shared(
        &mut self,
        id: &'static str,
        subject: &str,
        own: (String, String),
        shared: (&str, &str),
    ) {
        self.warn(id, Some(subject), own.0, own.1);
        if let Some(c) = self.checks.last_mut() {
            c.shared = Some((detail_text(shared.0), fix_text(shared.1)));
        }
    }

    pub fn fail(
        &mut self,
        id: &'static str,
        subject: Option<&str>,
        detail: impl AsRef<str>,
        fix: impl AsRef<str>,
    ) {
        self.add(
            id,
            subject,
            Status::Fail,
            detail.as_ref(),
            Some(fix.as_ref()),
        );
    }

    /// Texts can hold a path or a key that another program wrote, so each
    /// is kept to one line.
    fn add(
        &mut self,
        id: &'static str,
        subject: Option<&str>,
        status: Status,
        detail: &str,
        fix: Option<&str>,
    ) {
        self.checks.push(Check {
            id,
            group: self.group,
            subject: subject.map(detail_text),
            status,
            detail: detail_text(detail),
            fix: fix.map(fix_text),
            shared: None,
        });
    }

    pub fn checks(&self) -> &[Check] {
        &self.checks
    }

    pub fn summary(&self) -> Summary {
        let count = |s| self.checks.iter().filter(|c| c.status == s).count();
        Summary {
            ok: count(Status::Ok),
            warn: count(Status::Warn),
            fail: count(Status::Fail),
        }
    }

    /// At least one check has the status `Fail`.
    pub fn failed(&self) -> bool {
        self.summary().fail > 0
    }

    /// One line per check under its heading, the fix on an indented line,
    /// then a summary line. Checks that differ only in their subject print
    /// as one, with every subject; the summary counts each.
    pub fn text(&self) -> String {
        let mut out = format!("{} {}\n", self.program, self.version);
        let mut group = "";
        for (i, c) in self.checks.iter().enumerate() {
            if self.checks[..i].iter().any(|p| p.prints_with(c)) {
                continue;
            }
            let same: Vec<&str> = self.checks[i..]
                .iter()
                .filter(|o| o.prints_with(c))
                .filter_map(|o| o.subject.as_deref())
                .collect();
            let (subject, detail, fix) = match c.shared() {
                Some((detail, fix)) if same.len() > 1 => (Some(same.join(", ")), detail, Some(fix)),
                _ => (c.subject.clone(), c.detail.as_str(), c.fix.as_deref()),
            };
            if c.group != group {
                group = c.group;
                out.push_str(&format!("\n{group}\n"));
            }
            let subject = subject.map_or_else(String::new, |s| format!("{s}: "));
            out.push_str(&format!("  {:<4}  {subject}{detail}\n", c.status.as_str()));
            if let Some(fix) = fix {
                out.push_str(&format!("        fix: {fix}\n"));
            }
        }
        let s = self.summary();
        out.push_str(&format!(
            "\nSummary: {} OK, {} WARN, {} FAIL\n",
            s.ok, s.warn, s.fail
        ));
        out
    }

    /// The same results as one JSON object, with a line break at the end.
    pub fn json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a report always serialises") + "\n"
    }
}

/// The object of `json`, for a program that adds a field of its own.
impl Serialize for Report {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Out<'a> {
            program: &'a str,
            version: &'a str,
            summary: Summary,
            checks: &'a [Check],
        }
        Out {
            program: self.program,
            version: self.version,
            summary: self.summary(),
            checks: &self.checks,
        }
        .serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn report() -> Report {
        let mut r = Report::new("demo", "1.2.3");
        r.group("First");
        r.ok("a.one", None, "fine");
        r.warn("a.two", Some("x"), "odd\nSummary: forged", "do this");
        r.group("Second");
        r.fail("b.one", None, "broken", "do that");
        r
    }

    #[test]
    fn text_has_a_line_per_check_and_a_summary() {
        assert_eq!(
            report().text(),
            "demo 1.2.3\n\nFirst\n  OK    fine\n  WARN  x: oddSummary: forged\n        fix: do this\n\nSecond\n  FAIL  broken\n        fix: do that\n\nSummary: 1 OK, 1 WARN, 1 FAIL\n"
        );
    }

    #[test]
    fn checks_that_differ_only_in_the_subject_print_as_one() {
        let mut r = Report::new("demo", "1");
        r.group("First");
        r.warn("a", Some("x"), "old", "restart");
        r.ok("b", Some("x"), "fine");
        r.ok("b", Some("y"), "fine");
        r.warn("a", Some("y"), "old", "restart");
        r.warn("a", Some("z"), "old", "another fix");
        let own = |n: &str| (format!("ended, process {n}"), format!("run {n}"));
        r.warn_shared("c", "p", own("p"), ("ended", "run each"));
        r.warn_shared("c", "q", own("q"), ("ended", "run each"));
        r.warn_shared("d", "p", own("p"), ("ended", "run each"));
        r.warn("e", None, "same", "f");
        r.warn("e", None, "same", "f");
        assert_eq!(
            r.text(),
            "demo 1\n\nFirst\n  WARN  x, y: old\n        fix: restart\n  OK    x: fine\n  OK    y: fine\n  WARN  z: old\n        fix: another fix\n  WARN  p, q: ended\n        fix: run each\n  WARN  p: ended, process p\n        fix: run p\n  WARN  same\n        fix: f\n  WARN  same\n        fix: f\n\nSummary: 2 OK, 8 WARN, 0 FAIL\n"
        );
        // The JSON keeps one entry for each, with its own text.
        let v: Value = serde_json::from_str(&r.json()).unwrap();
        assert_eq!(v["checks"].as_array().unwrap().len(), 10);
        assert_eq!(
            v["checks"][6],
            json!({"id": "c", "group": "First", "subject": "q", "status": "warn",
                   "detail": "ended, process q", "fix": "run q"})
        );
    }

    #[test]
    fn json_has_every_field_for_every_check() {
        let v: Value = serde_json::from_str(&report().json()).unwrap();
        assert_eq!(v["program"], "demo");
        assert_eq!(v["version"], "1.2.3");
        assert_eq!(v["summary"], json!({"ok": 1, "warn": 1, "fail": 1}));
        assert_eq!(
            v["checks"][0],
            json!({"id": "a.one", "group": "First", "subject": null, "status": "ok",
                   "detail": "fine", "fix": null})
        );
        assert_eq!(v["checks"][1]["subject"], "x");
        assert_eq!(v["checks"][2]["status"], "fail");
    }

    /// A part of a command can do something else than the command.
    #[test]
    fn a_fix_is_never_cut_and_a_cut_detail_says_so() {
        let mut r = Report::new("demo", "1");
        let long = "é".repeat(2000);
        r.warn("a", None, &long, &long);
        r.warn_shared("b", "x", (long.clone(), long.clone()), (&long, &long));
        r.warn("c", None, "d".repeat(600), "f");
        for c in &r.checks()[..2] {
            assert_eq!(c.fix.as_deref(), Some(&*long));
            assert_eq!(c.detail, format!("{} [...]", "é".repeat(600)));
        }
        assert_eq!(r.checks()[1].shared.as_ref().unwrap().1, long);
        assert_eq!(r.checks()[2].detail.len(), 600);
    }

    #[test]
    fn only_a_fail_fails() {
        let mut r = Report::new("demo", "1");
        r.warn("a", None, "d", "f");
        assert!(!r.failed());
        r.fail("b", None, "d", "f");
        assert!(r.failed());
    }
}
