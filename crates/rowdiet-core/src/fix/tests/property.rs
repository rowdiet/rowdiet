//! Random statements in random layouts. Each comment names the element that it belongs to.

use super::after_edits;
use crate::tests::kinds;
use crate::{Config, SqlSource, analyze_sources};
use proptest::prelude::*;
use proptest::sample::select;

/// `#` stands for the number of the element.
const COLUMNS: [&str; 10] = [
    "c# boolean NOT NULL",
    "c# boolean\n        DEFAULT false",
    "\"c, (#\" boolean",
    "c# bigint CHECK (c# IN (1, 2))",
    "c# timestamptz",
    "c# int[] DEFAULT ARRAY[1, 2]",
    "c# text DEFAULT ', -- ('",
    "c# text DEFAULT $a$, /* ;$a$",
    "c# numeric(9, 2)",
    "c# int GENERATED ALWAYS AS (1) STORED",
];
const CONSTRAINTS: [&str; 2] = ["CHECK (# > 0 AND 'a, b' <> '')", "CONSTRAINT k# UNIQUE (c1, c2)"];
const INDENTS: [&str; 4] = ["", "    ", "    ", "\t"];
const LOOSE: &str = "-- loose #, (\n\n";
const ABOVE: &str = "-- above #, (\n";
const BESIDE: [&str; 7] = [
    "",
    "",
    "",
    " -- beside #, it's (",
    "\t/* beside #; */",
    " /* beside #,\n over two lines */",
    " -- beside #, (\n\t\t-- goes on",
];

#[derive(Debug, Clone)]
struct Element {
    text: &'static str,
    indent: &'static str,
    /// In front of it stands a comment with a blank line below it.
    loose: bool,
    blank_line: bool,
    comment_above: bool,
    beside: &'static str,
    ends_line: bool,
}

impl Element {
    /// The element with all that moves with it. A comma stands before or behind it.
    fn row(&self, add: &str, [before, behind]: [&str; 2]) -> String {
        let above = if self.comment_above {
            [self.indent, ABOVE].concat()
        } else {
            String::new()
        };
        [&above, self.indent, before, add, self.text, behind, self.beside].concat()
    }

    /// Whether the comment in front of it or beside it can be about others, too.
    fn is_unclear(&self) -> bool {
        self.loose || self.beside.contains("goes on")
    }

    /// Whether the comment beside an element can go on in the one above this element.
    fn goes_on(&self, before: &Self) -> bool {
        self.comment_above && !self.blank_line && !before.beside.is_empty()
    }

    fn has_comment(&self) -> bool {
        self.comment_above || !self.beside.is_empty()
    }
}

fn element() -> impl Strategy<Value = Element> {
    let text = prop_oneof![6 => select(COLUMNS.to_vec()), 1 => select(CONSTRAINTS.to_vec())];
    let [loose, blank_line, above] = [0.1, 0.2, 0.3].map(proptest::bool::weighted);
    let comments = (loose, above, select(BESIDE.to_vec()));
    let spaces = (select(INDENTS.to_vec()), blank_line, any::<bool>());
    (text, comments, spaces).prop_map(
        |(text, (loose, comment_above, beside), (indent, blank_line, ends_line))| Element {
            text,
            indent,
            loose,
            blank_line,
            comment_above,
            beside,
            ends_line: ends_line || beside.contains("--"),
        },
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn an_edit_changes_nothing_but_the_order(
        mut elements in proptest::collection::vec(element(), 3..14),
        alters in any::<bool>(),
        on_lines in any::<bool>(),
        commas_in_front in proptest::bool::weighted(0.2),
        // How many elements can have a comment above them, and how many one beside them.
        mut above in select(vec![0, 1, 99]),
        mut beside in select(vec![0, 1, 99]),
        each_has_one_above in proptest::bool::weighted(0.4),
        some_are_unclear in proptest::bool::weighted(0.1),
        before in select(vec!["", "\u{feff}", "SELECT 'é, ('; ", "-- é\n\n", "CREATE TABLE t (id bigint);\n"]),
        behind in select(vec!["", "\n", "-- behind, (\nSELECT 1;\n", "  -- behind, (\nSELECT 1;\n", ";\nSELECT 1;\n"]),
        line_end in select(vec!["\n", "\r\n"]),
    ) {
        let take = |has_one: bool, left: &mut usize| {
            let takes = has_one && *left > 0;
            *left -= usize::from(takes);
            takes
        };
        for element in &mut elements {
            element.ends_line |= on_lines;
            element.comment_above = take(element.comment_above || each_has_one_above, &mut above);
            let is_clear = some_are_unclear || !element.is_unclear();
            if !take(!element.beside.is_empty() && is_clear, &mut beside) {
                element.beside = "";
            }
            element.loose &= some_are_unclear;
        }
        let has_comments = elements.iter().any(|element| element.loose || element.has_comment());
        // Behind another column a comment would stand beside that one.
        let needs_line = |element: &Element| element.loose || element.comment_above;
        for number in 1..elements.len() {
            elements[number - 1].ends_line |= needs_line(&elements[number]);
        }
        let head_end = if on_lines || needs_line(&elements[0]) { "\n" } else { " " };
        let numbered = |text: &str, number: usize| text.replace('#', &number.to_string()).replace('\n', line_end);
        let (head, add, last, tail) = match alters {
            true => ("ALTER TABLE t", "ADD ", ";", ""),
            false => ("CREATE TABLE t (", "", "", ");"),
        };
        let mut sql = numbered(&[before, head, head_end].concat(), 0);
        for (number, element) in elements.iter().enumerate() {
            let separators = match (commas_in_front, number, number + 1 == elements.len()) {
                (true, 0, _) => ["", ""],
                (true, _, false) => [", ", ""],
                (true, _, true) => [", ", last],
                (false, _, false) => ["", ","],
                (false, _, true) => ["", last],
            };
            let blank_line = if element.blank_line { "\n" } else { "" };
            let loose = if element.loose { LOOSE } else { "" };
            let end = if element.ends_line { "\n" } else { " " };
            sql += &numbered(&[blank_line, loose, &element.row(add, separators), end].concat(), number);
        }
        sql += &numbered(&[tail, behind].concat(), 0);

        let analyze = |sql: &str| {
            let older = SqlSource::new("V1.sql", "CREATE TABLE t (id bigint)");
            analyze_sources(&[older, SqlSource::new("V2.sql", sql)], &Config::default()).unwrap()
        };
        let analysis = analyze(&sql);
        let last = &elements[elements.len() - 1];
        // In an ALTER TABLE the last element ends the statement.
        let is_indented_below = alters && last.ends_line && behind.starts_with(' ');
        let has_unclear_comment = is_indented_below
            || elements.iter().any(Element::is_unclear)
            || elements.windows(2).any(|pair| pair[1].goes_on(&pair[0]));
        let has_one_above = |element: &Element| element.comment_above;
        let has_one_beside = |element: &Element| !element.beside.is_empty();
        // A comment can be about several columns, go on below after the edit, or cross the end of the statement.
        let only_some_have_one = elements.iter().any(has_one_above) && !elements.iter().all(has_one_above);
        let can_go_on = elements.iter().any(has_one_above) && elements.iter().any(has_one_beside);
        let can_cross_the_end = alters && elements.iter().any(has_one_beside);
        let can_stay = has_unclear_comment || match on_lines && !commas_in_front {
            true => only_some_have_one || can_go_on || can_cross_the_end,
            false => has_comments || (behind.contains("--") && !last.ends_line),
        };
        // In a new table a generated column can part two lists with a finding each. Then they get one edit at a time.
        let has_two_lists = alters && before.starts_with("CREATE");
        let number = |name: &String| name.replace(|c: char| !c.is_ascii_digit(), "").parse().ok();
        let (mut fixed, mut after, mut made) = (sql.clone(), analysis.clone(), Vec::new());
        loop {
            let mut edited = after.findings.iter().filter(|finding| finding.edit.is_some());
            let Some(finding) = edited.next().cloned() else { break };
            prop_assert!(edited.next().is_none(), "two edits at once in {fixed}");
            fixed = after_edits(&fixed, &after);
            after = analyze(&fixed);
            prop_assert!(after.findings.is_empty() || has_two_lists, "{sql} became {fixed}");
            let numbers = finding.order.iter().filter_map(number);
            let places = numbers.map(|number: usize| fixed.find(&numbered(elements[number].text, number)));
            prop_assert!(places.is_sorted(), "{} is not the order in {fixed}", finding.order.join(" "));
            made.push(finding);
        }
        prop_assert!(after.findings.is_empty() || can_stay, "no edit for {fixed}");
        if made.is_empty() {
            return Ok(());
        }
        prop_assert!(!has_unclear_comment, "{sql} became {fixed}");
        prop_assert_eq!(kinds(&after.notes), kinds(&analysis.notes), "{} became {}", sql, fixed);
        let sorted = |text: &str| {
            let mut bytes = text.as_bytes().to_vec();
            bytes.sort_unstable();
            bytes
        };
        prop_assert_eq!(sorted(&fixed), sorted(&sql), "{} became {}", sql, fixed);
        // The blank lines stay between the elements, and two never come together.
        let has_gap_at = |sql: &str, place: &str| sql.replace('\r', "").contains(place);
        for place in ["\n\n\n", "TABLE t (\n\n", "TABLE t\n\n", ";\n\n", "\n\n)"] {
            prop_assert!(has_gap_at(&sql, place) || !has_gap_at(&fixed, place), "{sql} became {fixed}");
        }

        let place = |number: usize| fixed.find(&numbered(elements[number].text, number));
        let is_constraint = |number: &usize| CONSTRAINTS.contains(&elements[*number].text);
        prop_assert!((0..elements.len()).filter(is_constraint).map(place).is_sorted(), "{fixed}");
        let columns = || (0..elements.len()).filter(|number| !is_constraint(number));
        // "move a, b above c; move d to the end", or "move a (line 2) below b (line 2)"
        let fixes: Vec<String> = made.iter().map(|finding| finding.fix.replace(" (line 2)", "")).collect();
        let steps = fixes.iter().flat_map(|fix| fix.split("; "));
        let names = steps.map(|step| step.split(" above ").next().unwrap().split(" below ").next().unwrap());
        let numbers = names.flat_map(|names| names.split(|c: char| !c.is_ascii_digit()));
        let moved: Vec<usize> = numbers.filter_map(|number| number.parse().ok()).collect();
        // What a comment line can be about: the elements below it, up to the next comment line or blank line.
        let below = |sql: &str, comment: &str| {
            let sql = sql.replace("\r\n", "\n");
            let place = |&number: &usize| sql.find(&elements[number].text.replace('#', &number.to_string())).unwrap();
            let mut end = sql.find(comment).unwrap() + comment.len();
            let mut others: Vec<usize> = (0..elements.len()).filter(|number| place(number) > end).collect();
            others.sort_by_key(place);
            let mut group = Vec::new();
            for number in others {
                let between = &sql[end..place(&number)];
                if between.contains("-- above") || between.contains("\n\n") {
                    break;
                }
                group.push(number);
                end = place(&number);
            }
            group
        };
        // None is about a constraint below the last column.
        let is_free = |number: &usize| place(*number) > columns().map(place).max().flatten();
        for (number, _) in elements.iter().enumerate().filter(|(_, element)| has_one_above(element)) {
            let comment = ABOVE.trim_end().replace('#', &number.to_string());
            let [old, new] = [&sql, &fixed].map(|sql| below(sql, &comment));
            let is_kept = new.iter().all(|other| old.contains(other) || is_free(other)) && new.first() == old.first();
            let only_moved = old.iter().all(|other| new.contains(other) || moved.contains(other) || is_free(other));
            prop_assert!(is_kept && only_moved, "{comment}: {old:?} became {new:?} in {sql} to {fixed}");
        }
        for (number, element) in elements.iter().enumerate().filter(|(_, element)| has_one_beside(element)) {
            let above = [&numbered(element.beside, number), line_end].concat();
            let next = fixed.split_once(&above).map_or("", |(_, next)| next.lines().next().unwrap_or_default());
            prop_assert!(!next.trim().starts_with("-- above"), "{number} goes on below in {fixed}");
        }
        // One above a line can be about all columns on it.
        for number in (0..elements.len()).filter(|&number| elements[number].comment_above) {
            let ends_line = |pair: &[Element]| pair[0].ends_line || pair[1].blank_line || pair[0].text.contains('\n');
            let last = number + elements[number..].windows(2).take_while(|pair| !ends_line(pair)).count();
            let [start, end] = [(ABOVE, number), (elements[last].text, last)].map(|(text, number)| numbered(text, number));
            let line = &sql[sql.find(&start).unwrap()..sql.find(&end).unwrap() + end.len()];
            prop_assert!(last == number || fixed.contains(line), "{line} changed in {sql} to {fixed}");
        }
        for (number, element) in elements.iter().enumerate() {
            let ends = |sql: &str| sql.contains(&numbered(&[element.text, ";", element.beside].concat(), number));
            let is_same = ends(&sql) == ends(&fixed);
            prop_assert!(element.beside.is_empty() || is_same, "{number} crossed the end of {sql} to {fixed}");
            let count = |text: &str| fixed.matches(&numbered(text, number)).count();
            prop_assert_eq!(count(element.text), 1, "{} in {}", number, fixed);
            prop_assert_eq!(count(ABOVE.trim()), usize::from(element.comment_above), "{} in {}", number, fixed);
            if element.has_comment() || (on_lines && !commas_in_front) {
                let separators = [["", ""], ["", ","], ["", ";"], [", ", ""], [", ", ";"]];
                let mut rows = separators.iter().map(|around| element.row(add, *around));
                prop_assert!(rows.any(|row| count(&row) == 1), "{} in {}", number, fixed);
            }
        }
    }
}
