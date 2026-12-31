//! The report as text, and as GitHub workflow commands.

use crate::fold::{Note, Origin};
use crate::report::{Analysis, Finding};
use std::fmt::Write as _;

/// The [`text`] report.
impl std::fmt::Display for Analysis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&text(self))
    }
}

const ADVICE: &str = "\
Postgres pads columns to align them, so their order changes the size of the rows (https://rowdiet.dev). \
Reordering is free until the migration has run in production.
To keep an order, add a comment to the statement: -- rowdiet:ignore <reason>";

/// The report for a terminal or a log.
pub fn text(analysis: &Analysis) -> String {
    let mut out = String::new();
    for finding in &analysis.findings {
        let _ = writeln!(out, "{}", message(finding));
    }
    for note in warnings(analysis) {
        let _ = writeln!(out, "{}: warning: {}", place(&note.origin), escape_text(&note.detail));
    }
    match analysis.findings.len() {
        0 => out.push_str(&passed(analysis)),
        1 => out.push_str(&format!("\n{ADVICE}\n")),
        findings => out.push_str(&format!("\n{findings} findings\n{ADVICE}\n")),
    }
    out
}

/// The same report as workflow [`commands`], with a line for the log below them.
pub fn github(analysis: &Analysis) -> String {
    let mut out = commands(analysis);
    match analysis.findings.len() {
        0 => out.push_str(&passed(analysis)),
        1 => {}
        findings => out.push_str(&format!("{findings} findings\n")),
    }
    out
}

/// A workflow command for each finding and warning, one per line. GitHub shows its message next to the
/// migration, where a reader sees nothing else of the report.
pub fn commands(analysis: &Analysis) -> String {
    let mut out = String::new();
    for finding in &analysis.findings {
        let message = format!("{}\n{ADVICE}", message(finding));
        let _ = writeln!(out, "{}", command("error", &finding.origin, &message));
    }
    for note in warnings(analysis) {
        let message = format!("{}: {}", place(&note.origin), escape_text(&note.detail));
        let _ = writeln!(out, "{}", command("warning", &note.origin, &message));
    }
    out
}

/// How to leave out the migrations that have run already. `setting` spells
/// [`Config::after`](crate::Config::after) as the user sets it, with `{}` for the version.
pub fn start_hint(analysis: &Analysis, setting: &str) -> String {
    match &analysis.clean_after {
        Some(version) => format!(
            "If these migrations have run in production already, leave them out: {}\n",
            setting.replace("{}", &version.to_string())
        ),
        None => String::new(),
    }
}

fn command(level: &str, origin: &Origin, message: &str) -> String {
    format!(
        "::{level} file={},line={},title=rowdiet::{}",
        escape_property(&origin.source),
        origin.line,
        escape_message(message)
    )
}

fn warnings(analysis: &Analysis) -> impl Iterator<Item = &Note> {
    analysis.notes.iter().filter(|note| note.kind.is_warning())
}

fn place(origin: &Origin) -> String {
    escape_text(&origin.to_string())
}

fn message(finding: &Finding) -> String {
    let table = escape_text(&finding.table);
    let bytes = finding.bytes_per_row.round();
    let waste = if finding.added {
        format!("the columns added to {table} waste about {bytes} bytes per row")
    } else {
        format!("{table} wastes about {bytes} bytes per row")
    };
    let fix = escape_text(&finding.fix);
    format!("{}: {waste}\n    fix: {fix}", place(&finding.origin))
}

/// Says what the check has seen, because a check that sees nothing passes as well.
fn passed(analysis: &Analysis) -> String {
    let checked = &analysis.checked;
    let after = match &analysis.after {
        Some(after) => format!(" after {after}"),
        None => String::new(),
    };
    let count = |count: usize, thing: &str| match count {
        1 => format!("1 {thing}"),
        count => format!("{count} {thing}s"),
    };
    let migrations = match checked.migrations {
        0 => return format!("ok: no migrations{after}\n"),
        migrations => count(migrations, "migration"),
    };
    let warnings = warnings(analysis).count();
    if warnings > 0 {
        let warnings = count(warnings, "warning");
        return format!(
            "no findings, but {warnings} in {migrations}{after}\n\
             To accept a warning, add a comment to the statement: -- rowdiet:ignore <reason>\n"
        );
    }
    let tables = count(checked.tables, "new table");
    let columns = count(checked.columns, "added column");
    let seen = match (checked.tables, checked.columns) {
        (0, 0) => "no columns to check".to_string(),
        (_, 0) => tables,
        (0, _) => columns,
        (_, _) => format!("{tables} and {columns}"),
    };
    format!("ok: {seen} in {migrations}{after}\n")
}

/// One log line with no workflow command in it: control characters, a leading `::`, and the bracket of
/// `##[`, `##vso[` (Azure Pipelines) and `##teamcity[` print as escapes. A backslash doubles, so an escape
/// never reads like a name's own text.
pub fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '[' if out.trim_end_matches(|c: char| c.is_ascii_alphabetic()).ends_with("##") => out.push_str("\\u{5b}"),
            ':' if chars.peek() == Some(&':') && out.trim_start().is_empty() => out.push_str("\\u{3a}"),
            c if is_line_hazard(c) => {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

/// A character that ends the line, or that changes the direction of the text behind it.
fn is_line_hazard(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// The Actions runner decodes `%25`/`%0D`/`%0A` in the message of a command, and a newline ends it.
fn escape_message(s: &str) -> String {
    s.replace('%', "%25").replace('\r', "%0D").replace('\n', "%0A")
}

/// Property values (`file=`, `title=`) additionally decode `%3A`/`%2C`, so a comma or colon in
/// a source path silently corrupts property parsing unless escaped.
fn escape_property(s: &str) -> String {
    escape_message(s).replace(':', "%3A").replace(',', "%2C")
}

#[cfg(test)]
mod tests;
