//! Change the text of `bridge.toml`, and keep its comments, blank lines and
//! order (`docs/BRIDGE.md`, section 12.2).
//!
//! It only makes the text. The caller reads the result like any other
//! `bridge.toml` and compares it with what it wants, so a form that this
//! module does not know gives a refusal and never a wrong file.

use toml_edit::{
    Array, ArrayOfTables, DocumentMut, InlineTable, Item, RawString, Table, TableLike, Value,
};

use crate::rules::{Computer, DEFAULT_PORT, Limits, Rules, command_name};

/// The text that says `after`, made from the `text` that says `before`. What
/// is the same in both is not touched. With `unset`, a setting that gets its
/// default is taken out, else it is written.
///
/// A comment directly above something that is removed goes with it. One with a
/// blank line below it stays.
pub fn apply(text: &str, before: &Rules, after: &Rules, unset: bool) -> Option<String> {
    const MARK: char = '\u{feff}';
    let plain = text.trim_start_matches(MARK).replace("\r\n", "\n");
    let mut doc: DocumentMut = plain.parse().ok()?;
    // Not in a new value either, or that one is cut out too.
    let values = format!("{after:?}");
    let marker = (0..)
        .map(|n| format!("removed-by-cq-bridge-{n}"))
        .find(|m| !text.contains(m) && !values.contains(m))?;
    let edit = Edit { marker, unset };
    edit.rules(doc.as_table_mut(), before, after)?;
    let mut out = edit.cut(&doc.to_string());
    if text.contains("\r\n") {
        out = out.replace('\n', "\r\n");
    }
    if text.starts_with(MARK) {
        out.insert(0, MARK);
    }
    Some(out)
}

/// Every method gives `None` for a form that it does not know.
struct Edit {
    /// Stands in the place of what is removed until the text is made. The
    /// crate has no other way to keep the comments above it, because they
    /// belong to the next table then.
    marker: String,
    unset: bool,
}

impl Edit {
    fn rules(&self, root: &mut Table, before: &Rules, after: &Rules) -> Option<()> {
        if before.name != after.name {
            put(root, "name", after.name.as_str().into())?;
        }
        if before.queue_root.path != after.queue_root.path {
            put(root, "queue_root", after.queue_root.path.to_str()?.into())?;
        }
        let listen = root.get_mut("listen")?;
        sync(
            listen.as_table_like_mut()?,
            "addresses",
            &before.listen.addresses,
            &after.listen.addresses,
        )?;
        let (old, new) = (before.listen.port, after.listen.port);
        self.number(listen, "port", old, new, DEFAULT_PORT)?;
        self.computers(root, before, after)?;
        self.sessions(root, before, after)?;

        let mut kept: Vec<bool> = Vec::new();
        for (at, rule) in before.allow.iter().enumerate() {
            let same = |r: &&crate::rules::Allow| r.from == rule.from && r.to == rule.to;
            let now = after.allow.iter().find(same);
            kept.push(now.is_some());
            if let Some(now) = now
                && now.types != rule.types
            {
                let entry = entry(root.get_mut("allow")?, at)?;
                let words = |r: &crate::rules::Allow| -> Vec<&str> {
                    r.types.iter().map(|t| t.as_str()).collect()
                };
                sync(entry, "types", &words(rule), &words(now))?;
            }
        }
        let new = after.allow.iter().filter(|rule| {
            let mut old = before.allow.iter();
            !old.any(|r| r.from == rule.from && r.to == rule.to)
        });
        let new = new.map(|rule| {
            vec![
                ("from", rule.from.as_str().into()),
                ("to", rule.to.as_str().into()),
                ("types", strings(rule.types.iter().map(|t| t.as_str()))),
            ]
        });
        self.entries(root, "allow", &kept, new.collect())?;

        let same = |a: &crate::rules::Control, b: &crate::rules::Control| {
            a.from == b.from && a.command == b.command && a.target == b.target
        };
        let kept = before.control.iter();
        let kept: Vec<bool> = kept
            .map(|rule| after.control.iter().any(|r| same(r, rule)))
            .collect();
        let new = after.control.iter();
        let new = new.filter(|rule| !before.control.iter().any(|r| same(r, rule)));
        let new = new.map(|rule| {
            vec![
                ("from", rule.from.as_str().into()),
                ("command", command_name(rule.command).into()),
                ("target", rule.target.as_str().into()),
            ]
        });
        self.entries(root, "control", &kept, new.collect())?;

        for (session, note) in &after.scopes {
            if before.scopes.get(session) != Some(note) {
                let scopes = child(root, "scopes").as_table_like_mut()?;
                put(scopes, session, note.as_str().into())?;
            }
        }
        Some(())
    }

    fn computers(&self, root: &mut Table, before: &Rules, after: &Rules) -> Option<()> {
        for (name, old) in &before.computers {
            let all = root.get_mut("computers")?;
            let Some(new) = after.computers.get(name) else {
                self.remove(all, name.as_str())?;
                continue;
            };
            let item = all.as_table_like_mut()?.get_mut(name.as_str())?;
            self.computer(item, old, new)?;
        }
        for (name, c) in &after.computers {
            if before.computers.contains_key(name) {
                continue;
            }
            let mut fields = vec![("addresses", texts(&c.addresses))];
            if !c.allow_from.is_empty() {
                fields.push(("allow_from", texts(&c.allow_from)));
            }
            if c.port != DEFAULT_PORT {
                fields.push(("port", i64::from(c.port).into()));
            }
            fields.push(("fingerprints", texts(&c.fingerprints)));
            insert(child(root, "computers"), name.as_str(), fields)?;
        }
        Some(())
    }

    fn computer(&self, item: &mut Item, old: &Computer, new: &Computer) -> Option<()> {
        let table = item.as_table_like_mut()?;
        sync(table, "addresses", &old.addresses, &new.addresses)?;
        sync(table, "fingerprints", &old.fingerprints, &new.fingerprints)?;
        if old.allow_from != new.allow_from && new.allow_from.is_empty() && self.unset {
            self.remove(item, "allow_from")?;
        } else {
            sync(table, "allow_from", &old.allow_from, &new.allow_from)?;
        }
        self.number(item, "port", old.port, new.port, DEFAULT_PORT)?;
        if old.limits == new.limits {
            return Some(());
        }
        let table = item.as_table_like_mut()?;
        if !table.contains_key("limits") {
            table.insert("limits", Item::Value(InlineTable::new().into()));
        }
        let limits = table.get_mut("limits")?;
        let default = Limits::default();
        let (o, n, d) = (old.limits, new.limits, default);
        self.number(
            limits,
            "expire_hours",
            o.expire_hours,
            n.expire_hours,
            d.expire_hours,
        )?;
        self.number(
            limits,
            "max_waiting",
            o.max_waiting,
            n.max_waiting,
            d.max_waiting,
        )?;
        self.number(
            limits,
            "messages_per_hour",
            o.messages_per_hour,
            n.messages_per_hour,
            d.messages_per_hour,
        )?;
        // The last limit was unset. A table of its own stays, with its
        // comments.
        let limits = limits.as_inline_table();
        if limits.is_some_and(InlineTable::is_empty) {
            table.remove("limits");
        }
        Some(())
    }

    fn sessions(&self, root: &mut Table, before: &Rules, after: &Rules) -> Option<()> {
        for alias in before.sessions.keys() {
            if !after.sessions.contains_key(alias) {
                self.remove(root.get_mut("sessions")?, alias)?;
            }
        }
        for (alias, s) in &after.sessions {
            if !before.sessions.contains_key(alias) {
                let fields = vec![
                    ("computer", s.computer.as_str().into()),
                    ("remote_name", s.remote_name.as_str().into()),
                ];
                insert(child(root, "sessions"), alias, fields)?;
            }
        }
        Some(())
    }

    fn number(&self, table: &mut Item, key: &str, old: u16, new: u16, default: u16) -> Option<()> {
        if old == new {
            Some(())
        } else if self.unset && new == default {
            self.remove(table, key)
        } else {
            put(table.as_table_like_mut()?, key, i64::from(new).into())
        }
    }

    /// Of a list of tables: take out those that are not `kept`, and add `new`
    /// ones after the last.
    fn entries(
        &self,
        root: &mut Table,
        key: &str,
        kept: &[bool],
        new: Vec<Vec<(&str, Value)>>,
    ) -> Option<()> {
        if kept.iter().all(|k| *k) && new.is_empty() {
            return Some(());
        }
        let empty = || Item::ArrayOfTables(ArrayOfTables::new());
        match root.entry(key).or_insert_with(empty) {
            Item::ArrayOfTables(all) => {
                if all.len() != kept.len() {
                    return None;
                }
                for (at, kept) in kept.iter().enumerate() {
                    if !kept {
                        let old = all.get_mut(at)?;
                        *old = self.marked(old);
                    }
                }
                new.into_iter().for_each(|fields| all.push(table(fields)));
            }
            Item::Value(Value::Array(all)) => {
                if all.len() != kept.len() {
                    return None;
                }
                for at in (0..kept.len()).rev().filter(|at| !kept[*at]) {
                    remove_element(all, at)?;
                }
                for fields in new {
                    push_element(all, Value::InlineTable(inline(fields)))?;
                }
            }
            _ => return None,
        }
        Some(())
    }

    fn remove(&self, parent: &mut Item, key: &str) -> Option<()> {
        let parent = match parent {
            Item::Table(t) => t,
            Item::Value(Value::InlineTable(t)) => {
                return t.remove(key).map(|_| ());
            }
            _ => return None,
        };
        match parent.get_mut(key)? {
            Item::Table(old) if old.is_dotted() || old.is_implicit() => {
                parent.remove(key);
            }
            Item::Table(old) => *old = self.marked(old),
            Item::Value(old) => {
                *old = self.marker.as_str().into();
                let mut key = parent.key_mut(key)?;
                let decor = key.leaf_decor_mut();
                let kept = comments_above(decor.prefix());
                decor.set_prefix(kept);
            }
            _ => return None,
        }
        Some(())
    }

    /// An empty table in the place of `old`, with the comments that stay.
    fn marked(&self, old: &Table) -> Table {
        fn kept(table: &Table) -> String {
            let inner = table.iter().filter_map(|(_, item)| item.as_table());
            comments_above(table.decor().prefix()) + &inner.map(kept).collect::<String>()
        }
        let mut new = table(vec![(self.marker.as_str(), 0.into())]);
        new.set_position(old.position());
        new.decor_mut().set_prefix(kept(old));
        new
    }

    /// `text` without the lines of the marker. A removed table has its header
    /// in the line before.
    fn cut(&self, text: &str) -> String {
        let blank = |line: Option<&&str>| line.is_none_or(|l| l.trim().is_empty());
        let mut out: Vec<&str> = Vec::new();
        let mut removed = false;
        for line in text.split_inclusive('\n') {
            if line.contains(&self.marker) {
                if line.starts_with(&self.marker) {
                    out.pop();
                }
                removed = true;
                continue;
            }
            // The blank lines above and below it have met.
            if !(removed && blank(Some(&line)) && blank(out.last())) {
                out.push(line);
            }
            removed = false;
        }
        while removed && !out.is_empty() && blank(out.last()) {
            out.pop();
        }
        out.concat()
    }
}

/// The table `key` of the file. A new one has no header until it has values.
fn child<'t>(root: &'t mut Table, key: &str) -> &'t mut Item {
    root.entry(key).or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    })
}

fn put(table: &mut dyn TableLike, key: &str, new: Value) -> Option<()> {
    match table.get_mut(key) {
        Some(Item::Value(old)) => {
            let decor = old.decor().clone();
            *old = new;
            *old.decor_mut() = decor;
        }
        Some(_) => return None,
        None => {
            table.insert(key, Item::Value(new));
        }
    }
    Some(())
}

/// Add a table to those in `parent`, in the form that `parent` has.
fn insert(parent: &mut Item, key: &str, fields: Vec<(&str, Value)>) -> Option<()> {
    match parent {
        Item::Table(all) => {
            all.insert(key, Item::Table(table(fields)));
        }
        Item::Value(Value::InlineTable(all)) => {
            all.insert(key, inline(fields).into());
        }
        _ => return None,
    }
    Some(())
}

fn table(fields: Vec<(&str, Value)>) -> Table {
    let mut out = Table::new();
    for (key, value) in fields {
        out.insert(key, Item::Value(value));
    }
    out
}

fn inline(fields: Vec<(&str, Value)>) -> InlineTable {
    fields.into_iter().collect()
}

fn strings<'t>(all: impl Iterator<Item = &'t str>) -> Value {
    all.collect::<Array>().into()
}

fn texts(all: &[impl ToString]) -> Value {
    let all: Vec<String> = all.iter().map(ToString::to_string).collect();
    strings(all.iter().map(String::as_str))
}

/// One table of a list of tables, in both forms that TOML has for it.
fn entry(list: &mut Item, at: usize) -> Option<&mut dyn TableLike> {
    match list {
        Item::ArrayOfTables(all) => Some(all.get_mut(at)?),
        Item::Value(Value::Array(all)) => match all.get_mut(at)? {
            Value::InlineTable(t) => Some(t),
            _ => None,
        },
        _ => None,
    }
}

/// Take out of the list `key` what `after` does not have, and add what is
/// new. The list in the file has the order of `before`, but may write a value
/// in another way.
fn sync<T: PartialEq + ToString>(
    table: &mut dyn TableLike,
    key: &str,
    before: &[T],
    after: &[T],
) -> Option<()> {
    if before == after {
        return Some(());
    }
    if !table.contains_key(key) {
        return put(table, key, texts(after));
    }
    let list = table.get_mut(key)?.as_array_mut()?;
    if list.len() != before.len() {
        return None;
    }
    for at in (0..before.len()).rev() {
        if !after.contains(&before[at]) {
            remove_element(list, at)?;
        }
    }
    for new in after.iter().filter(|new| !before.contains(new)) {
        push_element(list, new.to_string().into())?;
    }
    Some(())
}

/// Where a comment behind a value ends and the next line starts.
fn first_line(space: &str) -> (&str, &str) {
    space.split_at(space.find('\n').unwrap_or(space.len()))
}

fn raw(space: Option<&RawString>) -> String {
    space.and_then(RawString::as_str).unwrap_or("").to_owned()
}

/// Take out one value with the comment above it and the one behind it. A
/// comment behind a value comes after the comma, so it is in the space before
/// the next value.
fn remove_element(list: &mut Array, at: usize) -> Option<()> {
    let above = raw(list.get(at)?.decor().prefix());
    let last = at + 1 == list.len();
    let below = match list.get(at + 1) {
        Some(next) => raw(next.decor().prefix()),
        None => raw(Some(list.trailing())),
    };
    let space = if below.contains('\n') {
        first_line(&above).0.to_owned() + first_line(&below).1
    } else if !last {
        above
    } else if above.contains('#') {
        first_line(&above).0.to_owned() + "\n"
    } else {
        below
    };
    list.remove(at);
    match list.get_mut(at) {
        Some(next) => next.decor_mut().set_prefix(space),
        None => list.set_trailing(space),
    }
    if list.is_empty() {
        list.set_trailing_comma(false);
    }
    Some(())
}

/// Add a value, on a line of its own when the last one is.
fn push_element(list: &mut Array, new: Value) -> Option<()> {
    let mut below = raw(Some(list.trailing()));
    let mut space = String::new();
    if let Some(at) = list.len().checked_sub(1) {
        let last = list.get_mut(at)?.decor_mut();
        below = raw(last.suffix()) + &below;
        last.set_suffix("");
        let above = raw(last.prefix());
        " ".clone_into(&mut space);
        if let Some(line) = above.rfind('\n') {
            let (behind, rest) = first_line(&below);
            space = behind.to_owned() + &above[line..];
            below = rest.to_owned();
        }
    }
    list.push_formatted(new.decorated(space, ""));
    list.set_trailing(below);
    Some(())
}

/// The part of the space above something that stays when it is removed:
/// comments with a blank line below them.
fn comments_above(space: Option<&RawString>) -> String {
    let space = raw(space);
    let mut kept = 0;
    let mut end = 0;
    for line in space.split_inclusive('\n') {
        end += line.len();
        if line.trim().is_empty() && line.ends_with('\n') {
            kept = end;
        }
    }
    let kept = &space[..kept];
    if kept.contains('#') {
        kept.to_owned()
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{File, computer_name, parse};
    use crate::values::{Address, Fingerprint, Subnet};
    use cq::message::MsgType;

    /// What `change` makes of `text`. It is read again, so each test also
    /// shows that the new text says what the change wants.
    fn edited(text: &str, unset: bool, change: impl FnOnce(&mut Rules)) -> String {
        let before = parse(text.as_bytes(), File::Edited).unwrap();
        let mut after = before.clone();
        change(&mut after);
        let new = apply(text, &before, &after, unset).expect("a known form");
        let read = parse(new.as_bytes(), File::Edited)
            .unwrap_or_else(|p| panic!("{}: {new}", p[0]))
            .without_lines();
        assert_eq!(read, after.without_lines(), "{new}");
        new
    }

    const HEAD: &str = "\
# Mine.
format = 1
name = \"windows\" # short
queue_root = 'C:/queue'

[listen]
addresses = [\"192.168.1.20\"]
";

    fn print(c: char) -> String {
        format!("SHA256:{}", vec![c.to_string().repeat(4); 16].join("-"))
    }

    fn sample() -> String {
        let root = if cfg!(windows) { "C:/queue" } else { "/queue" };
        let head = HEAD.replace("C:/queue", root);
        format!(
            "{head}
# --- Computers ---

# The laptop.
[computers.mac]
addresses = [
    \"192.168.1.31\", # home
    # only at work
    \"10.0.0.5\", # work
]
fingerprints = [\"{}\"]

# Not much.
[computers.mac.limits]
max_waiting = 50 # enough

# --- Sessions ---

[sessions.mac-admin]
computer = \"mac\"
remote_name = \"admin\"

# Builds.
[sessions.mac-build]
computer = \"mac\"
remote_name = \"build\"

# --- Rules ---

[[allow]] # the first
from = \"mac-admin\"
to = \"queue-admin\"
types = [\"task\", \"result\"]

[[allow]]
from = \"queue-admin\"
to = \"mac-build\"
types = [\"task\"]

[[control]]
from = \"queue-admin\"
command = \"stop\"
target = \"mac-admin\"

[scopes]
queue-admin = \"reviews\"
# The end.
",
            print('a')
        )
    }

    fn address(s: &str) -> Address {
        Address::parse(s, cfg!(windows)).unwrap()
    }

    fn mac(rules: &mut Rules) -> &mut Computer {
        rules.computers.values_mut().next().unwrap()
    }

    fn replaced(old: &str, new: &str) -> String {
        let text = sample();
        assert_eq!(text.matches(old).count(), 1, "{old}");
        text.replace(old, new)
    }

    #[test]
    fn nothing_to_change_gives_the_same_text() {
        let odd = "\u{feff}".to_owned() + &sample().replace('\n', "\r\n");
        for text in [sample(), odd] {
            assert_eq!(edited(&text, false, |_| ()), text);
        }
    }

    #[test]
    fn a_setting_keeps_its_comment() {
        let new = edited(&sample(), false, |r| r.name = computer_name("pc").unwrap());
        assert_eq!(new, replaced("\"windows\" # short", "\"pc\" # short"));

        let new = edited(&sample(), false, |r| mac(r).limits.max_waiting = 60);
        assert_eq!(new, replaced("50 # enough", "60 # enough"));
        // The default is a value like any other, unless it is unset.
        let new = edited(&sample(), false, |r| mac(r).limits.max_waiting = 200);
        assert_eq!(new, replaced("50 # enough", "200 # enough"));
        let new = edited(&sample(), true, |r| mac(r).limits.max_waiting = 200);
        assert_eq!(new, replaced("max_waiting = 50 # enough\n", ""));
    }

    #[test]
    fn a_missing_setting_is_added_to_its_table() {
        let new = edited(&sample(), false, |r| r.listen.port = 5000);
        let listen = "addresses = [\"192.168.1.20\"]\n";
        assert_eq!(new, replaced(listen, &format!("{listen}port = 5000\n")));
        assert_eq!(
            edited(&new, true, |r| r.listen.port = DEFAULT_PORT),
            sample()
        );

        let prints = format!("fingerprints = [\"{}\"]\n", print('a'));
        let without = replaced(
            "# Not much.\n[computers.mac.limits]\nmax_waiting = 50 # enough\n\n",
            "",
        );
        let new = edited(&without, false, |r| mac(r).limits.expire_hours = 2);
        let limits = format!("{prints}limits = {{ expire_hours = 2 }}\n");
        assert_eq!(new, without.replace(&prints, &limits));
        let new = edited(&new, true, |r| mac(r).limits = Limits::default());
        assert_eq!(new, without);

        let net = Subnet::parse("192.168.1.0/24").unwrap();
        let new = edited(&sample(), false, |r| mac(r).allow_from = vec![net]);
        let nets = format!("{prints}allow_from = [\"192.168.1.0/24\"]\n");
        assert_eq!(new, replaced(&prints, &nets));
        let new = edited(&new, true, |r| mac(r).allow_from.clear());
        assert_eq!(new, sample());
    }

    #[test]
    fn a_list_keeps_the_comments_of_the_other_values() {
        let new = edited(&sample(), false, |r| {
            mac(r).addresses.pop();
        });
        assert_eq!(
            new,
            replaced("    # only at work\n    \"10.0.0.5\", # work\n", "")
        );
        let new = edited(&sample(), false, |r| {
            mac(r).addresses.remove(0);
        });
        assert_eq!(new, replaced("    \"192.168.1.31\", # home\n", ""));
        let new = edited(&sample(), false, |r| {
            mac(r).addresses.push(address("10.0.0.6"));
        });
        assert_eq!(
            new,
            replaced("# work\n", "# work\n    \"10.0.0.6\",\n"),
            "{new}"
        );
    }

    #[test]
    fn a_list_without_a_last_comma_stays_valid() {
        let text = replaced("\"10.0.0.5\", # work", "\"10.0.0.5\" # work");
        let new = edited(&text, false, |r| {
            mac(r).addresses.push(address("10.0.0.6"));
        });
        assert!(
            new.contains("\"10.0.0.5\", # work\n    \"10.0.0.6\"\n]"),
            "{new}"
        );
        let new = edited(&text, false, |r| {
            mac(r).addresses.pop();
        });
        assert!(new.contains("\"192.168.1.31\" # home\n]"), "{new}");
    }

    #[test]
    fn a_list_on_one_line_stays_on_it() {
        let add = |r: &mut Rules| r.allow[1].types.push(MsgType::Result);
        let new = edited(&sample(), false, add);
        assert_eq!(new, replaced("[\"task\"]", "[\"task\", \"result\"]"));
        let new = edited(&new, false, |r| {
            r.allow[1].types.pop();
        });
        assert_eq!(new, sample());
        let new = edited(&sample(), false, |r| {
            r.allow[0].types.remove(0);
        });
        assert_eq!(new, replaced("[\"task\", \"result\"]", "[\"result\"]"));
    }

    #[test]
    fn a_removed_table_takes_only_its_own_comment_with_it() {
        let new = edited(&sample(), false, |r| {
            r.sessions.remove("mac-build");
            r.allow.pop();
        });
        let text = replaced(
            "# Builds.\n[sessions.mac-build]\ncomputer = \"mac\"\nremote_name = \"build\"\n\n",
            "",
        );
        let rule = "[[allow]]\nfrom = \"queue-admin\"\nto = \"mac-build\"\ntypes = [\"task\"]\n\n";
        assert_eq!(new, text.replace(rule, ""));

        // The computer with its table of limits, and everything that names it.
        let new = edited(&sample(), false, |r| {
            r.computers.clear();
            r.sessions.clear();
            r.allow.clear();
            r.control.clear();
        });
        let head = sample();
        let (head, _) = head.split_once("# The laptop.").unwrap();
        assert_eq!(
            new,
            format!(
                "{head}# --- Sessions ---\n\n# --- Rules ---\n\n[scopes]\nqueue-admin = \"reviews\"\n# The end.\n"
            )
        );
    }

    #[test]
    fn a_new_table_comes_after_the_last_of_its_kind() {
        let add = |r: &mut Rules| {
            let mut pi = mac(r).clone();
            pi.fingerprints = vec![Fingerprint::parse(&print('b')).unwrap()];
            pi.limits = Limits::default();
            pi.port = 5000;
            pi.addresses.pop();
            r.computers.insert(computer_name("pi").unwrap(), pi);
            let mut session = r.sessions["mac-admin"].clone();
            session.computer = computer_name("pi").unwrap();
            r.sessions.insert("pi-admin".to_owned(), session);
            let mut rule = r.allow[1].clone();
            rule.to = "pi-admin".to_owned();
            r.allow.push(rule);
            let mut rule = r.control[0].clone();
            rule.target = "pi-admin".to_owned();
            r.control.push(rule);
            r.scopes.insert("other".to_owned(), "say \"x\"".to_owned());
            let mut rule = r.allow[0].clone();
            rule.to = "other".to_owned();
            r.allow.push(rule);
        };
        let new = edited(&sample(), false, add);
        let at = |what: &str| {
            new.find(what)
                .unwrap_or_else(|| panic!("no {what} in {new}"))
        };
        assert!(at("# enough\n\n[computers.pi]\n") < at("# --- Sessions"));
        assert!(at("remote_name = \"build\"\n\n[sessions.pi-admin]\n") < at("# --- Rules"));
        assert!(at("to = \"pi-admin\"\ntypes = [\"task\"]\n") < at("[[control]]"));
        assert!(at("target = \"pi-admin\"\n") < at("[scopes]"));
        assert!(new.ends_with("\n# The end.\n"), "{new}");
        // All of it taken out again.
        let old = parse(sample().as_bytes(), File::Edited).unwrap();
        let back = edited(&new, false, |r| {
            r.computers.pop_last();
            r.sessions.remove("pi-admin");
            r.allow.truncate(2);
            r.control.truncate(1);
        });
        assert!(back.contains("other = "), "{back}");
        assert_eq!(
            parse(back.as_bytes(), File::Edited).unwrap().allow.len(),
            old.allow.len()
        );
    }

    #[test]
    fn a_file_without_any_gets_its_first() {
        let text = sample();
        let text = text.split("\n# --- Computers").next().unwrap();
        let full = parse(sample().as_bytes(), File::Edited).unwrap();
        let new = edited(text, false, |r| {
            r.computers = full.computers.clone();
            mac(r).limits = Limits::default();
            r.sessions = full.sessions.clone();
            r.allow = full.allow.clone();
            r.control = full.control.clone();
            r.scopes = full.scopes.clone();
        });
        assert!(new.starts_with(&format!("{text}\n[computers.mac]\n")));
        assert!(!new.contains("[computers]\n"), "{new}");
    }

    /// The same rules in the forms that a person may write too.
    #[test]
    fn inline_and_dotted_forms_work() {
        let head = sample();
        let head = head.split("\n# --- Computers").next().unwrap();
        let text = format!(
            "{}allow = [
  {{ from = \"mac-admin\", to = \"queue-admin\", types = [\"task\"] }}, # one
  {{ from = \"queue-admin\", to = \"mac-admin\", types = [\"task\"] }}, # two
]
control = [{{ from = \"queue-admin\", command = \"stop\", target = \"mac-admin\" }}]
sessions = {{ mac-admin = {{ computer = \"mac\", remote_name = \"admin\" }} }}
listen.addresses = [\"192.168.1.20\"]
listen.port = 5000
[computers]
# the laptop
mac.addresses = [\"192.168.1.31\"]
mac.fingerprints = [\"{}\"]
",
            head.split("\n[listen]").next().unwrap(),
            print('a')
        );
        let new = edited(&text, false, |r| {
            r.allow.remove(0);
            r.control.clear();
            r.listen.port = 6000;
        });
        assert!(
            new.contains("allow = [\n  { from = \"queue-admin\""),
            "{new}"
        );
        assert!(new.contains("control = []\n"), "{new}");
        let new = edited(&new, true, |r| {
            r.listen.port = DEFAULT_PORT;
            r.allow[0].types.push(MsgType::Info);
            let mut rule = r.allow[0].clone();
            rule.from = "other".to_owned();
            r.allow.push(rule);
            mac(r).limits.max_waiting = 7;
            let mut session = r.sessions["mac-admin"].clone();
            session.remote_name = "build".to_owned();
            r.sessions.insert("mac-build".to_owned(), session);
        });
        assert!(new.contains("}, # two\n  { from = \"other\""), "{new}");
        assert!(!new.contains("listen.port"), "{new}");
        let new = edited(&new, false, |r| {
            r.computers.clear();
            r.sessions.clear();
            r.allow.clear();
        });
        assert!(new.contains("[computers]\n"), "{new}");
    }

    #[test]
    fn the_line_ends_stay() {
        let text = sample().replace('\n', "\r\n");
        let new = edited(&text, false, |r| {
            r.allow.remove(0);
            r.listen.port = 5000;
        });
        assert_eq!(new.matches('\n').count(), new.matches("\r\n").count());
        let same = edited(&sample(), false, |r| {
            r.allow.remove(0);
            r.listen.port = 5000;
        });
        assert_eq!(new.replace("\r\n", "\n"), same);
    }
}
