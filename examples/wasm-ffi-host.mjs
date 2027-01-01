// Node host for Grass WASM FFI modules (v1.3, section 108).
//
//   grass build --target wasm32 examples/wasm-ffi.grass
//   node examples/wasm-ffi-host.mjs wasm-ffi.wasm
//
// Entry-file `pub fn`s are exported under their bare names.
// The host checks grass_abi_version() (must be 1), reads the
// JSON manifest (grass_abi_manifest_ptr/len) for signatures,
// and converts per type: int <-> BigInt, float <-> Number,
// bool <-> boolean, string <-> JS string, json <-> JS value
// (crossing as JSON text). String/json arguments are copied
// into the module with grass_alloc; results are copied out
// before the arena reset that bounds each call's memory.
// Invalid argument bytes trap; the reason is then readable
// via grass_last_error_ptr/len. Grass fatals inside a call
// arrive through the env.fatal import, thrown here as Error.
import fs from "node:fs";

const bytes = fs.readFileSync(process.argv[2]);
let exports_;
const env = {
  print_int: (v) => console.log(v.toString()),
  print_bool: (v) => console.log(v ? "true" : "false"),
  print_float: (v) => console.log(v),
  print_string: (ptr, len) => console.log(readText(ptr, len)),
  eprint_string: (ptr, len) => console.error(readText(ptr, len)),
  assert_fail: () => { throw new Error("grass: assertion failed"); },
  exit_code: (code) => { throw new Error(`grass: exit_code(${code})`); },
  fmod: (a, b) => a % b,
  math_pow: Math.pow, math_log: Math.log, math_exp: Math.exp,
  math_round: (a) => Math.sign(a) * Math.round(Math.abs(a)),
  math_sin: Math.sin, math_cos: Math.cos, math_tan: Math.tan,
  math_atan2: Math.atan2,
  fatal: (ptr, len) => { throw new Error(readText(ptr, len).trimEnd()); },
  format_float: (x) => writeGrassString(String(x)),
  parse_float: (ptr, len) => Number(readText(ptr, len)),
  host_call: () => { throw new Error("host_call not provided by the FFI host example"); },
};
function readText(ptr, len) {
  return new TextDecoder().decode(new Uint8Array(exports_.memory.buffer, ptr, len));
}
function writeBytes(text) {
  const data = new TextEncoder().encode(text);
  const ptr = exports_.grass_alloc(data.length);
  new Uint8Array(exports_.memory.buffer).set(data, ptr);
  return [ptr, data.length];
}
function writeGrassString(text) {
  const data = new TextEncoder().encode(text);
  const ptr = exports_.grass_alloc(data.length + 4);
  const mem = new DataView(exports_.memory.buffer);
  mem.setInt32(ptr, data.length, true);
  new Uint8Array(exports_.memory.buffer).set(data, ptr + 4);
  return ptr;
}
const { instance } = await WebAssembly.instantiate(bytes, { env });
exports_ = instance.exports;
if (exports_.grass_abi_version() !== 1) {
  throw new Error(`unsupported grass ABI ${exports_.grass_abi_version()}`);
}
const manifest = JSON.parse(readText(
  exports_.grass_abi_manifest_ptr(), exports_.grass_abi_manifest_len()));
console.log("manifest:", JSON.stringify(manifest));
exports_.grass_init();

function call(name, ...args) {
  const sig = manifest.exports.find((e) => e.name === name);
  if (!sig) throw new Error(`no exported function ${name}`);
  const mark = exports_.grass_arena_mark();
  try {
    const flat = [];
    sig.params.forEach((type, i) => {
      const value = args[i];
      if (type === "int") flat.push(BigInt(value));
      else if (type === "float") flat.push(Number(value));
      else if (type === "bool") flat.push(value ? 1 : 0);
      else if (type === "string") flat.push(...writeBytes(String(value)));
      else if (type === "json") flat.push(...writeBytes(JSON.stringify(value)));
    });
    let result;
    try {
      result = exports_[name](...flat);
    } catch (err) {
      const len = exports_.grass_last_error_len();
      if (len > 0) throw new Error(readText(exports_.grass_last_error_ptr(), len));
      throw err;
    }
    if (sig.returns === "int") return result;
    if (sig.returns === "float") return result;
    if (sig.returns === "bool") return result !== 0;
    const [ptr, len] = result;
    const text = readText(ptr, len);
    return sig.returns === "json" ? JSON.parse(text) : text;
  } finally {
    if (mark) exports_.grass_arena_reset(mark);
  }
}

console.log("calculate_damage(100, 20) =", call("calculate_damage", 100, 20).toString());
console.log("greet(zyel) =", call("greet", "zyel"));
console.log("scale(4) =", call("scale", 4));
console.log("is_adult(20) =", call("is_adult", 20));
console.log("bump({count:41}) =", JSON.stringify(call("bump", { count: 41 })));
for (let i = 0; i < 10000; i++) call("greet", "bounded memory");
console.log("memory bytes after 10000 calls:", exports_.memory.buffer.byteLength);
