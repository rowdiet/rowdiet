//! Filesystem conveniences (not compiled for wasm targets — disable the default `fs` feature).

use crate::{Analysis, Config, SqlSource};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

/// All `*.sql` files under `dir` (recursive), each folder in the order of its names. The analysis
/// puts them in the order of their versions.
///
/// Walk policy, kept identical across the CLI and the JVM adapters: dot-prefixed entries are
/// skipped (the explicitly passed root is exempt — only entries found during the walk are
/// filtered); symlinked directories are not entered, so a link cycle cannot duplicate files
/// (a symlinked `*.sql` file is still collected and read through the link).
///
/// # Errors
///
/// Any [`std::fs::read_dir`] / metadata failure during the walk, unchanged, and a directory
/// without `*.sql` files, because a wrong path would otherwise pass forever.
pub fn collect_sql_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    walk(dir, &mut files)?;
    if files.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no .sql files here"));
    }
    Ok(files)
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_cached_key(std::fs::DirEntry::file_name);
    for entry in entries {
        if entry.file_name().as_encoded_bytes().first() == Some(&b'.') {
            continue;
        }
        // file_type() does not follow symlinks, so is_dir() is false for a symlinked directory
        // and the else-branch keeps symlinked files.
        let file_type = entry.file_type()?;
        let path = entry.path();
        if file_type.is_dir() {
            walk(&path, out)?;
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("sql")) {
            out.push(path);
        }
    }
    Ok(())
}

/// Read one file into a [`SqlSource`] named by the path as given. Bytes are decoded lossily
/// (invalid UTF-8 becomes U+FFFD), so encoding damage cannot abort an analysis.
///
/// # Errors
///
/// The underlying [`std::fs::read`] failure, unchanged.
pub fn read_source(path: &Path) -> io::Result<SqlSource> {
    let bytes = std::fs::read(path)?;
    Ok(SqlSource {
        name: path.display().to_string(),
        sql: decode_lossy(bytes),
    })
}

/// UTF-8 decode with U+FFFD replacement, reusing the buffer on the (universal) valid case —
/// `from_utf8_lossy(&bytes).into_owned()` would copy every file byte a second time.
fn decode_lossy(bytes: Vec<u8>) -> String {
    match String::from_utf8(bytes) {
        Ok(sql) => sql,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    }
}

/// The guard for a `#[test]`, or for the moment before the migration runner starts:
/// `assert!(analysis.is_clean(), "{analysis}")`.
///
/// # Errors
///
/// Directory walk and file read failures and a directory without `*.sql` files, each with the path,
/// and those of [`analyze_sources`](crate::analyze_sources).
pub fn analyze_dir(dir: impl AsRef<Path>, config: &Config) -> io::Result<Analysis> {
    let dir = dir.as_ref();
    let at = |path: &Path, error: io::Error| io::Error::new(error.kind(), format!("{}: {error}", path.display()));
    let mut sources = Vec::new();
    for path in collect_sql_files(dir).map_err(|error| at(dir, error))? {
        let bytes = std::fs::read(&path).map_err(|error| at(&path, error))?;
        let name = path.strip_prefix(dir).unwrap_or(&path).display().to_string();
        sources.push(SqlSource {
            name,
            sql: decode_lossy(bytes),
        });
    }
    crate::analyze_sources(&sources, config).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}
