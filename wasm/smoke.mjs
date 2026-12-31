// Runs the built module: the input of `rowdiet_lint` from stdin, the parts of its output to stdout, one below the
// other. Needs Node 25 or later, for the exceptions of the module.
import { readFileSync } from "node:fs";
import { WASI } from "node:wasi";

const file = new URL("../target/wasm32-wasip1/wasm/rowdiet_wasm.wasm", import.meta.url);
const wasi = new WASI({ version: "preview1" });
const { instance } = await WebAssembly.instantiate(readFileSync(file), wasi.getImportObject());
wasi.initialize(instance);
const { memory, rowdiet_alloc, rowdiet_lint } = instance.exports;
const input = readFileSync(0);
const at = rowdiet_alloc(input.length);
new Uint8Array(memory.buffer).set(input, at);
const out = rowdiet_lint(at, input.length);
const parts = Buffer.from(memory.buffer, Number(out >> 32n), Number(out & 0xffffffffn));
console.log(parts.toString().replaceAll("\0", "\n"));
