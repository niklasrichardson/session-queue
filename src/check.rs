//! The results of a command that checks an install, and how they print.
//! `cq doctor` uses it; nothing here knows about the queue, so another
//! program of this project (the planned `cq-bridge`, issue #157) can give
//! its checks the same look, JSON and rule for failure.

use serde::Serialize;

use crate::message::line_text;

/// The longest detail or fix kept, in characters.
const TEXT_MAX: usize = 600;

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
        let clean = |s: &str| line_text(s, TEXT_MAX);
        self.checks.push(Check {
            id,
            group: self.group,
            subject: subject.map(clean),
            status,
            detail: clean(detail),
            fix: fix.map(clean),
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
    /// then a summary line.
    pub fn text(&self) -> String {
        let mut out = format!("{} {}\n", self.program, self.version);
        let mut group = "";
        for c in &self.checks {
            if c.group != group {
                group = c.group;
                out.push_str(&format!("\n{group}\n"));
            }
            let subject = c
                .subject
                .as_ref()
                .map_or_else(String::new, |s| format!("{s}: "));
            out.push_str(&format!(
                "  {:<4}  {subject}{}\n",
                c.status.as_str(),
                c.detail
            ));
            if let Some(fix) = &c.fix {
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
        #[derive(Serialize)]
        struct Out<'a> {
            program: &'a str,
            version: &'a str,
            summary: Summary,
            checks: &'a [Check],
        }
        let out = Out {
            program: self.program,
            version: self.version,
            summary: self.summary(),
            checks: &self.checks,
        };
        serde_json::to_string_pretty(&out).expect("a report always serialises") + "\n"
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

    #[test]
    fn only_a_fail_fails() {
        let mut r = Report::new("demo", "1");
        r.warn("a", None, "d", "f");
        assert!(!r.failed());
        r.fail("b", None, "d", "f");
        assert!(r.failed());
    }
}
