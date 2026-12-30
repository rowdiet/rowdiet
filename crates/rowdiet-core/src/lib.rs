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
#[doc(hidden)]
pub mod extract;
#[cfg(feature = "pg-exact")]
#[doc(hidden)]
pub mod extract_pgq;
mod fold;
#[cfg(feature = "fs")]
pub mod fs;
#[doc(hidden)]
pub mod layout;
pub mod render;
mod report;
mod series;
#[doc(hidden)]
pub mod split;
mod version;

pub use catalog::{AssumedKind, parse_assume_spec};
pub use fold::{Note, NoteKind, Origin};
pub use layout::{Align, ColumnKind, Tier};
pub use report::{Analysis, Checked, ColumnReport, Finding, OrderStats, TableReport};
pub use version::Version;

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
    /// Storage assumptions for type names the analyzer cannot resolve from DDL (extension types).
    pub assume: BTreeMap<String, AssumedKind>,
}

/// One SQL input, typically a migration file.
#[derive(Debug, Clone)]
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
}

/// Which parser produces the `DdlOp` stream. Both feed the identical fold/layout/report pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ParserBackend {
    /// Pure-Rust sqlparser (the wasm-bindgen-compatible path).
    #[cfg_attr(not(feature = "pg-exact"), default)]
    #[cfg_attr(feature = "pg-exact", allow(dead_code, reason = "the tests compare both parsers"))]
    Sqlparser,
    /// The real PostgreSQL 17 grammar via libpg_query (native / wasip1 targets only).
    #[cfg(feature = "pg-exact")]
    #[default]
    PgExact,
}

/// Analyze migrations. Each source is one, and those with a version in their name are replayed in the
/// order of the versions. The others come behind them, in the given order.
///
/// The feature `pg-exact` reads the SQL with the parser of PostgreSQL 17. Without it the parser is
/// sqlparser, which builds without a C compiler and cannot read some statements.
///
/// # Errors
///
/// When [`Config::after`] cannot work: no migration can come after it, because the newest one is older
/// or none has a version, or two folders use the same version. Also when a source has a NUL character,
/// which is what is left of UTF-16. Statements that fail to parse are notes in the analysis.
pub fn analyze_sources(sources: &[SqlSource], config: &Config) -> Result<Analysis, Error> {
    analyze_sources_with(ParserBackend::default(), sources, config)
}

pub(crate) fn analyze_sources_with(
    backend: ParserBackend,
    sources: &[SqlSource],
    config: &Config,
) -> Result<Analysis, Error> {
    if let Some(source) = sources.iter().find(|source| source.sql.contains('\0')) {
        return Err(Error(format!("{} is no UTF-8 text", source.name)));
    }
    let series = Series::of(sources);
    if let Some(after) = &config.after {
        series.can_start_after(after)?;
    }
    let mut folder = fold::Folder::new(config.assume.clone());
    let mut checked = 0;
    for migration in &series.migrations {
        let new = match (&config.after, &migration.version) {
            (Some(after), Some(version)) => version > after,
            (Some(_), None) => false,
            (None, _) => true,
        };
        checked += usize::from(new);
        folder.start_migration(new);
        replay(backend, &mut folder, migration.source);
        folder.end_migration();
    }
    let folded = folder.finish();
    let warned = folded.warned.clone();
    let mut analysis = Analysis::of(folded, checked, config.after.clone());
    if series.has_one_sequence() {
        let findings = analysis.findings.iter().map(|finding| &finding.origin.source);
        let versions = findings.chain(&warned).filter_map(|source| Version::of_path(source));
        analysis.clean_after = versions.max();
    }
    Ok(analysis)
}

/// A statement without any of these words changes no table.
const DDL: [&str; 3] = ["create", "alter", "drop"];

fn replay(backend: ParserBackend, folder: &mut fold::Folder, source: &SqlSource) {
    for statement in split::split(&source.sql) {
        let origin = Origin {
            source: source.name.clone(),
            line: statement.line,
        };
        if is_do_statement(&statement.text) {
            scan_do_block(backend, folder, &statement, &origin);
            continue;
        }
        // A migration can hold megabytes of rows, so an INSERT goes without a parse.
        if split::find_words(&statement.text, &DDL).next().is_none() {
            if let Some((start, uses)) = extract::used_by_position(&statement.text) {
                folder.used_by_position(&uses, &origin.behind(&statement.text[..start]));
            }
            continue;
        }
        match extract_with(backend, &statement.text) {
            Ok(ops) => folder.apply(ops, &origin, statement.ignored),
            Err(error) => folder.skipped(&origin, &error, extract::sniff(&statement.text), statement.ignored),
        }
    }
}

fn extract_with(backend: ParserBackend, text: &str) -> Result<Vec<extract::DdlOp>, String> {
    match backend {
        ParserBackend::Sqlparser => extract::extract(&extract::preprocessed(text)),
        #[cfg(feature = "pg-exact")]
        ParserBackend::PgExact => extract_pgq::extract(text),
    }
}

fn is_do_statement(text: &str) -> bool {
    text.split_whitespace()
        .next()
        .is_some_and(|w| w.eq_ignore_ascii_case("do"))
}

/// Best-effort scan of a `DO $$ … $$` body: its DDL is folded as if it ran, whatever the plpgsql
/// around it says.
fn scan_do_block(backend: ParserBackend, folder: &mut fold::Folder, statement: &split::RawStatement, origin: &Origin) {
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
        match scan_fragment(backend, &fragment.text) {
            FragmentOutcome::NoDdl => {
                if let Some((start, uses)) = extract::used_by_position(&fragment.text) {
                    folder.used_by_position(&uses, &at(start));
                }
            }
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
fn scan_fragment(backend: ParserBackend, fragment: &str) -> FragmentOutcome {
    // Each attempt parses the rest of the fragment, so without a limit the time is quadratic in the
    // number of keywords: a hostile body with 8,000 of them took 45 s.
    const MAX_PARSE_ATTEMPTS: usize = 32;
    let mut unreadable = FragmentOutcome::NoDdl;
    for start in split::find_words(fragment, &DDL).take(MAX_PARSE_ATTEMPTS) {
        match extract_with(backend, &fragment[start..]) {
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
