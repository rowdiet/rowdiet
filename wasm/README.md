# wasip1 build recipe: libpg_query in a Rust-linked wasm module

The module built with this recipe runs in browsers and on the JVM, including PostgreSQL's
sigsetjmp error path. Each flag in `build-wasip1.sh` was added to fix a concrete build failure.

## Pins

- `wasi-sdk` **33.0** (tarball install; arm64-macos proven — pin per-platform tarballs in CI)
- `pg_query` **= 6.1.1** (PG17 grammar; version-locked to the claimed PG major)
- Rust **stable** (1.96 proven), target `wasm32-wasip1` (`rustup target add wasm32-wasip1`)

## Stub headers (`stub-include/`)

Three tiny, self-documenting headers travel with the build — WASI preview1 lacks them and
libpg_query only needs declarations (or, for `setjmp.h`, a name mapping):

- `netdb.h` — declarations only; libpg_query never resolves names.
- `syslog.h` — macro-discarded; the syslog destination is never enabled.
- `setjmp.h` — maps `sigsetjmp(env, 0)` → `setjmp(env)`; **semantically exact** on WASI (no
  signal masks exist, and PostgreSQL always passes `savemask = 0`). LLVM's wasm SJLJ lowering
  only recognizes the `setjmp`/`longjmp` names.

## The build

`./wasm/build-wasip1.sh` builds with the pinned SDK (override with `WASI_SDK`) and the size-tuned
`wasm` cargo profile; smoke-run the result with `echo '{"sources":[...]}' | node wasm/smoke.mjs`.

Gotchas:

- `pg_query`'s build.rs does **not** rerun when only `BINDGEN_EXTRA_CLANG_ARGS` changes; run
  `cargo clean -p pg_query --profile wasm --target wasm32-wasip1` after that.
- `-fvisibility=default` is required for bindgen to see the symbols.
- EH encoding is **exnref** (`-wasm-use-legacy-eh=false`): all major browsers since 2025 and
  current wasmtime/V8. For an older browser floor, rebuild with legacy EH.
- Measured size: 1.8 MB, 455 KB with gzip.

## Loader contract

- The module imports nine functions of WASI preview 1. It has no files, no input and no environment, so a
  loader answers most of them with an error number: see `loader.js` of the website. The JVM library takes the
  functions of Chicory.
- It is a reactor: call `_initialize` before any `rowdiet_*` export.
- Use an instance for one call. The module frees nothing.
- `rowdiet_lint` returns a packed u64. In JavaScript: `Number(v >> 32n)` and `Number(v & 0xffffffffn)`.
- The memory can grow during a call, which invalidates views: make a fresh `Uint8Array(memory.buffer)`
  after `rowdiet_lint`, before you read the output.
- The parser gives up with a call of `proc_exit`, and an overflow of the stack is an exception of the host.
  Catch both.

## Runtime shape

A library and not a program: `rowdiet_alloc(len) -> ptr` and `rowdiet_lint(ptr, len) -> u64`, with JSON in and text
out, as `crates/rowdiet-wasm/src/lib.rs` describes. The loaders are written by hand, because wasm-bindgen supports
only `wasm32-unknown-unknown`, for which libpg_query cannot be built.
