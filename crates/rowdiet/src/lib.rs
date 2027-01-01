//! rowdiet CLI implementation, shared by the `rowdiet` binary and the `cargo-rowdiet`
//! cargo-subcommand shim (`cargo rowdiet ...`). Not a library API — programmatic users
//! (embedding the analysis, writing adapters) want [`rowdiet_core`] instead.

use clap::{Parser, ValueEnum};
use rowdiet_core::{
    Analysis, Config, Error, Fixed, SqlSource, Version, analyze_sources, fix_sources, fs as core_fs, parse_assume_spec,
    render,
};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;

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
    /// Check only the migrations after this version; the others have run already ('none' if none has run)
    #[arg(long, value_name = "VERSION", overrides_with = "after")]
    after: Option<HasRun>,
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

/// The migrations that have run in production.
#[derive(Clone)]
enum HasRun {
    Nothing,
    UpTo(Version),
}

impl FromStr for HasRun {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        match text {
            "none" => Ok(Self::Nothing),
            version => version.parse().map(Self::UpTo),
        }
    }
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
        after: match &cli.after {
            Some(HasRun::UpTo(version)) => Some(version.clone()),
            Some(HasRun::Nothing) | None => None,
        },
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
    let (mut analysis, hints) = if cli.fix {
        let fixed = fix(&sources, &config)?;
        let by_hand = render::by_hand(&fixed).to_string();
        (fixed.analysis, by_hand)
    } else {
        let analysis = analyze_sources(&sources, &config).map_err(|error| error.to_string())?;
        let mut hints = render::start_hint(&analysis, "--after {}");
        if !has_stream(cli) {
            hints += &render::fix_hint(&analysis, "--fix --after {}");
        }
        (analysis, hints)
    };
    if format == Format::Github {
        name_from_checkout_root(&mut analysis);
    }
    match format {
        Format::Text => print(&(render::text(&analysis) + &hints))?,
        Format::Github => print(&(render::github(&analysis) + &hints))?,
        Format::Json => print(&json(&analysis))?,
    }
    Ok(analysis)
}

/// A folder also holds the migrations that have run, and only `--after` tells which ones these are.
fn guard_fix(cli: &Cli) -> Result<(), String> {
    let problem = if has_stream(cli) {
        "--fix changes files, so it cannot take stdin or a pipe"
    } else if has_folder(cli) && cli.after.is_none() {
        "--fix on a folder needs --after N, where N is the newest version that has run in production, or 'none' if none \
         has. Without versions, name only the files that have not run: --fix sees only these."
    } else {
        return Ok(());
    };
    Err(problem.to_string())
}

fn has_folder(cli: &Cli) -> bool {
    cli.paths.iter().any(|path| Path::new(path).is_dir())
}

fn has_stream(cli: &Cli) -> bool {
    let is_pipe = |path: &Path| path.exists() && !path.is_file() && !path.is_dir();
    cli.paths.iter().any(|path| path == "-" || is_pipe(Path::new(path)))
}

fn fix(sources: &[SqlSource], config: &Config) -> Result<Fixed, String> {
    let fixed = fix_sources(sources, config).map_err(|error| error.to_string())?;
    write_changes(sources, &fixed.sources)?;
    // The files are fixed even when nobody reads the messages.
    let _ = std::io::stderr().write_all(render::edits(&fixed).as_bytes());
    Ok(fixed)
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
