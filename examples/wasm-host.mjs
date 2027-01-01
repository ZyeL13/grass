// Node host for Grass WebAssembly modules (v3.29, full parity).
//
//   grass build --target wasm32 examples/wasm.grass
//   node examples/wasm-host.mjs wasm.wasm [program args...]
//
// The module imports only what the program uses, from `env`;
// this host provides the whole contract: print_*/eprint_string/
// assert_fail/exit_code/fmod, fatal (clean fatal message to
// stderr, exit 1, never returns), format_float/parse_float
// (native float text conversion), and host_call for the
// host-dependent builtins (args/env/files/stdin/clock/sleep/
// exec/HTTP), exchanging JSON text with the native
// {"ok": ...} / {"error": ...} shapes. Print imports add the
// newline, like native `print`. Float formatting reproduces
// the native shortest-round-trip format (float_runtime.c).
//
// Stated limits of this host (the wasm module itself is
// host-independent; another host may do better):
// - Node decodes argv/env before we see them: invalid UTF-8
//   bytes become U+FFFD where native args()/env() read "".
//   Invalid UTF-8 file names in list_dir likewise surface as
//   replacement characters instead of the native error.
// - exec timeout/output caps kill the direct child only;
//   native also kills the process group/descendants.
// - HTTP runs through curl (argv only, never a shell):
//   HTTPS-only, certificate verification on, TLS 1.2+,
//   manual redirects with the native bounds. Error texts
//   for network failures are mapped from curl exit codes to
//   the native messages where they correspond; an unmapped
//   failure reports the curl exit code. The 64 KiB header
//   cap is enforced after curl receives the headers, where
//   native aborts during receipt.
// - errno texts come from a table of the common strerror
//   strings; an unmapped errno reports its code name where
//   native reports the strerror text.
import { spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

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

const wasmPath = process.argv[2];
if (!wasmPath) {
  console.error("usage: node examples/wasm-host.mjs <file.wasm> [program args...]");
  process.exit(2);
}
const programArgs = process.argv.slice(3);

let instance;
const decoder = new TextDecoder();
const encoder = new TextEncoder();
function readString(ptr, len) {
  // Memory may have grown (detaching the old buffer) since
  // the last access: always re-read .buffer.
  return decoder.decode(new Uint8Array(instance.exports.memory.buffer, ptr, len));
}
function writeLengthPrefixed(text) {
  const bytes = encoder.encode(text);
  const ptr = instance.exports.grass_alloc(4 + bytes.length);
  const view = new DataView(instance.exports.memory.buffer);
  view.setUint32(ptr, bytes.length, true);
  new Uint8Array(instance.exports.memory.buffer, ptr + 4, bytes.length).set(bytes);
  return ptr;
}

// ---- native-shaped helpers -------------------------------------------

const STRERROR = {
  EPERM: "Operation not permitted",
  ENOENT: "No such file or directory",
  EIO: "Input/output error",
  EACCES: "Permission denied",
  EEXIST: "File exists",
  ENOTDIR: "Not a directory",
  EISDIR: "Is a directory",
  EINVAL: "Invalid argument",
  ENFILE: "Too many open files in system",
  EMFILE: "Too many open files",
  EFBIG: "File too large",
  ENOSPC: "No space left on device",
  EROFS: "Read-only file system",
  ENAMETOOLONG: "File name too long",
  ENOTEMPTY: "Directory not empty",
  ELOOP: "Too many levels of symbolic links",
  ENOMEM: "Cannot allocate memory",
  EPIPE: "Broken pipe",
  EXDEV: "Invalid cross-device link",
  EBUSY: "Device or resource busy",
  EAGAIN: "Resource temporarily unavailable",
  EINTR: "Interrupted system call",
  ENODEV: "No such device",
  EFAULT: "Bad address",
};
function strerror(err) {
  return STRERROR[err?.code] ?? err?.code ?? "Unknown error";
}
function fail(op, err) {
  return { error: `${op} failed: ${strerror(err)}` };
}
const utf8Strict = new TextDecoder("utf-8", { fatal: true });
function decodeText(bytes) {
  // Valid UTF-8 without NUL, or null (the native rule).
  if (bytes.includes(0)) return null;
  try {
    return utf8Strict.decode(bytes);
  } catch {
    return null;
  }
}
const READ_CAP = 4 * 1024 * 1024;
const WRITE_CAP = 16 * 1024 * 1024;

function readFileOp(p) {
  let fd;
  try {
    fd = fs.openSync(p, fs.constants.O_RDONLY | (fs.constants.O_NONBLOCK ?? 0));
  } catch (err) {
    return fail("read_file", err);
  }
  try {
    if (!fs.fstatSync(fd).isFile()) {
      return { error: "read_file failed: not a regular file" };
    }
    const chunks = [];
    let total = 0;
    const buf = Buffer.alloc(65536);
    for (;;) {
      const n = fs.readSync(fd, buf, 0, buf.length, null);
      if (n === 0) break;
      total += n;
      if (total > READ_CAP) return { error: "file too large (limit 4 MiB)" };
      chunks.push(Buffer.from(buf.subarray(0, n)));
    }
    const text = decodeText(Buffer.concat(chunks));
    if (text === null) return { error: "file is not valid UTF-8 text" };
    return { ok: true, content: text };
  } catch (err) {
    return fail("read_file", err);
  } finally {
    fs.closeSync(fd);
  }
}

function writeFileOp(p, content) {
  const bytes = encoder.encode(content);
  if (bytes.length > WRITE_CAP) return { error: "content too large (limit 16 MiB)" };
  let existing = null;
  try {
    existing = fs.lstatSync(p);
  } catch (err) {
    if (err.code !== "ENOENT") return fail("write_file", err);
  }
  if (existing && !existing.isFile() && !existing.isSymbolicLink()) {
    return { error: "write_file failed: not a regular file" };
  }
  const dir = path.dirname(p);
  const tmp = path.join(dir, `.grass-tmp-${randomBytes(8).toString("hex")}`);
  let fd;
  try {
    fd = fs.openSync(tmp, "wx", 0o600);
    fs.writeSync(fd, bytes);
    fs.fsyncSync(fd);
    if (existing?.isFile()) fs.fchmodSync(fd, existing.mode & 0o777);
    fs.closeSync(fd);
    fd = undefined;
    fs.renameSync(tmp, p);
    // Directory fsync, best effort (native does it too).
    try {
      const dfd = fs.openSync(dir, "r");
      fs.fsyncSync(dfd);
      fs.closeSync(dfd);
    } catch {}
    return { ok: true };
  } catch (err) {
    if (fd !== undefined) fs.closeSync(fd);
    try {
      fs.unlinkSync(tmp);
    } catch {}
    return fail("write_file", err);
  }
}

function appendFileOp(p, content) {
  const bytes = encoder.encode(content);
  if (bytes.length > WRITE_CAP) return { error: "content too large (limit 16 MiB)" };
  let existed = true;
  try {
    const st = fs.lstatSync(p);
    if (st.isSymbolicLink()) return { error: "append_file failed: symlink refused" };
    if (!st.isFile()) return { error: "append_file failed: not a regular file" };
  } catch (err) {
    if (err.code === "ENOENT") existed = false;
    else return fail("append_file", err);
  }
  let fd;
  try {
    const flags =
      fs.constants.O_WRONLY |
      fs.constants.O_CREAT |
      fs.constants.O_APPEND |
      (fs.constants.O_NOFOLLOW ?? 0) |
      (fs.constants.O_NONBLOCK ?? 0);
    fd = fs.openSync(p, flags, 0o600);
    if (!fs.fstatSync(fd).isFile()) {
      return { error: "append_file failed: not a regular file" };
    }
    if (!existed) fs.fchmodSync(fd, 0o600);
    let written = 0;
    while (written < bytes.length) {
      written += fs.writeSync(fd, bytes, written, bytes.length - written, null);
    }
    fs.fsyncSync(fd);
    return { ok: true };
  } catch (err) {
    return fail("append_file", err);
  } finally {
    if (fd !== undefined) fs.closeSync(fd);
  }
}

function listDirOp(p) {
  let names;
  try {
    names = fs.readdirSync(p);
  } catch (err) {
    return fail("list_dir", err);
  }
  if (names.length > 10000) return { error: "list_dir failed: too many entries (limit 10000)" };
  names.sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)));
  return { ok: true, entries: names };
}

function mkdirOp(p) {
  try {
    fs.mkdirSync(p, { mode: 0o777 });
    return { ok: true };
  } catch (err) {
    if (err.code === "EEXIST") {
      try {
        if (fs.statSync(p).isDirectory()) return { ok: true };
      } catch {}
    }
    return fail("mkdir", err);
  }
}

function removeFileOp(p) {
  try {
    if (fs.lstatSync(p).isDirectory()) {
      return { error: "remove_file failed: is a directory" };
    }
  } catch (err) {
    return fail("remove_file", err);
  }
  try {
    fs.unlinkSync(p);
    return { ok: true };
  } catch (err) {
    return fail("remove_file", err);
  }
}

function readStdinOp() {
  const chunks = [];
  let total = 0;
  const buf = Buffer.alloc(65536);
  try {
    for (;;) {
      let n;
      try {
        n = fs.readSync(0, buf, 0, buf.length, null);
      } catch (err) {
        if (err.code === "EAGAIN") continue;
        throw err;
      }
      if (n === 0) break;
      total += n;
      if (total > READ_CAP) return { error: "read_stdin failed: input too large (limit 4 MiB)" };
      chunks.push(Buffer.from(buf.subarray(0, n)));
    }
  } catch (err) {
    return fail("read_stdin", err);
  }
  const text = decodeText(Buffer.concat(chunks));
  if (text === null) return { error: "read_stdin failed: input is not valid UTF-8 text" };
  return { ok: true, content: text };
}

function execOp(cmd, args) {
  const result = spawnSync(cmd, args, {
    shell: false,
    timeout: 30000,
    killSignal: "SIGKILL",
    maxBuffer: READ_CAP + 1,
    stdio: ["ignore", "pipe", "pipe"],
    env: process.env,
    cwd: process.cwd(),
  });
  if (result.error) {
    const code = result.error.code;
    if (code === "ETIMEDOUT") {
      return { error: "exec failed: timed out after 30000 ms" };
    }
    if (code === "ENOBUFS") {
      const which =
        (result.stdout?.length ?? 0) > READ_CAP ? "stdout" : "stderr";
      return { error: `exec failed: ${which} too large (limit 4 MiB)` };
    }
    return { error: `exec failed: ${strerror(result.error)}` };
  }
  if ((result.stdout?.length ?? 0) > READ_CAP) {
    return { error: "exec failed: stdout too large (limit 4 MiB)" };
  }
  if ((result.stderr?.length ?? 0) > READ_CAP) {
    return { error: "exec failed: stderr too large (limit 4 MiB)" };
  }
  const stdout = decodeText(result.stdout ?? Buffer.alloc(0));
  const stderr = decodeText(result.stderr ?? Buffer.alloc(0));
  if (stdout === null || stderr === null) {
    return { error: "exec failed: output is not valid UTF-8 text" };
  }
  let code = result.status;
  if (code === null) {
    const signo = os.constants.signals[result.signal] ?? 0;
    code = 128 + signo;
  }
  return { ok: true, code, stdout, stderr };
}

// ---- HTTP via curl ----------------------------------------------------

function httpOp(method, url, body, headers) {
  // URL/header validation already happened in the module
  // (native messages); re-check the scheme here so this
  // host never follows a downgrade even if asked directly.
  let current = url;
  let curMethod = method;
  let curBody = body;
  const origin = new URL(url);
  const deadline = Date.now() + 30000;
  for (let redirects = 0; ; redirects++) {
    let parsed;
    try {
      parsed = new URL(current);
    } catch {
      return { error: "invalid URL" };
    }
    if (parsed.protocol !== "https:") {
      return {
        error:
          redirects === 0
            ? "plain http:// is not supported (https only)"
            : "redirect to plain http:// refused (https only)",
      };
    }
    const sameOrigin =
      parsed.hostname.toLowerCase() === origin.hostname.toLowerCase() &&
      (parsed.port || "443") === (origin.port || "443");
    const remaining = deadline - Date.now();
    if (remaining <= 0) return { error: "timeout after 30s" };
    const headerFile = path.join(
      os.tmpdir(),
      `.grass-http-h-${randomBytes(8).toString("hex")}`,
    );
    const bodyFile = path.join(
      os.tmpdir(),
      `.grass-http-b-${randomBytes(8).toString("hex")}`,
    );
    const curlArgs = [
      "-q",
      "-sS",
      "--proto",
      "=https",
      "--tlsv1.2",
      "--http1.1",
      "--max-redirs",
      "0",
      "--max-time",
      String(Math.max(1, Math.ceil(remaining / 1000))),
      "--max-filesize",
      String(READ_CAP),
      "-A",
      "grass",
      "-H",
      "Accept: */*",
      "-H",
      "Connection: close",
      "--dump-header",
      headerFile,
      "--output",
      bodyFile,
      "-X",
      curMethod,
    ];
    for (const [name, value] of Object.entries(headers ?? {})) {
      if (
        !sameOrigin &&
        /^(authorization|proxy-authorization)$/i.test(name)
      ) {
        continue;
      }
      curlArgs.push("-H", `${name}: ${value}`);
    }
    if (curBody !== null && curBody !== undefined) {
      curlArgs.push("-H", "Content-Type: application/json");
      curlArgs.push("--data-binary", "@-");
    }
    curlArgs.push("--", current);
    const result = spawnSync("curl", curlArgs, {
      shell: false,
      timeout: remaining + 5000,
      killSignal: "SIGKILL",
      input: curBody ?? undefined,
      maxBuffer: 1024 * 1024,
    });
    let headerText = "";
    let bodyBytes = Buffer.alloc(0);
    try {
      headerText = fs.readFileSync(headerFile, "utf8");
    } catch {}
    try {
      bodyBytes = fs.readFileSync(bodyFile);
    } catch {}
    for (const f of [headerFile, bodyFile]) {
      try {
        fs.unlinkSync(f);
      } catch {}
    }
    if (result.error?.code === "ENOENT") {
      return { error: "curl is not available on this host" };
    }
    if (result.status !== 0) {
      const mapped = {
        3: "invalid URL",
        6: `dns lookup failed for ${parsed.hostname}`,
        7: "connection failed",
        28: "timeout after 30s",
        35: "tls setup failed",
        47: "too many redirects (limit 5)",
        56: "connection lost while reading response",
        60: "tls certificate verification failed",
        63: "response too large (limit 4 MiB)",
      }[result.status];
      return {
        error: mapped ?? `http request failed (curl exit ${result.status})`,
      };
    }
    if (Buffer.byteLength(headerText) > 64 * 1024) {
      return { error: "response headers too large (limit 64 KiB)" };
    }
    // Final header block (curl may dump interim 1xx blocks).
    const blocks = headerText.split(/\r\n\r\n|\n\n/).filter((b) => b.trim());
    const finalBlock = blocks[blocks.length - 1] ?? "";
    const lines = finalBlock.split(/\r\n|\n/);
    const statusMatch = /^HTTP\/[\d.]+ (\d{3})/.exec(lines[0] ?? "");
    if (!statusMatch) return { error: "invalid response from server" };
    const status = Number(statusMatch[1]);
    let location = null;
    let encoding = null;
    for (const line of lines.slice(1)) {
      const colon = line.indexOf(":");
      if (colon === -1) continue;
      const name = line.slice(0, colon).trim().toLowerCase();
      const value = line.slice(colon + 1).trim();
      if (name === "location") location = value;
      if (name === "content-encoding") encoding = value;
    }
    if (encoding !== null && encoding.toLowerCase() !== "identity") {
      return { error: `unsupported content-encoding: ${encoding}` };
    }
    const isRedirect =
      [301, 302, 303, 307, 308].includes(status) && location !== null;
    if (!isRedirect) {
      if (bodyBytes.length > READ_CAP) {
        return { error: "response too large (limit 4 MiB)" };
      }
      const text =
        status === 204 || status === 304 ? "" : decodeText(bodyBytes);
      if (text === null) {
        return { error: "response body is not valid UTF-8 text" };
      }
      return { status, body: text };
    }
    if (redirects >= 5) return { error: "too many redirects (limit 5)" };
    let next;
    try {
      next = new URL(location, current).toString();
    } catch {
      return { error: "invalid redirect location" };
    }
    if (status === 301 || status === 302 || status === 303) {
      curMethod = "GET";
      curBody = null;
    }
    current = next;
  }
}

// ---- host_call dispatch ------------------------------------------------

function hostCall(op, req) {
  switch (op) {
    case "args":
      return { ok: programArgs.map((a) => (a.includes("\0") ? "" : a)) };
    case "env": {
      const name = req.name ?? "";
      if (name === "" || name.includes("=")) return { ok: "" };
      const value = process.env[name];
      if (value === undefined || value.includes("\0")) return { ok: "" };
      return { ok: value };
    }
    case "read_file":
      return readFileOp(req.path);
    case "write_file":
      return writeFileOp(req.path, req.content);
    case "append_file":
      return appendFileOp(req.path, req.content);
    case "list_dir":
      return listDirOp(req.path);
    case "mkdir":
      return mkdirOp(req.path);
    case "remove_file":
      return removeFileOp(req.path);
    case "file_exists": {
      if (!req.path) return { ok: false };
      try {
        fs.statSync(req.path);
        return { ok: true };
      } catch {
        return { ok: false };
      }
    }
    case "read_stdin":
      return readStdinOp();
    case "now_ms":
      return { ok: Date.now() };
    case "sleep_ms": {
      const ms = Math.min(60000, Math.max(0, req.ms ?? 0));
      if (ms > 0) {
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
      }
      return { ok: ms };
    }
    case "exec":
      return execOp(req.cmd, req.args ?? []);
    case "http_get":
      return httpOp("GET", req.url, null, null);
    case "http_post_json":
      return httpOp("POST", req.url, req.body, null);
    case "http_get_h":
      return httpOp("GET", req.url, null, req.headers);
    case "http_post_json_h":
      return httpOp("POST", req.url, req.body, req.headers);
    default:
      return { error: `unknown host operation: ${op}` };
  }
}

const env = {
  print_int: (n) => console.log(n.toString()),
  print_bool: (b) => console.log(b ? "true" : "false"),
  print_float: (x) => console.log(formatFloat(x)),
  print_string: (ptr, len) => console.log(readString(ptr, len)),
  eprint_string: (ptr, len) => {
    console.error(readString(ptr, len));
    return BigInt(len);
  },
  assert_fail: (msgPtr, msgLen, locPtr, locLen) => {
    process.stderr.write(
      `grass: assertion failed at ${readString(locPtr, locLen)}: ${readString(msgPtr, msgLen)}\n`,
    );
    process.exit(1);
  },
  exit_code: (n) => process.exit(Number(n)),
  fmod: (a, b) => a % b,
  // Math (v1.2): host Math.* for transcendentals; round is
  // half away from zero, matching native C round (JS
  // Math.round is half up and differs at negative halves).
  math_pow: (a, b) => Math.pow(a, b),
  math_log: (a) => Math.log(a),
  math_exp: (a) => Math.exp(a),
  math_round: (a) => Math.sign(a) * Math.round(Math.abs(a)),
  math_sin: (a) => Math.sin(a),
  math_cos: (a) => Math.cos(a),
  math_tan: (a) => Math.tan(a),
  math_atan2: (a, b) => Math.atan2(a, b),
  fatal: (ptr, len) => {
    process.stderr.write(readString(ptr, len));
    process.exit(1);
  },
  format_float: (x) => writeLengthPrefixed(formatFloat(x)),
  parse_float: (ptr, len) => Number(readString(ptr, len)),
  host_call: (opPtr, opLen, reqPtr, reqLen) => {
    const op = readString(opPtr, opLen);
    const req = JSON.parse(readString(reqPtr, reqLen));
    return writeLengthPrefixed(JSON.stringify(hostCall(op, req)));
  },
};

// A trap (integer division by zero, stack overflow,
// unreachable) is a program outcome, not a host bug:
// report it as one clean line and exit 1, never a Node
// stacktrace. The same holds for a module that cannot
// be read or instantiated. Grass-level fatals and
// assert failures exit through their imports above and
// never reach this handler.
try {
  const bytes = fs.readFileSync(wasmPath);
  ({ instance } = await WebAssembly.instantiate(bytes, { env }));
  instance.exports.main();
} catch (err) {
  // One line, labelled by whose failure it is: a trap
  // is the program's, a compile/link error is the
  // module's, anything else (unreadable file, host
  // bug) is the host's. The message is flattened and
  // capped so it can never become a stacktrace.
  const raw = err && err.message ? err.message : String(err);
  const message = raw.replace(/\s+/g, " ").trim().slice(0, 500);
  // A stack overflow surfaces as a RangeError, not a
  // RuntimeError, but it is still the program's trap
  // (unbounded recursion), not a host failure.
  const label =
    err instanceof WebAssembly.RuntimeError ||
    (err instanceof RangeError && /call stack/i.test(raw))
      ? "trap"
      : err instanceof WebAssembly.CompileError ||
          err instanceof WebAssembly.LinkError
        ? "module"
        : "host";
  process.stderr.write(`grass: wasm ${label}: ${message}\n`);
  process.exit(1);
}
