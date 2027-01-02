//! The edit of a finding, as a change to the bytes of its source, and the run that makes them all.

use crate::extract::{DdlOp, RawColumn, is};
use crate::extract_pgq::extract;
use crate::fold::{Addition, FoldedColumn};
use crate::layout::{Move, Reorder};
use crate::series::Migration;
use crate::split::{COMMENT, mask};
use crate::{Analysis, Config, Error, Finding, SqlSource, analyze_sources};
use std::collections::BTreeSet;
use std::ops::Range;

/// A change to one source that puts columns in a better order. It keeps the length of the source, so the places of
/// other edits stay right.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct Edit {
    /// Where it begins in [`SqlSource::sql`](crate::SqlSource::sql), in bytes of UTF-8. A string of JavaScript or Java
    /// counts in UTF-16, so there it takes the bytes of the file.
    pub byte_start: usize,
    /// Where it ends.
    pub byte_end: usize,
    /// What replaces the text in between: the same bytes in another order.
    pub text: String,
}

/// What [`fix_sources`] has done.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Fixed {
    /// The sources with the edits made, in the order in which they came.
    pub sources: Vec<SqlSource>,
    /// The findings whose edits were made, in the order of the edits.
    pub made: Vec<Finding>,
    /// The check of the new sources. What it still finds needs an edit by hand, or another run after 100 rounds.
    pub analysis: Analysis,
}

/// Makes the [`Edit`] of each finding and checks again, until no edit is left, for at most 100 rounds. It works in
/// memory, so the caller writes the sources that have changed. With [`Config::after`] it leaves the older migrations
/// alone.
///
/// # Errors
///
/// Those of [`analyze_sources`]. Also when two sources have the same name, because the name says where an edit belongs.
pub fn fix_sources(sources: &[SqlSource], config: &Config) -> Result<Fixed, Error> {
    let mut names = BTreeSet::new();
    if let Some(twin) = sources.iter().find(|source| !names.insert(&source.name)) {
        return Err(Error(format!("two sources have the name {}", twin.name)));
    }
    let mut sources = sources.to_vec();
    let mut made: Vec<Finding> = Vec::new();
    let mut analysis = analyze_sources(&sources, config)?;
    // A statement gets one edit at a time, and an edit can ask for another one when a later migration changes the
    // table. No table is known to go in circles, and the limit is there in case one does. A table that a hundred later
    // migrations change can need another run.
    for _ in 0..100 {
        let before = made.len();
        for finding in &analysis.findings {
            let source = sources.iter_mut().find(|source| source.name == finding.origin.source);
            if let (Some(edit), Some(source)) = (&finding.edit, source) {
                source.sql.replace_range(edit.byte_start..edit.byte_end, &edit.text);
                made.push(finding.clone());
            }
        }
        if made.len() == before {
            break;
        }
        analysis = analyze_sources(&sources, config)?;
    }
    Ok(Fixed {
        sources,
        made,
        analysis,
    })
}

/// A column with its type, a constraint, or a command of an ALTER TABLE.
struct Element {
    /// The blank lines above it. Comment lines can stand between them and the element.
    gap: Range<usize>,
    start: usize,
    end: usize,
    /// The element right below the comment that can be about this one. It can be about all up to the next comment or
    /// blank line.
    heading: Option<usize>,
}

/// A piece of the list that can move, with the number of its element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Element(usize),
    GapAbove(usize),
}

/// None when no edit of a single statement does it, or none that keeps the statement and its comments whole. A
/// statement gets one edit at a time, because each is checked with the rest of it as it stands. `edited` holds those
/// that have one.
pub(crate) fn edit(
    addition: &Addition,
    better: &Reorder,
    series: &[Migration],
    edited: &mut BTreeSet<(usize, usize)>,
) -> Option<Edit> {
    let of_step = |step: &Move| [&step.columns[..], &[better.beside(step)]].concat();
    let named: Vec<usize> = better.moves.iter().flat_map(of_step).collect();
    let first = &addition.columns[*named.iter().min()?];
    let last = &addition.columns[*named.iter().max()?];
    if first.statement != last.statement {
        return None;
    }
    let (migration, statement) = first.statement.as_ref()?;
    let sql = &series[*migration].source.sql[statement.start..];
    let code = mask(sql, statement.len());
    let list = elements(&code)?;
    let number = |column: &FoldedColumn| list.partition_point(|element| element.end <= column.at);
    // All in front of the first column that a step names stays as it is, and so does all behind the last one.
    let changed = number(first)..number(last) + 1;
    let places = list.get(changed.clone())?;
    let mut items: Vec<Item> = (0..list.len())
        .flat_map(|n| [Item::GapAbove(n), Item::Element(n)])
        .collect();
    let mut moved = BTreeSet::new();
    for step in &better.moves {
        let columns = step.columns.iter().map(|&column| number(&addition.columns[column]));
        let columns: Vec<usize> = columns.collect();
        let taken = with_gaps(&items, &list, &columns, step.above.is_some());
        moved.extend(columns);
        items.retain(|item| !taken.contains(item));
        let beside = Item::Element(number(&addition.columns[better.beside(step)]));
        let at = items.iter().position(|&item| item == beside)? + usize::from(step.above.is_none());
        items.splice(at..at, taken);
    }
    let order = items.iter().filter_map(|item| match *item {
        Item::Element(n) => Some(n),
        Item::GapAbove(_) => None,
    });
    let order: Vec<usize> = order.collect();
    let (start, text) = with_lines(sql, &code, &list, places, &items[2 * changed.start..2 * changed.end])
        .or_else(|| without_lines(sql, &code, &list, places, &order[changed]))?;
    let end = start + text.len();
    let new = [&sql[..start], &text, &sql[end..code.len()]].concat();
    let is_right = is_right(&sql[..code.len()], &new, &order, &moved);
    (is_right && edited.insert((*migration, statement.start))).then_some(Edit {
        byte_start: statement.start + start,
        byte_end: statement.start + end,
        text,
    })
}

/// The columns of a step, with the blank lines that go along. When nothing is left of a group, the lines above it go,
/// or for the first group those below it. So two gaps never come together, and none gets behind the last element.
fn with_gaps(items: &[Item], list: &[Element], columns: &[usize], above: bool) -> Vec<Item> {
    let is_gap = |item: &Item| matches!(*item, Item::GapAbove(n) if !list[n].gap.is_empty());
    let stays = |item: &Item| matches!(item, Item::Element(n) if !columns.contains(n));
    let mut taken: Vec<Item> = columns.iter().copied().map(Item::Element).collect();
    let groups: Vec<&[Item]> = items.chunk_by(|_, below| !is_gap(below)).collect();
    for (n, group) in groups.iter().enumerate() {
        let mut gaps = groups[n..].iter().take(2).map(|group| group[0]).filter(is_gap);
        let gap = gaps.find(|gap| !taken.contains(gap));
        if let (Some(gap), false) = (gap, group.iter().any(stays)) {
            let in_group = |item: &Item| !is_gap(item) && group.contains(item);
            let at = match above {
                true => taken.iter().rposition(in_group).map(|last| last + 1),
                false => taken.iter().position(in_group),
            };
            taken.insert(at.unwrap_or_default(), gap);
        }
    }
    taken
}

/// Where the edit begins, and the items with their lines. The separators and the line ends keep their places, because
/// the last element can have others than the rest. None when elements share a line, and when a comment would come into
/// the statement or leave it. Behind the semicolon it can be a mark that a migration tool looks for, and some tools see
/// no semicolon that has a comment behind it.
fn with_lines(sql: &str, code: &str, list: &[Element], places: &[Element], items: &[Item]) -> Option<(usize, String)> {
    let ends_statement =
        |row: &Row| &code[row.separator.clone()] == ";" || code[row.separator.end..].chars().all(is_empty);
    let mut rows = places.iter().map(|place| lines(sql, code, place));
    let mut text = String::new();
    for item in items {
        match *item {
            Item::GapAbove(n) => text += &sql[list[n].gap.clone()],
            Item::Element(n) => {
                let (row, place) = (lines(sql, code, &list[n])?, rows.next()??);
                let beside = row.separator.end..row.line_end.start;
                if code[beside.clone()].contains(COMMENT) && ends_statement(&row) != ends_statement(&place) {
                    return None;
                }
                text += &sql[list[n].gap.end..row.separator.start];
                text += &sql[place.separator];
                text += &sql[beside];
                text += &sql[place.line_end];
            }
        }
    }
    Some((places[0].gap.start, text))
}

/// The same for elements that move without their lines, so all that stands between them stays. None when a comment
/// stands on these lines or right above them, because it can belong to any of the elements.
fn without_lines(
    sql: &str,
    code: &str,
    list: &[Element],
    places: &[Element],
    order: &[usize],
) -> Option<(usize, String)> {
    let (start, end) = (places[0].start, places[places.len() - 1].end);
    let from = line_start(code, start);
    let has_comment_above = code[..from].lines().next_back().is_some_and(|line| is_comment(&line));
    if has_comment_above || code[from..line_end(code, end)].contains(COMMENT) {
        return None;
    }
    let mut text = String::new();
    let mut at = start;
    for (place, &n) in places.iter().zip(order) {
        text += &sql[at..place.start];
        text += &sql[list[n].start..list[n].end];
        at = place.end;
    }
    Some((start, text))
}

/// Whether the new statement can be read and has the old elements in this order, those up to its last column below the
/// same comments as before. A column that moves can also leave one for a place below none.
fn is_right(old: &str, new: &str, order: &[usize], moved: &BTreeSet<usize>) -> bool {
    let Ok(ops) = extract(new) else { return false };
    let columns: Vec<&RawColumn> = ops.iter().flat_map(DdlOp::columns).collect();
    let names: BTreeSet<&str> = columns.iter().map(|column| column.key.as_str()).collect();
    // With IF NOT EXISTS the first of two columns with one name counts, so their order decides the type.
    if names.len() < columns.len() {
        return false;
    }
    let last_column = columns.iter().map(|column| column.at).max();
    let [Some(before), Some(after)] = [old, new].map(|sql| elements(&mask(sql, sql.len()))) else {
        return false;
    };
    let is_same = |(&n, element): (&usize, &Element)| {
        let heading = element.heading.map(|place| order[place]);
        let is_kept = heading == before[n].heading || (heading.is_none() && moved.contains(&n));
        old[before[n].start..before[n].end] == new[element.start..element.end]
            && (is_kept || Some(element.start) > last_column)
    };
    order.len() == after.len() && order.iter().zip(&after).all(is_same)
}

/// Where the list of a statement begins: behind the parenthesis of a CREATE TABLE, or the name in an ALTER TABLE.
fn list_start(code: &str) -> Option<usize> {
    let mut end = 0;
    loop {
        let start = end + code[end..].find(|c| !is_empty(c))?;
        end = start + code[start..].find(is_empty)?;
        match &code[start..end] {
            word if is(word, &["create"]) => return Some(code.find('(')? + 1),
            word if is(word, &["alter", "table", "if", "exists", "only"]) => {}
            _ => return Some(end),
        }
    }
}

/// What stands between the commas from `start` on, up to the parenthesis that closes the list or to the end of the
/// statement, without the spaces and comments around it.
fn definitions(code: &str, start: usize) -> Vec<Range<usize>> {
    let mut definitions = Vec::new();
    let mut depth = 0;
    let mut from = start;
    for (at, c) in (start..).zip(code[start..].chars().chain([';'])) {
        match c {
            '(' | '[' => depth += 1,
            ',' | ')' | ';' if depth == 0 => {
                let definition = code[from..at].trim_start_matches(is_empty);
                let start = at - definition.len();
                definitions.push(start..start + definition.trim_end_matches(is_empty).len());
                from = at + 1;
                if c != ',' {
                    break;
                }
            }
            ')' | ']' => depth -= 1,
            _ => {}
        }
    }
    definitions
}

/// The elements of a statement. None when a comment line can be about others than the elements below it, and when a
/// comma has a line of its own.
fn elements(code: &str) -> Option<Vec<Element>> {
    let top = list_start(code)?;
    let mut elements: Vec<Element> = Vec::new();
    for definition in definitions(code, top) {
        let before = elements.last();
        let from = before.map_or(top, |element| element.end);
        let (gap, has_comment) = lines_above(&code[from..definition.start])?;
        let heading = match (has_comment, gap.is_empty()) {
            (true, _) => Some(elements.len()),
            (false, false) => None,
            (false, true) => before.and_then(|element| element.heading),
        };
        elements.push(Element {
            gap: from + gap.start..from + gap.end,
            start: definition.start,
            end: definition.end,
            heading,
        });
    }
    let end = elements.last()?.end;
    (!has_comment_below(&code[end..])).then_some(elements)
}

/// The blank lines in the text between two elements, and whether comment lines follow. None when one of these can be
/// about the first element: it has a blank line below it or more space in front than the second element, or it goes on
/// from a comment beside the first.
fn lines_above(between: &str) -> Option<(Range<usize>, bool)> {
    let lines: Vec<&str> = between.split('\n').collect();
    let [beside, lines @ .., indent] = &lines[..] else {
        return Some((between.len()..between.len(), false));
    };
    let blank = lines.iter().take_while(|line| line.trim().is_empty());
    let (start, count) = (beside.len() + 1, blank.clone().count());
    let gap = start..start + blank.map(|line| line.len() + 1).sum::<usize>();
    let comments = &lines[count..];
    let is_above =
        |line: &&str| is_comment(line) && line.find(COMMENT).is_some_and(|at| indent.starts_with(&line[..at]));
    let goes_on = gap.is_empty() && beside.contains(COMMENT);
    let is_clear = comments.is_empty() || (comments.iter().all(is_above) && !goes_on);
    is_clear.then_some((gap, !comments.is_empty()))
}

/// Whether a comment line stands right below the last element. Then each one can be about the element above it.
fn has_comment_below(behind: &str) -> bool {
    let (beside, below) = behind.split_once('\n').unwrap_or_default();
    let line = below.split('\n').next().unwrap_or_default();
    // Behind the semicolon it belongs to the next statement, unless it is indented.
    let is_of_next = beside.contains(';') && line.starts_with(COMMENT);
    beside.chars().all(|c| c == ';' || is_empty(c)) && is_comment(&line) && !is_of_next
}

/// What stands on the lines of an element behind it.
struct Row {
    /// The comma or the semicolon, or the empty place where one would stand.
    separator: Range<usize>,
    /// Empty at the end of a file.
    line_end: Range<usize>,
}

/// None when other code stands on the lines of the element.
fn lines(sql: &str, code: &str, element: &Element) -> Option<Row> {
    let (start, end) = (line_start(code, element.start), line_end(code, element.end));
    let separator = code[element.end..end].find([',', ';']);
    let separator = separator.map_or(element.end..element.end, |at| element.end + at..element.end + at + 1);
    let mut around = [start..element.start, element.end..separator.start, separator.end..end].into_iter();
    let is_alone = around.all(|range| code[range].chars().all(is_empty));
    // Without a line end the next statement begins there, or the file ends.
    let has_end = end < code.len() || end == sql.len();
    (is_alone && has_end).then_some(Row {
        separator,
        line_end: end - usize::from(code[..end].ends_with('\r'))..code.len().min(end + 1),
    })
}

fn line_start(code: &str, at: usize) -> usize {
    code[..at].rfind('\n').map_or(0, |end| end + 1)
}

fn line_end(code: &str, at: usize) -> usize {
    code[at..].find('\n').map_or(code.len(), |end| at + end)
}

fn is_comment(line: &&str) -> bool {
    line.contains(COMMENT) && line.chars().all(is_empty)
}

fn is_empty(c: char) -> bool {
    c == COMMENT || c.is_ascii_whitespace()
}

#[cfg(test)]
mod tests;
