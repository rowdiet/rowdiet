//! rowdiet CLI implementation, shared by the `rowdiet` binary and the `cargo-rowdiet`
//! cargo-subcommand shim (`cargo rowdiet ...`). Not a library API — programmatic users
//! (embedding the analysis, writing adapters) want [`rowdiet_core`] instead.

use clap::{Parser, ValueEnum};
use rowdiet_core::{Analysis, Config, SqlSource, Version, analyze_sources, fs as core_fs, parse_assume_spec, render};
use std::collections::BTreeSet;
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
    let sources = gather_sources(&cli.paths)?;
    let mut analysis = analyze_sources(&sources, &config).map_err(|error| error.to_string())?;
    if format == Format::Github {
        name_from_checkout_root(&mut analysis);
    }
    match format {
        Format::Text => print(&(render::text(&analysis) + &start_hint(&analysis)))?,
        Format::Github => print(&(render::github(&analysis) + &start_hint(&analysis)))?,
        Format::Json => print(&(json(&analysis)? + "\n"))?,
    }
    Ok(analysis)
}

fn start_hint(analysis: &Analysis) -> String {
    match &analysis.clean_after {
        Some(version) => {
            format!("If these migrations have run in production already, leave them out: --after {version}\n")
        }
        None => String::new(),
    }
}

fn print(report: &str) -> Result<(), String> {
    match std::io::stdout().write_all(report.as_bytes()) {
        // `rowdiet … | head` closes the pipe early.
        Err(error) if error.kind() != ErrorKind::BrokenPipe => Err(format!("cannot write the report: {error}")),
        _ => Ok(()),
    }
}

fn json(analysis: &Analysis) -> Result<String, String> {
    let value = serde_json::json!({
        "rowdiet": env!("CARGO_PKG_VERSION"),
        "analysis": serde_json::to_value(analysis).map_err(|e| e.to_string())?,
    });
    // `##` only occurs inside strings, where `\u0023` decodes back to the same character.
    serde_json::to_string_pretty(&value)
        .map(|s| s.replace("##", "#\\u0023"))
        .map_err(|e| e.to_string())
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
            let mut sql = String::new();
            std::io::stdin()
                .read_to_string(&mut sql)
                .map_err(|e| format!("stdin: {e}"))?;
            // Behind a pipe this means that the command in front of it has failed.
            if sql.trim().is_empty() {
                return Err("stdin is empty".to_string());
            }
            sources.push(SqlSource::new("<stdin>", sql));
            continue;
        }
        let path = Path::new(raw);
        let mut files = match path.is_dir() {
            true => core_fs::collect_sql_files(path).map_err(|e| format!("{raw}: {e}"))?,
            false => vec![path.to_path_buf()],
        };
        files.retain(&mut is_new);
        sources.append(&mut read_files(files)?);
    }
    Ok(sources)
}

/// Read a directory's collected files, in order. Reading is the CLI's second-largest wall-time
/// block after parsing and parallelizes cleanly — but only so far: past four workers the
/// syscall path contends instead of scaling (measured on macOS/APFS), hence the fixed cap.
/// Results and the first-error-wins failure message are in file order either way.
fn read_files(files: Vec<PathBuf>) -> Result<Vec<SqlSource>, String> {
    let format_err = |file: &Path, e: std::io::Error| format!("{}: {e}", file.display());
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(4)
        .min(files.len());
    if workers < 2 {
        return files
            .iter()
            .map(|file| core_fs::read_source(file).map_err(|e| format_err(file, e)))
            .collect();
    }
    let chunk = files.len().div_ceil(workers);
    let results: Vec<std::io::Result<SqlSource>> = std::thread::scope(|scope| {
        let readers: Vec<_> = files
            .chunks(chunk)
            .map(|part| scope.spawn(move || part.iter().map(|file| core_fs::read_source(file)).collect::<Vec<_>>()))
            .collect();
        readers
            .into_iter()
            .flat_map(|reader| reader.join().expect("reader thread panicked"))
            .collect()
    });
    files
        .iter()
        .zip(results)
        .map(|(file, result)| result.map_err(|e| format_err(file, e)))
        .collect()
}
