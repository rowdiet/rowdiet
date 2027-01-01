//! wasip1 reactor module: JSON in, strings out, behind a minimal C ABI.
//!
//! Built as a *reactor* (cdylib, no `_start`): a host calls `_initialize` before any `rowdiet_*` export.
//!
//! ABI, for one call per instance. The module frees nothing, because a new instance costs a host next to
//! nothing and an instance that gave up is not to be used again:
//! - `rowdiet_alloc(len) -> ptr` — allocate an input buffer, write UTF-8 JSON into it.
//! - `rowdiet_lint(ptr, len) -> u64` — analyze; returns `(out_ptr << 32) | out_len` (a wasm32
//!   contract — pointers are 32-bit there; JS receives a BigInt: `Number(v >> 32n)` /
//!   `Number(v & 0xffffffffn)`).
//!
//! Loader gotcha: re-derive views from `memory.buffer` AFTER `rowdiet_lint` returns
//! (the parser may grow memory).
//!
//! Input JSON: `{"sources": [{"name": "V1__x.sql", "sql": "..."}], "assume": ["ean13=fixed:8:d"],
//! "after": "133", "after_setting": "after = {}", "fix_command": "fix --after={}", "fix_after": "141"}`,
//! where only `sources` is required.
//! - `after_setting` spells `after` for the user: with it, the report says how to leave out the migrations that
//!   have run already.
//! - `fix_command` is what the user types to get the edits: with it, the report of a check names this command when
//!   a finding has an edit. The `{}` stands for the `fix_after` of that run.
//! - `fix_after` first makes the edits in the migrations after this version, or in all of them with `none`. The
//!   rest of the output is about the migrations with these edits. It cannot be older than `after`, and each source
//!   needs a name of its own.
//!
//! The output is UTF-8 text with NUL characters between its parts, so a host can split it and needs no JSON
//! reader:
//! 1. the result: `clean`, `warnings`, `findings` or `error`. The check fails with the last two.
//! 2. the report to print. After an error it says what went wrong, and there are no other parts.
//! 3. the workflow commands for GitHub Actions, one per line.
//! 4. the analysis as JSON: `{"rowdiet": "<version>", "analysis": {...}}`.
//!
//! With `fix_after` there are more parts:
//! 5. the edits to print, or nothing when there is none.
//! 6. the name of a source that has changed, and 7. its new text. So it goes on for each of them. The host
//!    writes them, when nothing else has changed the files in the meantime.

use rowdiet_core::{
    Analysis, Config, Fixed, SqlSource, Version, analyze_sources, fix_sources, parse_assume_spec, render,
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    sources: Vec<SqlSource>,
    #[serde(default)]
    assume: Vec<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    after_setting: Option<String>,
    #[serde(default)]
    fix_command: Option<String>,
    #[serde(default)]
    fix_after: Option<String>,
}

/// Input and output are those of the crate doc. Every failure (malformed input, a bad assume spec, a
/// wrong `after`) comes back as `error` and nothing panics, so the ABI needs no separate error channel.
fn lint(input: &str) -> String {
    match analyze(input) {
        Ok(parts) => parts.join("\0"),
        Err(message) => format!("error\0{}", render::escape_text(&message)),
    }
}

fn analyze(input: &str) -> Result<Vec<String>, String> {
    let input: Input = serde_json::from_str(input).map_err(|e| format!("bad input JSON: {e}"))?;
    let config = Config {
        after: input.after.as_deref().map(version).transpose()?,
        assume: input
            .assume
            .iter()
            .map(|spec| parse_assume_spec(spec).map_err(|e| e.to_string()))
            .collect::<Result<_, _>>()?,
    };
    let fixed = match &input.fix_after {
        Some(has_run) => Some(fix(&input.sources, &config, has_run)?),
        None => None,
    };
    let sources = fixed.as_ref().map_or(&input.sources, |fixed| &fixed.sources);
    let analysis = analyze_sources(sources, &config).map_err(|e| e.to_string())?;
    let result = match (analysis.findings.is_empty(), analysis.is_clean()) {
        (false, _) => "findings",
        (true, false) => "warnings",
        (true, true) => "clean",
    };
    let mut report = render::text(&analysis);
    if let Some(fixed) = &fixed {
        report += &what_is_left(fixed, &analysis, input.after_setting.as_deref());
    } else {
        if let Some(setting) = &input.after_setting {
            report += &render::start_hint(&analysis, setting);
        }
        if let Some(command) = &input.fix_command {
            report += &render::fix_hint(&analysis, command);
        }
    }
    let json = serde_json::json!({
        "rowdiet": env!("CARGO_PKG_VERSION"),
        "analysis": analysis,
    });
    let mut parts = vec![
        result.to_string(),
        report,
        render::commands(&analysis),
        json.to_string(),
    ];
    if let Some(fixed) = fixed {
        parts.push(render::edits(&fixed));
        let pairs = input.sources.iter().zip(fixed.sources);
        let changed = pairs.filter(|(read, fixed)| read.sql != fixed.sql);
        parts.extend(changed.flat_map(|(_, fixed)| [fixed.name, fixed.sql]));
    }
    Ok(parts)
}

fn version(text: &str) -> Result<Version, String> {
    text.parse().map_err(|e: rowdiet_core::Error| e.to_string())
}

/// Makes the edits in the migrations that have not run. `config` can begin at an older one, because a build sets its
/// `after` once.
fn fix(sources: &[SqlSource], config: &Config, has_run: &str) -> Result<Fixed, String> {
    let after = match has_run {
        "none" => None,
        newest => Some(version(newest)?),
    };
    if let (true, Some(start)) = (after < config.after, &config.after) {
        return Err(format!(
            "`after` says that the migrations up to {start} have run, so the edits cannot begin before that"
        ));
    }
    let assume = config.assume.clone();
    fix_sources(sources, &Config { after, assume }).map_err(|e| e.to_string())
}

/// What the edits have left, and why. The check can begin at an older migration than they do.
fn what_is_left(fixed: &Fixed, check: &Analysis, setting: Option<&str>) -> String {
    let mut left = String::new();
    if let Some(newest) = &fixed.analysis.after
        && check.findings.len() > fixed.analysis.findings.len()
    {
        left += &format!(
            "The migrations up to {newest} and files without a version count as run, so rowdiet has left them alone.\n"
        );
        if let Some(setting) = setting {
            let setting = setting.replace("{}", &newest.to_string());
            left += &format!("If they have run in production, leave them out of the check, too: {setting}\n");
        }
    }
    left + render::by_hand(fixed)
}

/// Allocate a zero-filled `len`-byte input buffer for the host to write UTF-8 JSON into.
#[unsafe(no_mangle)]
pub extern "C" fn rowdiet_alloc(len: usize) -> *mut u8 {
    Box::into_raw(vec![0u8; len].into_boxed_slice()).cast::<u8>()
}

/// # Safety
/// `ptr..ptr+len` must be a live, initialized buffer in this module's memory (the ABI
/// contract); anything else is host error.
unsafe fn lint_raw(ptr: *const u8, len: usize) -> (*mut u8, usize) {
    let input = unsafe { std::slice::from_raw_parts(ptr, len) };
    let output = lint(&String::from_utf8_lossy(input)).into_bytes().into_boxed_slice();
    let out_len = output.len();
    (Box::into_raw(output).cast::<u8>(), out_len)
}

/// High 32 bits = pointer, low 32 = length. Meaningful on wasm32 only (pointers fit in 32 bits);
/// native callers use [`lint_raw`].
fn pack(ptr: u32, len: u32) -> u64 {
    (u64::from(ptr) << 32) | u64::from(len)
}

/// # Safety
/// Same contract as [`lint_raw`]: the host passes a live buffer previously obtained from
/// `rowdiet_alloc` and filled with the input JSON.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rowdiet_lint(ptr: *const u8, len: usize) -> u64 {
    let (out_ptr, out_len) = unsafe { lint_raw(ptr, len) };
    pack(out_ptr as usize as u32, out_len as u32)
}

#[cfg(test)]
mod tests;
