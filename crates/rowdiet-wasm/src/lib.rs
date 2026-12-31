//! wasip1 reactor module: JSON in, four strings out, behind a minimal C ABI.
//!
//! Built as a *reactor* (cdylib, no `_start`): hosts must instantiate through the WASI shim's
//! `initialize()` path — never `start()` — and call `_initialize` (when exported) before any
//! `rowdiet_*` export.
//!
//! ABI (v1):
//! - `rowdiet_alloc(len) -> ptr` — allocate an input buffer, write UTF-8 JSON into it.
//! - `rowdiet_lint(ptr, len) -> u64` — analyze; returns `(out_ptr << 32) | out_len` (a wasm32
//!   contract — pointers are 32-bit there; JS receives a BigInt: `Number(v >> 32n)` /
//!   `Number(v & 0xffffffffn)`). The input buffer is NOT consumed.
//! - `rowdiet_free(ptr, len)` — free either buffer: the input (its alloc len) and the output
//!   (`out_len`).
//!
//! Loader gotchas: re-derive views from `memory.buffer` AFTER `rowdiet_lint` returns
//! (the parser may grow memory); wrap export calls in try/catch for the shim's `WASIProcExit`.
//!
//! Input JSON: `{"sources": [{"name": "V1__x.sql", "sql": "..."}], "assume": ["ean13=fixed:8:d"],
//! "after": "133", "after_setting": "after = {}"}`, where only `sources` is required. `after_setting`
//! spells `after` for the user: with it, the report ends with the way to leave out the migrations that
//! have run already.
//!
//! The output is UTF-8 text with NUL characters between its parts, so a host can split it and needs no JSON
//! reader:
//! 1. the result: `clean`, `warnings`, `findings` or `error`. The check fails with the last two.
//! 2. the report to print. After an error it says what went wrong, and there are no other parts.
//! 3. the workflow commands for GitHub Actions, one per line.
//! 4. the analysis as JSON: `{"rowdiet": "<version>", "analysis": {...}}`.

use rowdiet_core::{Config, SqlSource, Version, analyze_sources, parse_assume_spec, render};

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
}

/// Input and output are those of the crate doc. Every failure (malformed input, a bad assume spec, a
/// wrong `after`) comes back as `error` and nothing panics, so the ABI needs no separate error channel.
pub fn lint(input: &str) -> String {
    match analyze(input) {
        Ok(parts) => parts.join("\0"),
        Err(message) => format!("error\0{}", render::escape_text(&message)),
    }
}

fn analyze(input: &str) -> Result<[String; 4], String> {
    let input: Input = serde_json::from_str(input).map_err(|e| format!("bad input JSON: {e}"))?;
    let config = Config {
        after: match &input.after {
            Some(version) => Some(version.parse::<Version>().map_err(|e| e.to_string())?),
            None => None,
        },
        assume: input
            .assume
            .iter()
            .map(|spec| parse_assume_spec(spec).map_err(|e| e.to_string()))
            .collect::<Result<_, _>>()?,
    };
    let analysis = analyze_sources(&input.sources, &config).map_err(|e| e.to_string())?;
    let result = match (analysis.findings.is_empty(), analysis.is_clean()) {
        (false, _) => "findings",
        (true, false) => "warnings",
        (true, true) => "clean",
    };
    let start_hint = match &input.after_setting {
        Some(setting) => render::start_hint(&analysis, setting),
        None => String::new(),
    };
    let json = serde_json::json!({
        "rowdiet": env!("CARGO_PKG_VERSION"),
        "analysis": analysis,
    });
    Ok([
        result.to_string(),
        render::text(&analysis) + &start_hint,
        render::commands(&analysis),
        json.to_string(),
    ])
}

/// Allocate a zero-filled `len`-byte input buffer for the host to write UTF-8 JSON into.
/// [`rowdiet_lint`] does not consume it — release it with [`rowdiet_free`] and the same `len`.
#[unsafe(no_mangle)]
pub extern "C" fn rowdiet_alloc(len: usize) -> *mut u8 {
    Box::into_raw(vec![0u8; len].into_boxed_slice()).cast::<u8>()
}

/// Callers must pass a pointer previously returned by this module together with the exact length
/// it was created with (alloc len for inputs, `out_len` for lint outputs).
#[unsafe(no_mangle)]
pub extern "C" fn rowdiet_free(ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    // Reconstructs the exact boxed slice produced by rowdiet_alloc / rowdiet_lint.
    unsafe { drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len))) };
}

/// Free the returned buffer with `rowdiet_free(out_ptr, out_len)`.
///
/// # Safety
/// `ptr..ptr+len` must be a live, initialized buffer in this module's memory (the ABI
/// contract); anything else is host error.
pub unsafe fn lint_raw(ptr: *const u8, len: usize) -> (*mut u8, usize) {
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
