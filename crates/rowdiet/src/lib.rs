//! rowdiet CLI implementation, shared by the `rowdiet` binary and the `cargo-rowdiet`
//! cargo-subcommand shim (`cargo rowdiet ...`). Not a library API — programmatic users
//! (embedding the analysis, writing adapters) want [`rowdiet_core`] instead.

use clap::{Parser, ValueEnum};
use rowdiet_core::{
    Analysis, Config, Finding, SqlSource, Version, analyze_sources, fs as core_fs, parse_assume_spec, render,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "rowdiet",
    version,
    about = "Finds the columns that a Postgres migration puts in a wasteful order (no database needed)",
    after_help = "To keep a column order, add a comment to the statement: -- rowdiet:ignore <reason>\n\n\
                  Exit code: 0 when no column should move, 1 when columns should move, 2 when the check cannot run."
)]
struct Cli {
    /// SQL files, folders with SQL files, or '-' for stdin; read in the order of their versions
    #[arg(required = true)]
    paths: Vec<String>,
    /// Check only the migrations after this version; the others have run already
    #[arg(long, value_name = "VERSION")]
    after: Option<Version>,
    /// Make the edits in the files; a folder needs --after for it, because what has run must not change
    #[arg(long)]
    fix: bool,
    /// Output format [default: github in GitHub Actions, text elsewhere]
    #[arg(long, value_enum)]
    format: Option<Format>,
    /// Describe an unknown type: NAME=varlena:ALIGN or NAME=fixed:LEN:ALIGN (align c|s|i|d); repeatable
    #[arg(long = "assume-type", value_name = "SPEC")]
    assume_type: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    Text,
    Json,
    Github,
}

/// Options of 0.1 without a successor of the same name.
const REMOVED: [&str; 8] = [
    "--accept",
    "--baseline",
    "--fail-on-degraded",
    "--fail-over",
    "--parser",
    "--rows",
    "--suggest",
    "--update-baseline",
];

/// Run the CLI on `args` (argv\[0\] included, as from [`std::env::args`]). Exit code 0: nothing to
/// change; 1: some columns should move; 2: setup errors (bad paths, bad flags, a wrong `--after`).
/// `--help` and `--version` exit the process from inside clap.
pub fn cli_main(args: impl IntoIterator<Item = String>) -> ExitCode {
    let args: Vec<String> = args.into_iter().collect();
    let flags = args.iter().filter_map(|arg| arg.split('=').next());
    let removed: Vec<&str> = flags.filter(|flag| REMOVED.contains(flag)).collect();
    let result = match removed.is_empty() {
        false => Err(format!(
            "gone since version 0.2: {}, see https://github.com/rowdiet/rowdiet#upgrade-from-01",
            removed.join(", ")
        )),
        true => match Cli::try_parse_from(args) {
            Ok(cli) => run(&cli),
            Err(error) if error.use_stderr() => {
                // The message quotes the argument, and a file name can hold line breaks.
                for line in error.to_string().lines() {
                    eprintln!("{}", render::escape_text(line));
                }
                return ExitCode::from(2);
            }
            Err(help) => help.exit(),
        },
    };
    match result {
        Ok(analysis) if analysis.findings.is_empty() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::from(1),
        Err(message) => {
            eprintln!("rowdiet: {}", render::escape_text(&message));
            ExitCode::from(2)
        }
    }
}

fn run(cli: &Cli) -> Result<Analysis, String> {
    let in_actions = std::env::var("GITHUB_ACTIONS").is_ok_and(|value| value == "true");
    let format = cli
        .format
        .unwrap_or(if in_actions { Format::Github } else { Format::Text });
    let config = Config {
        after: cli.after.clone(),
        assume: cli
            .assume_type
            .iter()
            .map(|spec| parse_assume_spec(spec).map_err(|e| format!("--{e}")))
            .collect::<Result<_, _>>()?,
    };
    if cli.fix {
        guard_fix(cli)?;
    }
    let sources = gather_sources(&cli.paths)?;
    let mut analysis = analyze(&sources, &config)?;
    if cli.fix {
        analysis = fix(analysis, &sources, &config)?;
    }
    if format == Format::Github {
        name_from_checkout_root(&mut analysis);
    }
    let hints = render::start_hint(&analysis, "--after {}") + &fix_hint(cli, &analysis);
    match format {
        Format::Text => print(&(render::text(&analysis) + &hints))?,
        Format::Github => print(&(render::github(&analysis) + &hints))?,
        Format::Json => print(&json(&analysis))?,
    }
    Ok(analysis)
}

fn analyze(sources: &[SqlSource], config: &Config) -> Result<Analysis, String> {
    analyze_sources(sources, config).map_err(|error| error.to_string())
}

/// What `--fix` needs when nobody has chosen the files: only `--after` tells then which migrations have run.
const AFTER_WHAT_HAS_RUN: &str = "--after N, where N is the newest version that has run in production. If there is \
                                  none, name all files that have not run, and no others: --fix sees only these.";

fn guard_fix(cli: &Cli) -> Result<(), String> {
    if has_stream(cli) {
        return Err("--fix changes files, so it cannot take stdin or a pipe".to_string());
    }
    match has_folder(cli) && cli.after.is_none() {
        true => Err(format!("--fix on a folder needs {AFTER_WHAT_HAS_RUN}")),
        false => Ok(()),
    }
}

fn has_folder(cli: &Cli) -> bool {
    cli.paths.iter().any(|path| Path::new(path).is_dir())
}

fn has_stream(cli: &Cli) -> bool {
    let is_pipe = |path: &Path| path.exists() && !path.is_file() && !path.is_dir();
    cli.paths.iter().any(|path| path == "-" || is_pipe(Path::new(path)))
}

/// Makes the edits in the files, and returns what is left.
fn fix(mut analysis: Analysis, sources: &[SqlSource], config: &Config) -> Result<Analysis, String> {
    let mut fixed = sources.to_vec();
    let mut messages = Vec::new();
    // A statement gets one edit at a time, and an edit can ask for another one when a later migration changes the
    // table. No table is known to go in circles, and the limit is there in case one does. A table that a hundred later
    // migrations change can need another run.
    for _ in 0..100 {
        let made = make_edits(&mut fixed, &analysis.findings);
        if made.is_empty() {
            break;
        }
        messages.extend(made);
        analysis = analyze(&fixed, config)?;
    }
    write_changes(sources, &fixed)?;
    if !messages.is_empty() {
        let other_code = "Code in other places that uses these columns by position (INSERT without column names, \
                          SELECT *) needs the new order.";
        messages.push(other_code.to_string());
    }
    for message in messages {
        // The files are fixed even when nobody reads the messages.
        let _ = writeln!(std::io::stderr(), "{}", render::escape_text(&message));
    }
    Ok(analysis)
}

/// Makes the edits in the sources, and describes each one.
fn make_edits(sources: &mut [SqlSource], findings: &[Finding]) -> Vec<String> {
    let texts = sources.iter_mut().map(|source| (source.name.as_str(), &mut source.sql));
    let mut texts: BTreeMap<&str, &mut String> = texts.collect();
    let mut made = Vec::new();
    for finding in findings {
        if let (Some(edit), Some(sql)) = (&finding.edit, texts.get_mut(finding.origin.source.as_str())) {
            sql.replace_range(edit.byte_start..edit.byte_end, &edit.text);
            made.push(format!("fixed {}: {}", finding.origin, finding.fix));
        }
    }
    made
}

/// Writes the sources that differ from those that were read. No file changes when one of them cannot.
fn write_changes(read: &[SqlSource], fixed: &[SqlSource]) -> Result<(), String> {
    let open = |name: &str| File::options().read(true).write(true).open(name);
    let changed = || read.iter().zip(fixed).filter(|(read, fixed)| read.sql != fixed.sql);
    for (SqlSource { name, sql, .. }, _) in changed() {
        let mut now = String::new();
        let problem = match open(name).and_then(|mut file| file.read_to_string(&mut now)) {
            Ok(_) if now == *sql => continue,
            Ok(_) => "it has changed since the check".to_string(),
            Err(error) => error.to_string(),
        };
        return Err(format!("{name}: {problem}, so --fix has written nothing"));
    }
    let mut names = Vec::new();
    for (_, SqlSource { name, sql, .. }) in changed() {
        names.push(name.as_str());
        // The length is the same as before, so a full disk leaves no empty file behind.
        let written = open(name).and_then(|mut file| file.write_all(sql.as_bytes()));
        written.map_err(|error| format!("{name}: {error}. Check what --fix has changed: {}", names.join(", ")))?;
    }
    Ok(())
}

/// What `--fix` can do about the findings.
fn fix_hint(cli: &Cli, analysis: &Analysis) -> String {
    let has_edits = analysis.findings.iter().any(|finding| finding.edit.is_some());
    if cli.fix && !analysis.findings.is_empty() {
        "What is left needs an edit by hand: something uses the columns by position, a comment, a comma or a second \
         column of the same name is in the way, several statements add them, or they stand in a DO block, in a CREATE \
         SCHEMA or in a file that is not UTF-8.\n"
            .to_string()
    } else if cli.fix || has_stream(cli) || !has_edits {
        String::new()
    } else if has_folder(cli) || cli.paths.len() > 1 {
        // A shell names all files in the place of a `*`.
        format!("To let rowdiet make the edits: --fix {AFTER_WHAT_HAS_RUN}\n")
    } else {
        // A Liquibase file has the old changesets in front of the new ones.
        "To let rowdiet make the edits, if nothing in this file has run in production: --fix\n".to_string()
    }
}

fn print(report: &str) -> Result<(), String> {
    match std::io::stdout().write_all(report.as_bytes()) {
        // `rowdiet … | head` closes the pipe early.
        Err(error) if error.kind() != ErrorKind::BrokenPipe => Err(format!("cannot write the report: {error}")),
        _ => Ok(()),
    }
}

fn json(analysis: &Analysis) -> String {
    let value = serde_json::json!({ "rowdiet": env!("CARGO_PKG_VERSION"), "analysis": analysis });
    // `##` only occurs inside strings, where `\u0023` decodes back to the same character.
    format!("{value:#}\n").replace("##", "#\\u0023")
}

/// GitHub finds the file of an annotation by its path in the repository, while the paths on the
/// command line start at the working directory.
fn name_from_checkout_root(analysis: &mut Analysis) {
    let Some(root) = std::env::var_os("GITHUB_WORKSPACE").and_then(|root| std::fs::canonicalize(root).ok()) else {
        return;
    };
    let findings = analysis.findings.iter_mut().map(|finding| &mut finding.origin);
    let notes = analysis.notes.iter_mut().map(|note| &mut note.origin);
    for origin in findings.chain(notes) {
        let path = std::fs::canonicalize(&origin.source).ok();
        if let Some(in_checkout) = path.as_deref().and_then(|path| path.strip_prefix(&root).ok()) {
            origin.source = in_checkout.display().to_string();
        }
    }
}

fn gather_sources(paths: &[String]) -> Result<Vec<SqlSource>, String> {
    let mut sources = Vec::new();
    // A shell expands `db/**` to the folders and to the files in them.
    let mut seen = BTreeSet::new();
    let mut is_new = |file: &PathBuf| seen.insert(std::fs::canonicalize(file).unwrap_or_else(|_| file.clone()));
    for raw in paths {
        if raw == "-" {
            let mut sql = Vec::new();
            std::io::stdin()
                .read_to_end(&mut sql)
                .map_err(|e| format!("stdin: {e}"))?;
            let source = SqlSource::from_bytes("<stdin>", sql);
            // Behind a pipe this means that the command in front of it has failed.
            if source.sql.trim().is_empty() {
                return Err("stdin is empty".to_string());
            }
            sources.push(source);
            continue;
        }
        let path = Path::new(raw);
        let mut files = match path.is_dir() {
            true => core_fs::collect_sql_files(path).map_err(|e| format!("{raw}: {e}"))?,
            false => vec![path.to_path_buf()],
        };
        files.retain(&mut is_new);
        for file in files {
            sources.push(core_fs::read_source(&file).map_err(|e| format!("{}: {e}", file.display()))?);
        }
    }
    Ok(sources)
}

#[cfg(test)]
mod tests;
