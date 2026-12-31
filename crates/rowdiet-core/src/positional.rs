//! Where SQL uses the columns of a table by position, so that another order would mix them up. The words tell it: most
//! of these statements are never parsed, and the body of a function is a text in quotes.
//!
//! A place counts for all tables with the name that it uses, in any schema and at any time. A migration tool can set
//! the schema, and the files do not always tell which of them runs first. A place too many costs a look, and a missing
//! one can mix up the data.

use crate::extract::{is, written_name};
use crate::split::{tokens, unquoted};
use std::collections::{BTreeMap, BTreeSet};

/// The uses in all migrations, by the last part of a name. The name of a function ends with `()`, and stands for the
/// rows of the triggers that run it.
#[derive(Debug, Default)]
pub(crate) struct Uses {
    places: BTreeMap<String, Places>,
    /// The names whose places count for another one as well.
    links: BTreeMap<String, BTreeSet<String>>,
}

/// The number of a migration and a line in it.
pub(crate) type Line = (usize, u32);

/// What uses the columns on these lines, as the report names it, such as `INSERT`.
pub(crate) type Places = BTreeMap<Line, &'static str>;

/// How many places a finding names. A name keeps one more, which tells that there are others.
pub(crate) const NAMED: usize = 3;

/// How deep a text in quotes can stand in others, such as an EXECUTE in a function that a DO block creates.
const LEVELS: usize = 4;

impl Uses {
    /// Reads a statement that begins on this line.
    pub fn read(&mut self, statement: &str, first_line: Line) {
        self.read_text(statement, first_line, None, LEVELS);
    }

    /// The first places that use the columns of a table.
    pub fn of(&self, table: &str) -> Places {
        let table = last_part(table);
        let mut names: Vec<&String> = table.iter().collect();
        let mut seen = BTreeSet::new();
        let mut places = Places::new();
        while let Some(name) = names.pop() {
            if seen.insert(name) {
                places.extend(self.places.get(name).into_iter().flatten());
                names.extend(self.links.get(name).into_iter().flatten());
            }
        }
        places
    }

    /// Reads the statements of a text, which can be the body of a function.
    fn read_text(&mut self, text: &str, (migration, first_line): Line, function: Option<&str>, levels: usize) {
        let mut words = Words(Vec::new());
        let mut creates = function;
        let mut depth_in_rows = 0;
        for (line, word) in tokens(text) {
            let line = (migration, first_line + line - 1);
            let end = words.0.len();
            // The rows of an INSERT can be megabytes, and outside of a function they hardly ever hold a use.
            let in_rows = || creates.is_none() && is(words.at(0), &["insert"]) && is(words.before(end), &["values"]);
            if depth_in_rows > 0 || (matches!(word, "(" | ",") && in_rows()) {
                depth_in_rows += i32::from(word == "(") - i32::from(word == ")");
                continue;
            }
            if word == ";" {
                self.read_statement(&words, creates);
                words.0.clear();
                creates = function;
                continue;
            }
            if is(words.before(end), &["function"]) && is(words.before(end - 1), &["create", "replace"]) {
                creates = Some(word);
            }
            if levels > 0
                && let Some(text) = unquoted(word)
            {
                self.read_text(text, line, creates, levels - 1);
            }
            words.0.push((line, word));
        }
        self.read_statement(&words, creates);
    }

    fn read_statement(&mut self, words: &Words, function: Option<&str>) {
        self.find_links(words);
        self.find_uses(words, function);
    }

    /// Finds the other names whose places count for a table: its copies, its new names, and the functions of its triggers.
    fn find_links(&mut self, words: &Words) {
        let mut table = "";
        for i in 0..words.0.len() {
            let (before, word, next) = (words.before(i), words.at(i), words.at(i + 1));
            let names_source = is(word, &["inherit"]) || (is(word, &["like"]) && matches!(before, "(" | ","));
            let names_partition = (is(before, &["attach", "detach"]) && is(word, &["partition"]))
                || (is(before, &["partition"]) && is(word, &["of"]));
            if is(word, &["table"]) {
                table = words.table_behind(i);
            } else if names_source {
                self.link(next, table);
            } else if names_partition {
                // Row triggers of the table run for its partitions too, with each row in the order of the partition.
                self.link_both(table, next);
            } else if is(word, &["inherits"]) {
                let parents = words.rest(i + 2).take_while(|&word| word != ")");
                parents.for_each(|parent| self.link(parent, table));
            } else if is(word, &["rename"]) && is(next, &["to"]) {
                self.link_both(table, words.at(i + 2));
            } else if is(word, &["trigger"]) && is(before, &["create", "constraint", "replace"]) {
                let (on, runs) = (words.behind(i, &["on"]), words.behind(i, &["function", "procedure"]));
                self.link(on, &format!("{runs}()"));
            }
        }
    }

    fn find_uses(&mut self, words: &Words, function: Option<&str>) {
        // They use every table that the statement reads.
        let mut stars: Vec<(usize, Line, &'static str)> = Vec::new();
        // The targets of INSERTs, which the stars do not read.
        let mut filled: Vec<usize> = Vec::new();
        for (i, &(line, word)) in words.0.iter().enumerate() {
            let (before, next) = (words.before(i), words.at(i + 1));
            if is(word, &["insert"]) && is(next, &["into"]) {
                filled.push(i + 2);
                let behind = words.behind_target(i + 2);
                if is(behind, &["values", "select", "with", "table", "overriding"]) {
                    self.note(words.at(i + 2), line, "INSERT");
                }
                if is(behind, &["table"]) {
                    stars.push((i, line, "TABLE"));
                }
            } else if is(word, &["insert"]) && is(next, &["values", "overriding"]) {
                // Of a MERGE.
                stars.push((i, line, "INSERT"));
            } else if is(word, &["returning", "excluded."]) {
                // But they can return them, and use them in ON CONFLICT.
                filled.clear();
            } else if is(word, &["copy"]) && is(words.at(i + 2), &["from", "to"]) {
                self.note(next, line, "COPY");
            } else if is(word, &["table"])
                && is(
                    before,
                    &["as", "(", ")", "query", "union", "except", "intersect", "all"],
                )
            {
                stars.push((i, line, "TABLE"));
            } else if is(word, &["table"]) && is(before, &["foreign"]) && is(words.before(i - 1), &["create"]) {
                // A wrapper such as file_fdw reads the columns by position.
                self.note(words.table_behind(i), line, "FOREIGN TABLE");
            } else if is(word, &["returns"]) {
                let row = if is(next, &["setof"]) { words.at(i + 2) } else { next };
                self.note(row, line, "RETURNS");
            } else if let Some((row, kind)) = word.trim_end_matches("[]").rsplit_once('%')
                && is(kind, &["rowtype"])
            {
                self.note(row, line, "%ROWTYPE");
            } else if let Some(part) = words.star(i) {
                stars.push((i, line, part));
            }
        }
        if let Some(function) = function {
            for &(_, line, part) in &stars {
                self.note(&format!("{function}()"), line, part);
            }
        }
        for (i, &(_, name)) in words.0.iter().enumerate().filter(|_| !stars.is_empty()) {
            if filled.binary_search(&i).is_err() {
                // The last star in front of the name, or the first one behind it.
                let star = stars.partition_point(|&(star, ..)| star < i).saturating_sub(1);
                let (_, line, part) = stars[star];
                self.note(name, line, part);
            }
        }
    }

    /// The places of `other` count for `name` as well.
    fn link(&mut self, name: &str, other: &str) {
        if let (Some(name), Some(other)) = (last_part(name), last_part(other)) {
            self.links.entry(name).or_default().insert(other);
        }
    }

    fn link_both(&mut self, name: &str, other: &str) {
        self.link(name, other);
        self.link(other, name);
    }

    fn note(&mut self, name: &str, line: Line, part: &'static str) {
        let Some(name) = last_part(name) else {
            return;
        };
        let places = self.places.entry(name).or_default();
        places.entry(line).or_insert(part);
        if places.len() > NAMED + 1 {
            places.pop_last();
        }
    }
}

/// The words of a statement and its punctuation, with their lines. There is `""` around them.
struct Words<'a>(Vec<(Line, &'a str)>);

impl<'a> Words<'a> {
    fn at(&self, i: usize) -> &'a str {
        self.0.get(i).map_or("", |&(_, word)| word)
    }

    fn before(&self, i: usize) -> &'a str {
        i.checked_sub(1).map_or("", |i| self.at(i))
    }

    fn rest(&self, i: usize) -> impl Iterator<Item = &'a str> {
        self.0.iter().skip(i).map(|&(_, word)| word)
    }

    /// The word behind the first one of these.
    fn behind(&self, i: usize, any: &[&str]) -> &'a str {
        let mut words = self.rest(i).skip_while(|word| !is(word, any));
        words.nth(1).unwrap_or_default()
    }

    /// The name behind this `TABLE`.
    fn table_behind(&self, i: usize) -> &'a str {
        let mut words = self.rest(i + 1);
        let name = words.find(|word| !is(word, &["if", "not", "exists", "only"]));
        name.unwrap_or_default()
    }

    /// The word behind the table of an INSERT and its alias, without parentheses.
    fn behind_target(&self, table: usize) -> &'a str {
        let alias = if is(self.at(table + 1), &["as"]) { 2 } else { 0 };
        let mut words = self.rest(table + alias + 1);
        words.find(|&word| word != "(").unwrap_or_default()
    }

    /// What a `*` stands for, as the report names it. None when it multiplies, and in `count(*)`.
    fn star(&self, i: usize) -> Option<&'static str> {
        let (before, next) = (self.before(i), self.at(i + 1));
        let row = match before {
            // `(NEW).*`
            "." => self.before(i.saturating_sub(2)),
            _ => before.strip_suffix('.').unwrap_or_default(),
        };
        match self.at(i) {
            "*" if is(row, &["new"]) => Some("NEW.*"),
            "*" if is(row, &["old"]) => Some("OLD.*"),
            "*" if is(before, &["returning"]) => Some("RETURNING *"),
            "*" if before.ends_with('.') || before == "," || is(next, &["from", "into", ","]) => Some("SELECT *"),
            _ => None,
        }
    }
}

/// A name in the spelling of SQL without its schema, also in `null::app.t` and `t[]`. None for punctuation, numbers and
/// texts, and for the `%I` of a `format()`, which can stand for any name.
fn last_part(word: &str) -> Option<String> {
    let name = word.trim_end_matches("[]").rsplit(['.', ':']).next()?;
    let begins_name = |c: char| c.is_ascii_alphabetic() || !c.is_ascii() || ['_', '"'].contains(&c);
    let is_name = name.starts_with(begins_name) && unquoted(word).is_none();
    is_name.then(|| written_name(name).key)
}

#[cfg(test)]
mod tests;
