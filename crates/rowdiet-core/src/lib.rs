//! Static column-tetris analysis for Postgres migration DDL.
//!
//! Postgres stores a row's columns in definition order, padding each value to its type's
//! alignment boundary — a bad order wastes bytes on every row, and the order is only cheap to fix
//! *before* the migration is applied. rowdiet parses `CREATE TABLE` / `ALTER TABLE` statements
//! (no database needed), folds them across a migration series in version order, and says for each
//! migration which columns to move.
//!
//! ```
//! use rowdiet_core::{analyze_sources, Config, SqlSource};
//! let migration = SqlSource::new(
//!     "V1__init.sql",
//!     "CREATE TABLE m (a int NOT NULL, b bigint NOT NULL, c int NOT NULL, d bigint NOT NULL);",
//! );
//! let analysis = analyze_sources(&[migration], &Config::default())?;
//! let finding = &analysis.findings[0];
//! assert_eq!(finding.bytes_per_row, 8.0);
//! assert_eq!(finding.order, ["a", "c", "b", "d"]);
//! assert!(analysis.to_string().starts_with(
//!     "V1__init.sql:1: m wastes about 8 bytes per row\n    fix: move c above b\n"
//! ));
//! # Ok::<(), rowdiet_core::Error>(())
//! ```

mod catalog;
mod extract;
mod extract_pgq;
mod fix;
mod fold;
pub mod fs;
mod layout;
mod positional;
pub mod render;
mod report;
mod series;
mod split;
mod version;

pub use catalog::parse_assume_spec;
pub use fix::{Edit, Fixed, fix_sources};
pub use fold::{Note, NoteKind, Origin};
pub use layout::{Align, ColumnKind, Tier};
pub use report::{Analysis, Checked, ColumnReport, Finding, OrderStats, TableReport};
pub use version::Version;

use positional::Uses;
use series::Series;
use std::collections::BTreeMap;

/// Why a check cannot run, or what is wrong with a setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// Analysis configuration, shared by every entry point. `Config::default()` assumes nothing and
/// checks every migration.
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// Check only the migrations after this version. The others have run already, and so have those
    /// without a version; they still shape the tables that the checked ones alter.
    pub after: Option<Version>,
    /// Storage assumptions for type names the analyzer cannot resolve from DDL (extension types), as
    /// [`parse_assume_spec`] reads them.
    pub assume: BTreeMap<String, ColumnKind>,
}

/// One SQL input, typically a migration file. The WebAssembly module reads it from JSON.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SqlSource {
    /// Where the SQL came from; appears verbatim in origins, reports, and notes (a path, for
    /// file-based callers). A migration has its [`Version`] here.
    pub name: String,
    /// The complete SQL text — any number of statements; rowdiet splits it itself.
    pub sql: String,
}

impl SqlSource {
    /// A source from any pair of string-likes — spares callers the field-by-field `.into()`
    /// dance when the values are `&str`s (tests, adapters, embedded DDL).
    pub fn new(name: impl Into<String>, sql: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            sql: sql.into(),
        }
    }

    /// A source from the bytes of a file. Invalid UTF-8 becomes U+FFFD, so encoding damage cannot abort an analysis.
    pub fn from_bytes(name: impl Into<String>, sql: Vec<u8>) -> Self {
        // `from_utf8_lossy(&sql).into_owned()` alone would copy every valid file a second time.
        let sql = String::from_utf8(sql).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
        Self::new(name, sql)
    }
}

/// Analyze migrations. Each source is one, and those with a version in their name are replayed in the
/// order of the versions. The others come behind them, in the given order.
///
/// # Errors
///
/// When [`Config::after`] cannot work: no migration can come after it, because the newest one is older
/// or none has a version, or two folders use the same version. Also when a source has a NUL character,
/// which is what is left of UTF-16. Statements that fail to parse are notes in the analysis.
pub fn analyze_sources(sources: &[SqlSource], config: &Config) -> Result<Analysis, Error> {
    if let Some(source) = sources.iter().find(|source| source.sql.contains('\0')) {
        return Err(Error(format!("{} is no UTF-8 text", source.name)));
    }
    let series = Series::of(sources);
    if let Some(after) = &config.after {
        series.can_start_after(after)?;
    }
    let mut folder = fold::Folder::new(config.assume.clone());
    let mut uses = Uses::default();
    let mut checked = 0;
    for (number, migration) in series.migrations.iter().enumerate() {
        let new = match (&config.after, &migration.version) {
            (Some(after), Some(version)) => version > after,
            (Some(_), None) => false,
            (None, _) => true,
        };
        checked += usize::from(new);
        folder.start_migration(new);
        replay(&mut folder, &mut uses, number, migration.source);
        folder.end_migration();
    }
    let folded = folder.finish();
    let warned = folded.warned.clone();
    let mut analysis = Analysis::of(folded, &uses, &series.migrations, checked, config.after.clone());
    if series.has_one_sequence() {
        let warned = warned.iter().map(|source| Version::of_path(source));
        analysis.clean_after = analysis.versions().chain(warned).max().flatten();
        let first = analysis.versions().min().flatten();
        analysis.edits_after = first.and_then(|first| series.version_before(&first).max(config.after.clone()));
    }
    Ok(analysis)
}

/// A statement without any of these words changes no table.
const DDL: [&str; 3] = ["create", "alter", "drop"];

fn replay(folder: &mut fold::Folder, uses: &mut Uses, number: usize, source: &SqlSource) {
    // The bytes of a file that is no UTF-8 are not those of the source.
    let is_text = !source.sql.contains(char::REPLACEMENT_CHARACTER);
    for statement in split::split(&source.sql) {
        uses.read(&statement.text, (number, statement.line));
        let bytes = statement.start..statement.start + statement.text.len();
        folder.statement = (is_text && has_one_list(&statement.text)).then_some((number, bytes));
        let origin = Origin {
            source: source.name.clone(),
            line: statement.line,
        };
        if is_do_statement(&statement.text) {
            scan_do_block(folder, &statement, &origin);
            continue;
        }
        // A migration can hold megabytes of rows, so an INSERT goes without a parse.
        if split::find_words(&statement.text, &DDL).next().is_none() {
            continue;
        }
        match extract_pgq::extract(&statement.text) {
            Ok(ops) => folder.apply(ops, &origin, statement.ignored),
            Err(error) => folder.skipped(&origin, &error, extract::sniff(&statement.text), statement.ignored),
        }
    }
}

/// Whether all columns in a statement are in one list. A DO block has whole statements in a text, and a CREATE SCHEMA
/// can have any number of tables.
fn has_one_list(text: &str) -> bool {
    let creates_schema = split::words(text)
        .nth(1)
        .is_some_and(|word| extract::is(word, &["schema"]));
    !creates_schema && !is_do_statement(text)
}

fn is_do_statement(text: &str) -> bool {
    text.split_whitespace()
        .next()
        .is_some_and(|w| w.eq_ignore_ascii_case("do"))
}

/// Best-effort scan of a `DO $$ … $$` body: its DDL is folded as if it ran, whatever the plpgsql
/// around it says.
fn scan_do_block(folder: &mut fold::Folder, statement: &split::RawStatement, origin: &Origin) {
    let Some(fragments) = split::split_dollar_body(&statement.text) else {
        if !statement.ignored {
            folder.skipped_block(origin);
        }
        return;
    };
    for fragment in fragments {
        let ignored = statement.ignored || fragment.ignored;
        let origin = Origin {
            source: origin.source.clone(),
            line: origin.line + fragment.line - 1,
        };
        let at = |start: usize| origin.behind(&fragment.text[..start]);
        match scan_fragment(&fragment.text) {
            FragmentOutcome::NoDdl => {}
            FragmentOutcome::Ops { ops, start } => {
                for op in ops {
                    folder.apply_conditional(op, &at(start), ignored);
                }
            }
            FragmentOutcome::Unreadable { error, start } => {
                let target = extract::sniff(&fragment.text[start..]);
                folder.skipped(&at(start), &error, target, ignored);
            }
        }
    }
}

enum FragmentOutcome {
    NoDdl,
    /// Ops of the DDL that begins at `start`, behind the control flow.
    Ops {
        ops: Vec<extract::DdlOp>,
        start: usize,
    },
    /// DDL that begins at `start` and does not parse.
    Unreadable {
        error: String,
        start: usize,
    },
}

/// plpgsql fragments carry control-flow prefixes (`BEGIN`, `IF … THEN`), so parse from each
/// CREATE/ALTER/DROP until one parses. The string of an `EXECUTE` is not read.
fn scan_fragment(fragment: &str) -> FragmentOutcome {
    // Each attempt parses the rest of the fragment, so without a limit the time is quadratic in the
    // number of keywords: a hostile body with 8,000 of them took 45 s.
    const MAX_PARSE_ATTEMPTS: usize = 32;
    let mut unreadable = FragmentOutcome::NoDdl;
    for start in split::find_words(fragment, &DDL).take(MAX_PARSE_ATTEMPTS) {
        match extract_pgq::extract(&fragment[start..]) {
            Ok(ops) => return FragmentOutcome::Ops { ops, start },
            Err(error) => {
                if let FragmentOutcome::NoDdl = unreadable {
                    unreadable = FragmentOutcome::Unreadable { error, start };
                }
            }
        }
    }
    unreadable
}

#[cfg(test)]
mod tests;
