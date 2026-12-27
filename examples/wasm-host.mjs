// Node host for Grass WebAssembly modules (v3.20).
//
//   grass build --target wasm32 examples/wasm.grass
//   node examples/wasm-host.mjs wasm.wasm
//
// The module imports only what the program uses, from `env`;
// this host provides the whole contract. Print imports add the
// newline, like native `print`. Float formatting reproduces the
// native shortest-round-trip format (float_runtime.c): shortest
// precision that parses back to the same f64, fixed notation for
// ordinary magnitudes, signed at-least-two-digit exponent
// outside them, integer-valued floats carry `.0`.
import { readFileSync } from "node:fs";

function formatFloat(x) {
  if (Number.isNaN(x)) return "nan";
  if (!Number.isFinite(x)) return x < 0 ? "-inf" : "inf";
  if (x === 0) return Object.is(x, -0) ? "-0.0" : "0.0";
  let text = "";
  for (let p = 1; p <= 17; p++) {
    text = x.toPrecision(p);
    if (Number(text) === x) break;
  }
  const eAt = text.indexOf("e");
  if (eAt === -1) {
    // Fixed notation; strip the trailing zeros %g would drop.
    if (text.includes(".")) text = text.replace(/0+$/, "").replace(/\.$/, "");
    return text.includes(".") ? text : text + ".0";
  }
  const exponent = Number(text.slice(eAt + 1));
  let mantissa = text.slice(0, eAt);
  if (mantissa.includes(".")) {
    mantissa = mantissa.replace(/0+$/, "").replace(/\.$/, "");
  }
  if (exponent < -4 || exponent >= 16) {
    const sign = exponent < 0 ? "-" : "+";
    const digits = String(Math.abs(exponent)).padStart(2, "0");
    return `${mantissa}e${sign}${digits}`;
  }
  // Ordinary magnitude in scientific dress: expand to fixed.
  const negative = mantissa.startsWith("-");
  const digits = mantissa.replace("-", "").replace(".", "");
  const point = exponent + 1;
  let out = negative ? "-" : "";
  if (point <= 0) {
    out += "0." + "0".repeat(-point) + digits;
  } else if (point >= digits.length) {
    out += digits + "0".repeat(point - digits.length) + ".0";
  } else {
    out += digits.slice(0, point) + "." + digits.slice(point);
  }
  return out;
}

const path = process.argv[2];
if (!path) {
  console.error("usage: node examples/wasm-host.mjs <file.wasm>");
  process.exit(2);
}

let instance;
const decoder = new TextDecoder();
function readString(ptr, len) {
  return decoder.decode(new Uint8Array(instance.exports.memory.buffer, ptr, len));
}

const env = {
  print_int: (n) => console.log(n.toString()),
  print_bool: (b) => console.log(b ? "true" : "false"),
  print_float: (x) => console.log(formatFloat(x)),
  print_string: (ptr, len) => console.log(readString(ptr, len)),
  eprint_string: (ptr, len) => console.error(readString(ptr, len)),
  assert_fail: (msgPtr, msgLen, locPtr, locLen) => {
    throw new Error(
      `assertion failed at ${readString(locPtr, locLen)}: ${readString(msgPtr, msgLen)}`,
    );
  },
  exit_code: (n) => process.exit(Number(n)),
  fmod: (a, b) => a % b,
};

const bytes = readFileSync(path);
({ instance } = await WebAssembly.instantiate(bytes, { env }));
instance.exports.main();
