//! `grassc` — the Grass compiler core.
//!
//! Usage:
//!   grassc compile <input.grass> -o <output> [--diagnostics-json]
//!     [--target native|wasm32]  (wasm32: full parity, wasm.rs)
//!   grassc deps <input.grass>  (JSON list of merged files, CP8)
//!   grassc diagnose <input.grass>  (source on stdin, JSON
//!     diagnostics on stdout; read-only check, v3.17 LSP-lite)
//!   grassc --version
//!   grassc --help
//!
//! The compiler does one job: source file in, native executable out
//! (or, with `--target wasm32`, a WebAssembly module for the
//! whole language in wasm.rs).
//! It never talks to the network, never spawns a server, and never
//! asks the user anything — the Go CLI (`grass`) owns all interaction.
//! Errors are reported as diagnostics (file, line, message) and the
//! process exits non-zero; on success it exits 0 and stays quiet
//! (or prints an empty diagnostics list in JSON mode).

mod ast;
mod codegen;
mod diag;
mod ir;
mod lexer;
mod rc;
mod runtime_cache;
mod types;
mod wasm;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use diag::{emit, Diagnostic};

const VERSION: &str = "1.4.0";

fn usage() -> String {
    format!(
        "grassc {VERSION} — Grass compiler core (v1.4.0, WASM full parity + VSCode LSP client + visibility modules + C runtime object cache + doc generator + namespace modules + VSCode extension + watch + REPL + wasm32 target + maps + JSON + HTTP + usable pack + error ergonomics + JSON construction + local imports + pinned packages + floats + assert + exec + clone/json_del + diagnose + reference counting)\n\
         \n\
         Usage:\n\
         \x20 grassc compile <input.grass> -o <output> [--diagnostics-json] [--target native|wasm32]\n\
         \x20 grassc deps <input.grass>  (JSON list of merged files)\n\
         \x20 grassc diagnose <input.grass>  (source on stdin, JSON diagnostics; read-only)\n\
         \x20 grassc --version\n\
         \x20 grassc --help\n\
         \n\
         grammar (untyped functions, let/mut, arrays, maps, push/for, block functions):\n\
         \x20 fn square(x) => x * x     # a function: no types, one expression\n\
         \x20 fn main() {{\n\
         \x20     x := 40 + 2            # declare mutable (64-bit integer; 1.5 / 1e3 are f64 floats)\n\
         \x20     let y = 7              # declare immutable\n\
         \x20     print(square(x))       # call a function, print its result\n\
         \x20     if x >= 42 {{\n\
         \x20         print(\"yes\")\n\
         \x20     }} else {{\n\
         \x20         print(\"no\")\n\
         \x20     }}\n\
         \x20     s := if x == 42 {{ \"ok\" }} else {{ \"meh\" }}  # if as a value\n\
         \x20     a := [5, 2, 8]         # an array; the compiler frees it\n\
         \x20     print(a[0] + len(a))   # indexing is bounds-checked\n\
         \x20     m := {{\"ana\": 10}}       # a map: string keys, one value type\n\
         \x20     m[\"budi\"] = 7          # insert or update; has/del test/remove\n\
         \x20     while x > 0 {{ x = x - 1 }}  # '=' assigns to a mutable variable\n\
         \x20 }}\n"
    )
}

/// Output target: native executable (default) or a
/// WebAssembly module (wasm.rs, full parity since v3.29).
/// The front half — load, typecheck — is shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Native,
    Wasm32,
}

/// Where the intermediate object file goes for a given output.
///
/// The object file is a hidden, uniquely-named temp file in the same
/// directory as the output — NEVER `<stem>.o` derived from the output
/// name. The old code did exactly that (`set_extension("o")`), which
/// meant `grass build -o hello.o` linked the executable and then
/// deleted it again, and a failed link deleted a pre-existing user
/// `<stem>.o` (audit F2). With a unique temp name neither can happen:
/// the object path can never equal the output path, and no file the
/// user owns is ever overwritten or removed by the compiler.
fn object_path_for(output: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stem = output
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "grass".to_string());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".{}.grassc-{}-{}-{}.o",
        stem,
        std::process::id(),
        nanos,
        n
    ))
}

/// Compile one file. Returns the diagnostics on failure, or () on
/// success. The object file lives in a unique temp file next to the
/// output (see `object_path_for`) and is removed afterwards — the user
/// asked for an executable, not litter.
#[cfg(test)]
fn compile_file(
    input: &Path,
    output: &Path,
    as_json: bool,
) -> Result<Vec<rc::Decision>, Vec<Diagnostic>> {
    compile_file_with(
        input,
        output,
        as_json,
        rc::Mode::Auto,
        rc::Policy::default(),
    )
}

/// Read a whole file bounded (v3.8.1): open non-blocking so
/// a FIFO cannot hang the open, fstat the open handle and
/// reject anything that is not a regular file (a symlink to
/// /dev/zero reports len 0 in metadata, then reads forever),
/// and read at most cap+1 bytes so a file that grows between
/// stat and read still hits the cap. Every compiler/CLI file
/// read goes through this shape; the C runtime read_file
/// already did (O_NONBLOCK + S_ISREG + cap+1).
fn read_bounded_regular(path: &Path, cap: u64) -> Result<String, String> {
    use std::io::Read;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NONBLOCK = 0o4000 on Linux/Android.
        opts.custom_flags(0o4000);
    }
    let mut file = opts.open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!(
            "'{}' is not a regular file (refusing to read a device, pipe or directory as source)",
            path.display()
        ));
    }
    if meta.len() > cap {
        return Err(format!(
            "file too large: {} bytes (limit {} bytes)",
            meta.len(),
            cap
        ));
    }
    let mut buf = Vec::new();
    file.by_ref()
        .take(cap + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > cap {
        return Err(format!(
            "file too large: over {} bytes (limit {} bytes)",
            cap, cap
        ));
    }
    String::from_utf8(buf).map_err(|e| e.to_string())
}

/// Parse `grass.policy`: `key = "value"` lines, `#` comments.
/// Unknown keys/values are errors, never silently ignored — a
/// policy the compiler does not understand must not look applied.
fn parse_policy(path: &Path) -> Result<rc::Policy, Vec<Diagnostic>> {
    let display = path.display().to_string();
    let mut policy = rc::Policy::default();
    let text = match read_bounded_regular(path, 1024 * 1024) {
        Ok(text) => text,
        // An explicitly named policy file that does not exist is
        // an error, not silently no policy (audit SEC6-7). The Go
        // CLI only passes --policy when the file exists.
        Err(e) => {
            return Err(vec![Diagnostic::new(
                &display,
                1,
                1,
                format!("cannot read policy file: {}", e),
            )])
        }
    };
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let err = |msg: String| vec![Diagnostic::new(&display, i + 1, 1, msg)];
        let Some((key, value)) = line.split_once('=') else {
            return Err(err(format!(
                "policy line is not `key = \"value\"`: '{}'",
                raw.trim()
            )));
        };
        let value = value.trim().trim_matches('"');
        match key.trim() {
            "ambiguous-ownership" => {
                if policy.ambiguous_ownership.is_some() {
                    return Err(err(
                        "duplicate policy key 'ambiguous-ownership' (keep one line)".to_string(),
                    ));
                }
                policy.ambiguous_ownership = Some(match value {
                    "leak" => rc::Strategy::Leak,
                    "clone" => rc::Strategy::Clone,
                    "reject" => rc::Strategy::Reject,
                    other => {
                        return Err(err(format!(
                            "ambiguous-ownership must be \"leak\", \"clone\" or \"reject\" (got \"{}\")",
                            other
                        )))
                    }
                });
            }
            other => {
                return Err(err(format!("unknown policy key '{}'", other)));
            }
        }
    }
    Ok(policy)
}

/// Local-first package registry (v3.19, BUILD-REPORT
/// §81): `import "math"` / `import "math@1.0.0"`
/// resolves ONLY through a package pin in the nearest
/// grass.lock at or above the importing file's
/// directory. The compiler never consults a registry
/// index and never touches the network at compile
/// time; `grass add` (Go CLI) is the one place a local
/// registry is read, and it writes the pin. Before a
/// pinned file is merged its sha256 and byte count
/// must match the pin, so changed package content is
/// a compile error, not a silent substitution.
fn valid_package_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().enumerate().all(|(i, c)| {
            c.is_ascii_lowercase() || (i > 0 && (c.is_ascii_digit() || c == b'-' || c == b'_'))
        })
}

fn valid_package_version(v: &str) -> bool {
    if v.is_empty() || v.len() > 64 {
        return false;
    }
    let mut core = v;
    if let Some(i) = core.find('+') {
        if !valid_version_suffix(&core[i + 1..]) {
            return false;
        }
        core = &core[..i];
    }
    if let Some(i) = core.find('-') {
        if !valid_version_suffix(&core[i + 1..]) {
            return false;
        }
        core = &core[..i];
    }
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|c| c.is_ascii_digit()))
}

fn valid_version_suffix(s: &str) -> bool {
    !s.is_empty()
        && s.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

/// A bare import is a package import when it is a valid
/// package name, optionally with an exact @version.
/// Anything with a slash or a .grass suffix stays a
/// local file import (CP3).
fn parse_package_import(path: &str) -> Option<(String, Option<String>)> {
    if path.contains('/') || path.contains('\\') || path.ends_with(".grass") {
        return None;
    }
    match path.split_once('@') {
        Some((name, version)) if valid_package_name(name) && valid_package_version(version) => {
            Some((name.to_string(), Some(version.to_string())))
        }
        None if valid_package_name(path) => Some((path.to_string(), None)),
        _ => None,
    }
}

struct PackagePin {
    name: String,
    version: String,
    path: String,
    sha256: String,
    bytes: u64,
}

/// Minimal strict JSON reader for grass.lock: bounded
/// input (the caller caps it at 1 MiB), bounded
/// nesting, duplicate object keys rejected. The
/// compiler has no JSON dependency and a lockfile is
/// the only JSON it must read; anything malformed is
/// an error naming the lock, never a guess.
enum LockJson {
    Null,
    Bool,
    Num(String),
    Str(String),
    Arr(Vec<LockJson>),
    Obj(Vec<(String, LockJson)>),
}

struct LockJsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> LockJsonParser<'a> {
    fn ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Result<u8, String> {
        self.ws();
        self.bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| "unexpected end of JSON".to_string())
    }

    fn value(&mut self, depth: usize) -> Result<LockJson, String> {
        if depth > 32 {
            return Err("JSON nested too deeply".to_string());
        }
        match self.peek()? {
            b'{' => {
                self.pos += 1;
                let mut pairs: Vec<(String, LockJson)> = Vec::new();
                if self.peek()? == b'}' {
                    self.pos += 1;
                    return Ok(LockJson::Obj(pairs));
                }
                loop {
                    let key = match self.value(depth + 1)? {
                        LockJson::Str(s) => s,
                        _ => return Err("object key is not a string".to_string()),
                    };
                    if pairs.iter().any(|(k, _)| *k == key) {
                        return Err(format!("duplicate key {key:?}"));
                    }
                    if self.peek()? != b':' {
                        return Err("expected ':' in object".to_string());
                    }
                    self.pos += 1;
                    let val = self.value(depth + 1)?;
                    pairs.push((key, val));
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b'}' => {
                            self.pos += 1;
                            return Ok(LockJson::Obj(pairs));
                        }
                        _ => return Err("expected ',' or '}' in object".to_string()),
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                if self.peek()? == b']' {
                    self.pos += 1;
                    return Ok(LockJson::Arr(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    if items.len() > 4096 {
                        return Err("JSON array too large".to_string());
                    }
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b']' => {
                            self.pos += 1;
                            return Ok(LockJson::Arr(items));
                        }
                        _ => return Err("expected ',' or ']' in array".to_string()),
                    }
                }
            }
            b'"' => Ok(LockJson::Str(self.string()?)),
            b't' => self.literal("true", LockJson::Bool),
            b'f' => self.literal("false", LockJson::Bool),
            b'n' => self.literal("null", LockJson::Null),
            b'-' | b'0'..=b'9' => {
                let start = self.pos;
                while self.pos < self.bytes.len()
                    && matches!(
                        self.bytes[self.pos],
                        b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'
                    )
                {
                    self.pos += 1;
                }
                let text = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| "bad number".to_string())?;
                // Reject shapes JSON forbids (leading
                // zeros, bare '.', empty exponent) by
                // requiring a plain integer or a float
                // Rust parses AND that round-trips the
                // JSON grammar checks below.
                if !valid_json_number(text) {
                    return Err(format!("bad number {text:?}"));
                }
                Ok(LockJson::Num(text.to_string()))
            }
            c => Err(format!("unexpected byte {c} in JSON")),
        }
    }

    fn literal(&mut self, word: &str, value: LockJson) -> Result<LockJson, String> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(format!("bad literal, expected {word}"))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        // Caller peeked the opening quote.
        self.pos += 1;
        let mut out = String::new();
        loop {
            let c = *self
                .bytes
                .get(self.pos)
                .ok_or_else(|| "unterminated string".to_string())?;
            self.pos += 1;
            match c {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = *self
                        .bytes
                        .get(self.pos)
                        .ok_or_else(|| "unterminated escape".to_string())?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let cp = self.hex4()?;
                            if (0xD800..0xDC00).contains(&cp) {
                                // High surrogate: a low
                                // surrogate must follow.
                                if self.bytes[self.pos..].starts_with(b"\\u") {
                                    self.pos += 2;
                                    let lo = self.hex4()?;
                                    if !(0xDC00..0xE000).contains(&lo) {
                                        return Err("bad surrogate pair".to_string());
                                    }
                                    let combined = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                    out.push(
                                        char::from_u32(combined)
                                            .ok_or_else(|| "bad unicode escape".to_string())?,
                                    );
                                } else {
                                    return Err("unpaired surrogate".to_string());
                                }
                            } else {
                                out.push(
                                    char::from_u32(cp)
                                        .ok_or_else(|| "bad unicode escape".to_string())?,
                                );
                            }
                        }
                        _ => return Err("bad escape in string".to_string()),
                    }
                }
                0x00..=0x1F => return Err("control character in string".to_string()),
                _ => {
                    // Copy one UTF-8 scalar; the input
                    // was already validated as UTF-8 by
                    // read_bounded_regular.
                    let start = self.pos - 1;
                    let mut end = self.pos;
                    while end < self.bytes.len() && (self.bytes[end] & 0xC0) == 0x80 {
                        end += 1;
                    }
                    out.push_str(
                        std::str::from_utf8(&self.bytes[start..end])
                            .map_err(|_| "bad UTF-8 in string".to_string())?,
                    );
                    self.pos = end;
                }
            }
            if out.len() > 64 * 1024 {
                return Err("string too large".to_string());
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let text = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| "bad unicode escape".to_string())?;
        let text = std::str::from_utf8(text).map_err(|_| "bad unicode escape".to_string())?;
        let value = u32::from_str_radix(text, 16).map_err(|_| "bad unicode escape".to_string())?;
        self.pos += 4;
        Ok(value)
    }
}

fn valid_json_number(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    if i < bytes.len() && bytes[i] == b'-' {
        i += 1;
    }
    if i >= bytes.len() {
        return false;
    }
    if bytes[i] == b'0' {
        i += 1;
    } else if bytes[i].is_ascii_digit() {
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    } else {
        return false;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == bytes.len()
}

fn lock_obj(value: &LockJson) -> Option<&[(String, LockJson)]> {
    match value {
        LockJson::Obj(pairs) => Some(pairs),
        _ => None,
    }
}

fn lock_field<'a>(pairs: &'a [(String, LockJson)], key: &str) -> Option<&'a LockJson> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn lock_str(value: Option<&LockJson>) -> Option<&str> {
    match value {
        Some(LockJson::Str(s)) => Some(s),
        _ => None,
    }
}

/// Parse the package pins out of one grass.lock text.
/// Strict like the Go side: version 1 or 2, known
/// top-level keys only, pins fully validated, one
/// version per name.
fn parse_lock_packages(text: &str, lock_display: &str) -> Result<Vec<PackagePin>, String> {
    let bad = |msg: String| format!("{lock_display} is not a valid lockfile: {msg}");
    let mut parser = LockJsonParser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    let root = parser.value(0).map_err(&bad)?;
    parser.ws();
    if parser.pos != text.len() {
        return Err(bad("trailing data after the JSON value".to_string()));
    }
    let pairs = lock_obj(&root).ok_or_else(|| bad("top level is not an object".to_string()))?;
    for (key, _) in pairs {
        if !matches!(key.as_str(), "version" | "entry" | "files" | "packages") {
            return Err(bad(format!("unknown key {key:?}")));
        }
    }
    let version = match lock_field(pairs, "version") {
        Some(LockJson::Num(n)) => n.parse::<i64>().map_err(|_| bad("bad version".into()))?,
        _ => return Err(bad("missing version".to_string())),
    };
    if version != 1 && version != 2 {
        return Err(format!(
            "{lock_display} has lockfile version {version}, this grass understands versions 1 and 2"
        ));
    }
    let mut pins = Vec::new();
    if let Some(packages) = lock_field(pairs, "packages") {
        if version == 1 {
            return Err(bad(
                "version 1 cannot carry package pins (re-run grass add)".to_string(),
            ));
        }
        let items = match packages {
            LockJson::Arr(items) => items,
            _ => return Err(bad("packages is not an array".to_string())),
        };
        if items.len() > 1024 {
            return Err(bad("too many package pins (limit 1024)".to_string()));
        }
        for item in items {
            let fields =
                lock_obj(item).ok_or_else(|| bad("package pin is not an object".into()))?;
            for (key, _) in fields {
                if !matches!(
                    key.as_str(),
                    "name" | "version" | "path" | "sha256" | "bytes"
                ) {
                    return Err(bad(format!("unknown package pin key {key:?}")));
                }
            }
            let name = lock_str(lock_field(fields, "name"))
                .ok_or_else(|| bad("package pin missing name".into()))?;
            let pin_version = lock_str(lock_field(fields, "version"))
                .ok_or_else(|| bad("package pin missing version".into()))?;
            let path = lock_str(lock_field(fields, "path"))
                .ok_or_else(|| bad("package pin missing path".into()))?;
            let sha256 = lock_str(lock_field(fields, "sha256"))
                .ok_or_else(|| bad("package pin missing sha256".into()))?;
            let bytes = match lock_field(fields, "bytes") {
                Some(LockJson::Num(n)) => {
                    n.parse::<u64>().map_err(|_| bad("bad pin bytes".into()))?
                }
                _ => return Err(bad("package pin missing bytes".to_string())),
            };
            if !valid_package_name(name)
                || !valid_package_version(pin_version)
                || path.is_empty()
                || !path.ends_with(".grass")
                || sha256.len() != 64
                || !sha256
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            {
                return Err(bad(format!(
                    "malformed package pin {name:?}@{pin_version:?}"
                )));
            }
            if pins.iter().any(|p: &PackagePin| p.name == name) {
                return Err(bad(format!(
                    "package {name:?} pinned twice (one version per name)"
                )));
            }
            pins.push(PackagePin {
                name: name.to_string(),
                version: pin_version.to_string(),
                path: path.to_string(),
                sha256: sha256.to_string(),
                bytes,
            });
        }
    }
    Ok(pins)
}

/// Resolve a package import through the nearest
/// grass.lock at or above `importing_dir`. The first
/// lock found decides: a malformed lock, a missing
/// pin, or a version mismatch is an error there, not
/// a reason to keep searching upward into a parent
/// project. No lock at all is the unpinned error.
/// Nothing here reads a registry or the network.
fn resolve_package_import(
    name: &str,
    want_version: Option<&str>,
    importing_dir: &Path,
) -> Result<(PathBuf, PackagePin), String> {
    let start = if importing_dir.is_absolute() {
        importing_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(importing_dir))
            .unwrap_or_else(|_| importing_dir.to_path_buf())
    };
    let mut dir: Option<&Path> = Some(&start);
    while let Some(current) = dir {
        let lock_path = current.join("grass.lock");
        if std::fs::symlink_metadata(&lock_path).is_ok() {
            let display = lock_path.display().to_string();
            let text = read_bounded_regular(&lock_path, 1024 * 1024)
                .map_err(|e| format!("cannot read {display}: {e}"))?;
            let pins = parse_lock_packages(&text, &display)?;
            let pin = pins.into_iter().find(|p| p.name == name).ok_or_else(|| {
                format!(
                    "package '{name}' is not pinned in {display} (run: grass add {name}@<version>; packages resolve only through grass.lock, never the network)"
                )
            })?;
            if let Some(want) = want_version {
                if pin.version != want {
                    return Err(format!(
                        "import \"{name}@{want}\" but {display} pins {name}@{} (run: grass add {name}@{want}, or import \"{name}\")",
                        pin.version
                    ));
                }
            }
            let raw = Path::new(&pin.path);
            let resolved = if raw.is_absolute() {
                raw.to_path_buf()
            } else {
                current.join(raw)
            };
            return Ok((resolved, pin));
        }
        dir = current.parent();
    }
    Err(format!(
        "package '{name}' is not pinned: no grass.lock found at or above {} (run: grass add {name}@<version>; packages resolve only through grass.lock, never the network)",
        start.display()
    ))
}

fn verify_package_pin(pin: &PackagePin, source: &str, display: &str) -> Result<(), String> {
    let actual = sha256_hex(source.as_bytes());
    if actual != pin.sha256 || source.len() as u64 != pin.bytes {
        return Err(format!(
            "package '{}@{}' ({}) does not match its grass.lock pin (pinned sha256 {}, file {}); review the change, then re-run grass add {}@{}",
            pin.name, pin.version, display, pin.sha256, actual, pin.name, pin.version
        ));
    }
    Ok(())
}

/// SHA-256 (FIPS 180-4), hand-rolled in runtime_cache.rs
/// (shared with the C runtime object cache): the compiler
/// has no crypto dependency and needs exactly this to verify
/// package pins. Pinned by known-answer tests.
fn sha256_hex(data: &[u8]) -> String {
    runtime_cache::sha256_hex(data)
}

#[cfg(test)]
fn compile_file_with(
    input: &Path,
    output: &Path,
    as_json: bool,
    mode: rc::Mode,
    policy: rc::Policy,
) -> Result<Vec<rc::Decision>, Vec<Diagnostic>> {
    compile_file_target(input, output, as_json, mode, policy, Target::Native)
}

fn compile_file_target(
    input: &Path,
    output: &Path,
    as_json: bool,
    mode: rc::Mode,
    policy: rc::Policy,
    target: Target,
) -> Result<Vec<rc::Decision>, Vec<Diagnostic>> {
    // The pipeline recurses over the AST/HIR/IR tree. The parser
    // caps nesting at 256 (audit RC-1), but debug-build frames at
    // that depth overflow a default 2-8 MB stack, so compile on a
    // thread with a large stack; the cap, not the stack, is the
    // limit that produces the diagnostic.
    let input = input.to_path_buf();
    let output = output.to_path_buf();
    let work = move || compile_file_inner(&input, &output, as_json, mode, policy, target);
    match std::thread::Builder::new()
        .name("grassc-compile".to_string())
        .stack_size(256 * 1024 * 1024)
        .spawn(work)
    {
        Ok(handle) => match handle.join() {
            Ok(result) => result,
            Err(_) => Err(vec![Diagnostic::new(
                "",
                0,
                0,
                "internal error: compiler thread panicked",
            )]),
        },
        Err(_) => Err(vec![Diagnostic::new(
            "",
            0,
            0,
            "internal error: could not start compiler thread",
        )]),
    }
}

/// Import bounds (v3.8, CP3): a module graph is local files
/// on a phone, so depth, file count and bytes are capped and
/// every cap is a clean diagnostic, never a stack overflow
/// or an unbounded read.
const MAX_IMPORT_DEPTH: usize = 16;
const MAX_MODULE_FILES: usize = 64;
const MAX_MODULE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// One import edge after resolution to a loaded file
/// (v3.24): `alias` is `Some` for a namespaced import
/// (`import "lib.grass" as lib`), `None` for the flat
/// merge (v3.8).
struct LoadedImport {
    path: String,
    alias: Option<String>,
    alias_line: usize,
    alias_column: usize,
    target: usize,
}

/// One loaded source file (v3.24): the entry file is
/// index 0, every imported file gets the next index at
/// first visit. A file is loaded once however it is
/// reached — flat, namespaced under one or more aliases,
/// or both (diamond dedupe, as before) — and its
/// functions keep one identity: module functions are
/// mangled `grass.mod.<index>.<name>`, a shape no user
/// identifier can spell (identifiers contain no `.`), so
/// mangling can never collide with a user function or
/// with the compiler's own `grass.*` helpers.
struct LoadedFile {
    display: String,
    functions: Vec<ast::FnDef>,
    imports: Vec<LoadedImport>,
}

fn mangled_name(file_index: usize, name: &str) -> String {
    format!("grass.mod.{}.{}", file_index, name)
}

/// The name a file's own function answers to after
/// resolution: entry functions keep their source name
/// (entry-only programs are byte-identical to before),
/// module functions are mangled per file (v3.24).
fn resolved_name(file_index: usize, name: &str) -> String {
    if file_index == 0 {
        name.to_string()
    } else {
        mangled_name(file_index, name)
    }
}

/// Visibility (v3.27): a file that marks any function
/// `pub fn` exports only those; a file with no `pub` at
/// all is legacy and exports everything, exactly as
/// before v3.27, so existing modules keep working
/// untouched. A private function is still callable
/// inside its own file, never collides with another
/// file's functions, and shadows a same-named exported
/// import inside its own file only.
fn is_exported(file: &LoadedFile, func: &ast::FnDef) -> bool {
    func.is_pub || !file.functions.iter().any(|f| f.is_pub)
}

fn is_private(file: &LoadedFile, func: &ast::FnDef) -> bool {
    !is_exported(file, func)
}

struct Loader {
    /// Canonical path -> loaded-file index (diamond
    /// imports load once, so their functions are defined
    /// once, under whichever forms reach them).
    visited: std::collections::HashMap<PathBuf, usize>,
    /// Canonical path + display of files on the current
    /// import chain, for cycle detection.
    stack: Vec<(PathBuf, String)>,
    /// Every loaded file; index 0 is the entry file.
    loaded: Vec<LoadedFile>,
    /// Module indices in load-completion (post-order)
    /// sequence: the definition order the merged program
    /// has always had (imports first, entry last).
    completion_order: Vec<usize>,
    file_count: usize,
    total_bytes: u64,
    /// Canonical paths of every file merged, entry first
    /// (v3.13, CP8): the dependency list `grassc deps`
    /// reports for the lockfile. Same set as `visited`,
    /// in load order.
    files: Vec<PathBuf>,
    /// Unresolved path of the entry and of every import
    /// edge, as the loader spelled it (v3.25.1): the
    /// watch list `grassc deps` also reports. Canonical
    /// paths alone cannot see an import symlink being
    /// repointed (the old target is unchanged), so watch
    /// snapshots these spellings plus their resolved
    /// identity. Deduped by spelling; a diamond reached
    /// through two symlinks lists both.
    watch_files: Vec<PathBuf>,
    /// Canonical package path -> sha256 verified
    /// against its grass.lock pin in this compile
    /// (v3.19). A diamond package import through a
    /// different pin must re-verify, not inherit the
    /// first pin's verdict.
    verified_packages: std::collections::HashMap<PathBuf, String>,
}

impl Loader {
    fn read_source(&mut self, path: &Path, display: &str) -> Result<String, Vec<Diagnostic>> {
        self.file_count += 1;
        if self.file_count > MAX_MODULE_FILES {
            return Err(vec![Diagnostic::new(
                display,
                0,
                0,
                format!(
                    "too many imported files (limit {} files per program)",
                    MAX_MODULE_FILES
                ),
            )]);
        }
        let source = read_bounded_regular(path, MAX_MODULE_BYTES).map_err(|e| {
            vec![Diagnostic::new(
                display,
                0,
                0,
                format!("could not read file: {}", e),
            )]
        })?;
        self.total_bytes += source.len() as u64;
        if self.total_bytes > MAX_TOTAL_BYTES {
            return Err(vec![Diagnostic::new(
                display,
                0,
                0,
                format!(
                    "imported sources too large in total (limit {} bytes)",
                    MAX_TOTAL_BYTES
                ),
            )]);
        }
        Ok(source)
    }

    /// Load every file `imports` reaches (depth-first, the
    /// order diagnostics have always come in) and return
    /// the resolved edges. Bounds, cycle detection,
    /// package-pin verification and diamond dedupe are
    /// exactly the flat-import rules (v3.8/v3.19); an
    /// alias changes only how the target's functions are
    /// named in the importing file, never whether or how
    /// the file is loaded, counted, pinned or listed in
    /// `deps`.
    fn load_imports(
        &mut self,
        imports: &[ast::Import],
        importing_display: &str,
        importing_dir: &Path,
        depth: usize,
    ) -> Result<Vec<LoadedImport>, Vec<Diagnostic>> {
        let mut edges = Vec::new();
        for import in imports {
            let at = |msg: String| {
                vec![Diagnostic::new(
                    importing_display,
                    import.line,
                    import.column,
                    msg,
                )]
            };
            if import.path.contains("://") {
                return Err(at(format!(
                    "import '{}' looks like a URL: imports are local files or pinned packages only (no network); use a relative path like import \"lib.grass\" or a package name like import \"math\"",
                    import.path
                )));
            }
            // Package import by name (v3.19): resolve
            // through the nearest grass.lock pin only.
            // Everything else must name a .grass file. The
            // alias form (`import "math" as m`, v3.24)
            // resolves through the same pin.
            let package = parse_package_import(&import.path);
            if package.is_none() && !import.path.ends_with(".grass") {
                return Err(at(format!(
                    "import '{}' must name a .grass file (e.g. import \"lib.grass\") or a pinned package (e.g. import \"math\" after grass add math@1.0.0)",
                    import.path
                )));
            }
            if depth + 1 > MAX_IMPORT_DEPTH {
                return Err(at(format!(
                    "import depth exceeds the limit of {} (flatten the import chain)",
                    MAX_IMPORT_DEPTH
                )));
            }
            let (resolved, pin) = match &package {
                Some((name, want_version)) => {
                    let (path, pin) =
                        resolve_package_import(name, want_version.as_deref(), importing_dir)
                            .map_err(&at)?;
                    (path, Some(pin))
                }
                None => {
                    let raw = Path::new(&import.path);
                    let path = if raw.is_absolute() {
                        raw.to_path_buf()
                    } else {
                        importing_dir.join(raw)
                    };
                    (path, None)
                }
            };
            let display = resolved.display().to_string();
            if !self.watch_files.contains(&resolved) {
                self.watch_files.push(resolved.clone());
            }
            let canonical = std::fs::canonicalize(&resolved).map_err(|e| {
                at(format!(
                    "cannot read imported file '{}' ({}): {}",
                    import.path, display, e
                ))
            })?;
            if let Some(pos) = self.stack.iter().position(|(p, _)| *p == canonical) {
                let mut chain: Vec<String> = self.stack[pos..]
                    .iter()
                    .map(|(p, _)| p.display().to_string())
                    .collect();
                chain.push(canonical.display().to_string());
                return Err(at(format!(
                    "import cycle: {} (break the cycle; modules must form a tree)",
                    chain.join(" -> ")
                )));
            }
            let target = if let Some(&index) = self.visited.get(&canonical) {
                // Diamond: loaded once. A package pin
                // still has to match the file, even when
                // another import reached it first through
                // a different pin (v3.19) — flat or aliased.
                if let Some(pin) = &pin {
                    if self.verified_packages.get(&canonical) != Some(&pin.sha256) {
                        let source =
                            read_bounded_regular(&resolved, MAX_MODULE_BYTES).map_err(|e| {
                                at(format!("cannot read package file '{}': {}", display, e))
                            })?;
                        verify_package_pin(pin, &source, &display).map_err(&at)?;
                        self.verified_packages
                            .insert(canonical.clone(), pin.sha256.clone());
                    }
                }
                index
            } else {
                let index = self.loaded.len();
                self.visited.insert(canonical.clone(), index);
                self.files.push(canonical.clone());
                // Placeholder first: nested imports append
                // their own files, and this index must stay
                // this file's mangling identity.
                self.loaded.push(LoadedFile {
                    display: display.clone(),
                    functions: Vec::new(),
                    imports: Vec::new(),
                });
                let source = self.read_source(&resolved, &display)?;
                if let Some(pin) = &pin {
                    verify_package_pin(pin, &source, &display).map_err(&at)?;
                    self.verified_packages
                        .insert(canonical.clone(), pin.sha256.clone());
                }
                let tokens = lexer::lex(&display, &source).map_err(|d| vec![d])?;
                let module = ast::parse_module(&display, &tokens).map_err(|d| vec![d])?;
                let dir = resolved
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| PathBuf::from("."));
                self.stack.push((canonical, display.clone()));
                let nested = self.load_imports(&module.imports, &display, &dir, depth + 1);
                self.stack.pop();
                let nested = nested?;
                self.loaded[index].functions = module.functions;
                self.loaded[index].imports = nested;
                self.completion_order.push(index);
                index
            };
            edges.push(LoadedImport {
                path: import.path.clone(),
                alias: import.alias.clone(),
                alias_line: import.alias_line,
                alias_column: import.alias_column,
                target,
            });
        }
        Ok(edges)
    }
}

/// One file's name scope after loading (v3.24): what an
/// unqualified call in this file resolves to, which
/// aliases it bound, and the local names diagnostics
/// need to tell a variable from a module alias.
struct FileScope {
    /// Unqualified function name -> resolved (possibly
    /// mangled) name. For a file in the flat closure this
    /// is the whole flat namespace, exactly as the flat
    /// merge always behaved; for a namespaced (private)
    /// file it is only its own functions plus its direct
    /// flat imports'.
    unqualified: std::collections::HashMap<String, String>,
    /// Alias -> target file index, in import order.
    aliases: Vec<(String, usize, String)>,
    /// Every variable/parameter name declared in the file
    /// (for "that is a variable, not a module" hints).
    var_names: std::collections::HashSet<String>,
    /// Function name -> a file defining it, for every
    /// function in the program. An unqualified call that
    /// resolves nowhere in this file's scope must fail
    /// here: left alone, the typechecker's global
    /// signature table would happily bind it to a
    /// private module's or the entry file's function,
    /// leaking across the namespace boundary.
    defined_elsewhere: std::collections::HashMap<String, String>,
    /// Private (non-exported, v3.27) function name -> its
    /// file, for files this file can otherwise reach
    /// (flat closure / direct flat imports). An
    /// unqualified call to one must say "private", not
    /// the generic not-imported hint.
    private_elsewhere: Vec<(String, String)>,
}

impl FileScope {
    fn alias_target(&self, alias: &str) -> Option<usize> {
        self.aliases
            .iter()
            .find(|(name, _, _)| name == alias)
            .map(|(_, target, _)| *target)
    }
}

/// Collect declared names (parameters, `let`/`:=`
/// declarations, `for` variables) from a body, plus —
/// separately — assignment targets, which are not
/// declarations but still name a variable for hints and
/// for the assign-to-alias diagnostic.
fn collect_declared_names(
    func: &ast::FnDef,
    declared: &mut std::collections::HashSet<String>,
    assigned: &mut std::collections::HashSet<String>,
) {
    for param in &func.params {
        declared.insert(param.clone());
    }
    if let ast::FnBody::Block(stmts) = &func.body {
        collect_declared_stmts(stmts, declared, assigned);
    }
}

fn collect_declared_stmts(
    stmts: &[ast::Stmt],
    declared: &mut std::collections::HashSet<String>,
    assigned: &mut std::collections::HashSet<String>,
) {
    for stmt in stmts {
        match stmt {
            ast::Stmt::Decl { name, .. } => {
                declared.insert(name.clone());
            }
            ast::Stmt::Assign { name, .. } | ast::Stmt::IndexAssign { name, .. } => {
                assigned.insert(name.clone());
            }
            ast::Stmt::If {
                then_body,
                else_body,
                ..
            } => {
                collect_declared_stmts(then_body, declared, assigned);
                collect_declared_stmts(else_body, declared, assigned);
            }
            ast::Stmt::While { body, .. } => {
                collect_declared_stmts(body, declared, assigned);
            }
            ast::Stmt::For { var, body, .. } => {
                declared.insert(var.clone());
                collect_declared_stmts(body, declared, assigned);
            }
            _ => {}
        }
    }
}

fn duplicate_fn_diag(display: &str, func: &ast::FnDef, origin_display: &str) -> Vec<Diagnostic> {
    vec![Diagnostic::new(
        display,
        func.line,
        func.column,
        format!(
            "function '{}' is already defined in {} (rename one of them, or namespace one import with 'as <alias>'; flat imports merge into one namespace)",
            func.display_name, origin_display
        ),
    )]
}

/// Resolve every loaded file's scope and rewrite its
/// bodies to resolved names (v3.24), producing the one
/// merged program the typechecker has always consumed.
///
/// Scope rules, stated once:
/// - The flat closure — the entry file plus everything
///   reached from it through flat imports only — keeps
///   the pre-v3.24 semantics exactly: one namespace,
///   duplicates are errors, and a file in the closure
///   can call any function in the closure unqualified
///   (including transitive flat imports and the entry
///   file's own functions).
/// - A file reached only through an alias is private:
///   its functions enter no flat namespace, the same
///   function name in two private modules (or the entry
///   file) coexists, and inside it an unqualified call
///   resolves to its own functions or its direct flat
///   imports' — never to the entry file or a sibling.
/// - An alias exports only the target file's own
///   functions; what the target flat-imported is not
///   re-exported (import that file directly instead).
/// - A file reached both ways is one instance: flat
///   calls and `alias.fn(...)` reach the same function,
///   and because it sits in the flat closure its own
///   body keeps flat-closure resolution.
/// - Visibility (v3.27) cuts across both forms: a file
///   with any `pub fn` exports only those, a file with
///   none exports everything (legacy). Private functions
///   enter no flat namespace, are not alias members,
///   never collide across files, and shadow a same-named
///   exported import inside their own file only.
fn resolve_loaded(
    loader: &mut Loader,
    mut main_fn: ast::FnDef,
    entry_imports: Vec<ast::Import>,
) -> Result<ast::Program, Vec<Diagnostic>> {
    let file_count = loader.loaded.len();
    // The flat closure: entry + flat edges only.
    let mut in_flat_closure = vec![false; file_count];
    let mut frontier = vec![0usize];
    in_flat_closure[0] = true;
    while let Some(index) = frontier.pop() {
        for edge in &loader.loaded[index].imports {
            if edge.alias.is_none() && !in_flat_closure[edge.target] {
                in_flat_closure[edge.target] = true;
                frontier.push(edge.target);
            }
        }
    }
    // The flat namespace, duplicates checked in the order
    // the merge always reported them: modules in
    // completion order, entry functions last.
    let mut flat_namespace: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut flat_origin: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let flat_order: Vec<usize> = loader
        .completion_order
        .iter()
        .copied()
        .filter(|&index| in_flat_closure[index])
        .chain([0])
        .collect();
    for index in flat_order {
        let display = loader.loaded[index].display.clone();
        for func in &loader.loaded[index].functions {
            // Only exported functions enter the flat
            // namespace (v3.27); a private function never
            // collides with another file's, exported or
            // private. Legacy files export everything, so
            // their duplicate checks are unchanged.
            if is_private(&loader.loaded[index], func) {
                continue;
            }
            if let Some(origin) = flat_origin.get(&func.name) {
                return Err(duplicate_fn_diag(&display, func, origin));
            }
            flat_origin.insert(func.name.clone(), display.clone());
            flat_namespace.insert(func.name.clone(), resolved_name(index, &func.name));
        }
    }
    let mut defined_elsewhere: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for file in &loader.loaded {
        for func in &file.functions {
            defined_elsewhere
                .entry(func.display_name.clone())
                .or_insert_with(|| file.display.clone());
        }
    }
    // Per-file scopes: alias binding/collisions and, for
    // private files, direct-scope duplicates. Entry
    // first, then modules in load order, so the first
    // diagnostic is deterministic.
    let mut scopes: Vec<FileScope> = Vec::with_capacity(file_count);
    for index in 0..file_count {
        let display = loader.loaded[index].display.clone();
        // Declared/assigned names in this file (the entry
        // file's main counts too).
        let mut declared = std::collections::HashSet::new();
        let mut assigned = std::collections::HashSet::new();
        for func in &loader.loaded[index].functions {
            collect_declared_names(func, &mut declared, &mut assigned);
        }
        if index == 0 {
            collect_declared_names(&main_fn, &mut declared, &mut assigned);
        }
        // Direct flat scope (own + direct flat imports),
        // needed for private resolution and for alias
        // collision checks in every file.
        let mut direct: std::collections::HashMap<String, (String, String)> =
            std::collections::HashMap::new(); // name -> (resolved, origin display)
        let mut seen_flat_targets = std::collections::HashSet::new();
        for edge in &loader.loaded[index].imports {
            if edge.alias.is_some() || !seen_flat_targets.insert(edge.target) {
                continue;
            }
            let target_display = loader.loaded[edge.target].display.clone();
            for func in &loader.loaded[edge.target].functions {
                // A flat import brings in only the
                // target's exported functions (v3.27).
                if is_private(&loader.loaded[edge.target], func) {
                    continue;
                }
                if let Some((_, origin)) = direct.get(&func.name) {
                    if !in_flat_closure[index] {
                        return Err(duplicate_fn_diag(&target_display, func, origin));
                    }
                } else {
                    direct.insert(
                        func.name.clone(),
                        (
                            resolved_name(edge.target, &func.name),
                            target_display.clone(),
                        ),
                    );
                }
            }
        }
        for func in &loader.loaded[index].functions {
            if let Some((_, origin)) = direct.get(&func.name) {
                if is_private(&loader.loaded[index], func) {
                    // Own private shadows a same-named
                    // exported import in this file only
                    // (v3.27); other files still see the
                    // exported one.
                    direct.insert(
                        func.name.clone(),
                        (resolved_name(index, &func.name), display.clone()),
                    );
                } else if !in_flat_closure[index] {
                    return Err(duplicate_fn_diag(&display, func, origin));
                }
            } else {
                direct.insert(
                    func.name.clone(),
                    (resolved_name(index, &func.name), display.clone()),
                );
            }
        }
        // Aliases: one binding per name, colliding with
        // nothing else this file can name.
        let mut aliases: Vec<(String, usize, String)> = Vec::new();
        for edge in &loader.loaded[index].imports {
            let Some(alias) = &edge.alias else { continue };
            let at_alias = |msg: String| {
                vec![Diagnostic::new(
                    &display,
                    edge.alias_line,
                    edge.alias_column,
                    msg,
                )]
            };
            if let Some((_, _, first_path)) = aliases.iter().find(|(name, _, _)| name == alias) {
                return Err(at_alias(format!(
                    "module alias '{}' is already used in this file for import \"{}\" (rename one alias, e.g. import \"{}\" as {}_2)",
                    alias, first_path, edge.path, alias
                )));
            }
            let collides_fn = direct.contains_key(alias)
                || (index == 0 && alias == "main")
                || (in_flat_closure[index] && flat_namespace.contains_key(alias));
            if collides_fn {
                return Err(at_alias(format!(
                    "module alias '{}' collides with a function named '{}' in this file's flat namespace (rename the alias, e.g. import \"{}\" as {}_mod, or rename the function)",
                    alias, alias, edge.path, alias
                )));
            }
            if declared.contains(alias) {
                return Err(at_alias(format!(
                    "module alias '{}' collides with a variable or parameter named '{}' in this file (rename the alias, e.g. import \"{}\" as {}_mod, or rename the variable)",
                    alias, alias, edge.path, alias
                )));
            }
            aliases.push((alias.clone(), edge.target, edge.path.clone()));
        }
        let unqualified = if in_flat_closure[index] {
            // Exported flat namespace, plus this file's
            // own private functions shadowing any
            // same-named export inside this file (v3.27).
            let mut scope = flat_namespace.clone();
            for func in &loader.loaded[index].functions {
                if is_private(&loader.loaded[index], func) {
                    scope.insert(func.name.clone(), resolved_name(index, &func.name));
                }
            }
            scope
        } else {
            direct
                .into_iter()
                .map(|(name, (resolved, _))| (name, resolved))
                .collect()
        };
        // Private functions in files this file reaches
        // flatly (v3.27), for an accurate diagnostic
        // instead of "does not flat-import".
        let mut private_elsewhere: Vec<(String, String)> = Vec::new();
        let reachable: Vec<usize> = if in_flat_closure[index] {
            (0..file_count)
                .filter(|&i| in_flat_closure[i] && i != index)
                .collect()
        } else {
            let mut targets: Vec<usize> = Vec::new();
            for edge in &loader.loaded[index].imports {
                if edge.alias.is_none() && !targets.contains(&edge.target) {
                    targets.push(edge.target);
                }
            }
            targets
        };
        for target in reachable {
            let target_file = &loader.loaded[target];
            for func in &target_file.functions {
                if is_private(target_file, func) {
                    private_elsewhere
                        .push((func.display_name.clone(), target_file.display.clone()));
                }
            }
        }
        let mut var_names = declared;
        var_names.extend(assigned);
        scopes.push(FileScope {
            unqualified,
            aliases,
            var_names,
            defined_elsewhere: defined_elsewhere.clone(),
            private_elsewhere,
        });
    }
    // Rewrite bodies: entry (main + functions) first,
    // then modules in completion order.
    {
        let scope = &scopes[0];
        rewrite_fn_body(&mut main_fn, scope, &loader.loaded)?;
    }
    // Bodies are rewritten with the file's functions
    // taken out, so the immutable view of every loaded
    // file (member checks) can coexist with the mutable
    // body being rewritten.
    for index in std::iter::once(0).chain(loader.completion_order.iter().copied()) {
        let mut functions = std::mem::take(&mut loader.loaded[index].functions);
        for func in &mut functions {
            rewrite_fn_body(func, &scopes[index], &loader.loaded)?;
        }
        loader.loaded[index].functions = functions;
    }
    // Collect: modules in completion order (names
    // mangled), then the entry file's own functions.
    let mut functions = Vec::new();
    for &index in &loader.completion_order {
        for mut func in std::mem::take(&mut loader.loaded[index].functions) {
            func.name = mangled_name(index, &func.display_name);
            functions.push(func);
        }
    }
    functions.extend(std::mem::take(&mut loader.loaded[0].functions));
    Ok(ast::Program {
        functions,
        main_fn,
        imports: entry_imports,
    })
}

fn rewrite_fn_body(
    func: &mut ast::FnDef,
    scope: &FileScope,
    loaded: &[LoadedFile],
) -> Result<(), Vec<Diagnostic>> {
    // The display name of the file this function came
    // from rides on the FnDef itself (v3.8).
    let display = func.file.clone();
    match &mut func.body {
        ast::FnBody::Expr(expr) => rewrite_expr(expr, scope, loaded, &display),
        ast::FnBody::Block(stmts) => rewrite_stmts(stmts, scope, loaded, &display),
    }
}

fn rewrite_stmts(
    stmts: &mut [ast::Stmt],
    scope: &FileScope,
    loaded: &[LoadedFile],
    display: &str,
) -> Result<(), Vec<Diagnostic>> {
    for stmt in stmts {
        match stmt {
            ast::Stmt::Decl { value, .. } => rewrite_expr(value, scope, loaded, display)?,
            ast::Stmt::Assign {
                name,
                value,
                line,
                column,
            } => {
                if scope.alias_target(name).is_some() {
                    return Err(vec![Diagnostic::new(
                        display,
                        *line,
                        *column,
                        format!(
                            "cannot assign to module alias '{}': an alias names a module, not a variable (call '{}.fn(...)' instead, or rename the alias)",
                            name, name
                        ),
                    )]);
                }
                rewrite_expr(value, scope, loaded, display)?;
            }
            ast::Stmt::IndexAssign {
                name,
                index,
                value,
                line,
                column,
            } => {
                if scope.alias_target(name).is_some() {
                    return Err(vec![Diagnostic::new(
                        display,
                        *line,
                        *column,
                        format!(
                            "cannot assign to an element of module alias '{}': an alias names a module, not a variable (call '{}.fn(...)' instead, or rename the alias)",
                            name, name
                        ),
                    )]);
                }
                rewrite_expr(index, scope, loaded, display)?;
                rewrite_expr(value, scope, loaded, display)?;
            }
            ast::Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                rewrite_expr(cond, scope, loaded, display)?;
                rewrite_stmts(then_body, scope, loaded, display)?;
                rewrite_stmts(else_body, scope, loaded, display)?;
            }
            ast::Stmt::While { cond, body, .. } => {
                rewrite_expr(cond, scope, loaded, display)?;
                rewrite_stmts(body, scope, loaded, display)?;
            }
            ast::Stmt::Print { expr, .. } => rewrite_expr(expr, scope, loaded, display)?,
            ast::Stmt::For { array, body, .. } => {
                rewrite_expr(array, scope, loaded, display)?;
                rewrite_stmts(body, scope, loaded, display)?;
            }
            ast::Stmt::Return { value, .. } => rewrite_expr(value, scope, loaded, display)?,
            ast::Stmt::Break { .. } | ast::Stmt::Continue { .. } => {}
        }
    }
    Ok(())
}

fn rewrite_expr(
    expr: &mut ast::Expr,
    scope: &FileScope,
    loaded: &[LoadedFile],
    display: &str,
) -> Result<(), Vec<Diagnostic>> {
    match expr {
        ast::Expr::QualifiedCall {
            alias,
            member,
            args,
            line,
            column,
        } => {
            let (alias, member, line, column) = (alias.clone(), member.clone(), *line, *column);
            let Some(target) = scope.alias_target(&alias) else {
                let hint = if scope.var_names.contains(&alias) {
                    format!(
                        "'{}' is a variable in this file, not a module: Grass has no member access on values (maps use m[\"k\"], arrays use a[i])",
                        alias
                    )
                } else if scope.unqualified.contains_key(&alias) {
                    format!(
                        "'{}' is a function in this file, not a module alias (call '{}' directly, or bind a module with 'import \"...\" as {}' under another name)",
                        alias, alias, alias
                    )
                } else {
                    format!(
                        "'{}' is not a module alias in this file (add 'import \"...\" as {}' at the top of the file, or call a function defined here directly)",
                        alias, alias
                    )
                };
                return Err(vec![Diagnostic::new(display, line, column, hint)]);
            };
            let target_file = &loaded[target];
            let member_fn = target_file
                .functions
                .iter()
                .find(|func| func.display_name == member);
            if let Some(func) = member_fn {
                if is_private(target_file, func) {
                    // Defined but not exported (v3.27):
                    // say private, and name the fix.
                    return Err(vec![Diagnostic::new(
                        display,
                        line,
                        column,
                        format!(
                            "function '{}' is private in module '{}' ({}): only 'pub fn' functions are exported from a file that uses 'pub' (call an exported function as '{}.<name>(...)', or mark it 'pub fn {}' in {})",
                            member, alias, target_file.display, alias, member, target_file.display
                        ),
                    )]);
                }
            } else {
                // Not re-exported? Name the file it came
                // from so the fix is one import away. A
                // private function in the dep is not
                // re-exportable either; say so plainly.
                let mut hint = String::new();
                for edge in &target_file.imports {
                    if edge.alias.is_none() {
                        let dep = &loaded[edge.target];
                        if let Some(func) = dep
                            .functions
                            .iter()
                            .find(|func| func.display_name == member)
                        {
                            hint = if is_private(dep, func) {
                                format!(
                                    " ('{}' is private in {}, which {} flat-imports; private functions never leave their file — mark it 'pub fn {}' there and import that file directly)",
                                    member, dep.display, target_file.display, member
                                )
                            } else {
                                format!(
                                    " ('{}' is defined in {}, which {} flat-imports; flat imports are not re-exported through an alias — import that file directly)",
                                    member, dep.display, target_file.display
                                )
                            };
                            break;
                        }
                    }
                }
                // List exported members only (v3.27):
                // private names are not the caller's API.
                let members: Vec<&str> = target_file
                    .functions
                    .iter()
                    .filter(|func| is_exported(target_file, func))
                    .map(|func| func.display_name.as_str())
                    .collect();
                let listing = if members.is_empty() {
                    if target_file.functions.is_empty() {
                        "it defines no functions".to_string()
                    } else {
                        "it exports no functions (its functions are private; mark one 'pub fn' to export it)"
                            .to_string()
                    }
                } else if members.len() <= 12 {
                    format!("it exports: {}", members.join(", "))
                } else {
                    format!(
                        "it exports: {}, and {} more",
                        members[..12].join(", "),
                        members.len() - 12
                    )
                };
                return Err(vec![Diagnostic::new(
                    display,
                    line,
                    column,
                    format!(
                        "module '{}' ({}) has no exported function '{}' ({}; check the spelling, or call one of those as '{}.<name>(...)'){}",
                        alias, target_file.display, member, listing, alias, hint
                    ),
                )]);
            }
            for arg in args.iter_mut() {
                rewrite_expr(arg, scope, loaded, display)?;
            }
            let resolved = resolved_name(target, &member);
            let args = std::mem::take(args);
            *expr = ast::Expr::Call {
                name: resolved,
                label: Some(format!("{}.{}", alias, member)),
                args,
                line,
                column,
            };
            Ok(())
        }
        ast::Expr::Call {
            name,
            args,
            line,
            column,
            ..
        } => {
            if scope.alias_target(name).is_some() {
                return Err(vec![Diagnostic::new(
                    display,
                    *line,
                    *column,
                    format!(
                        "'{}' is a module alias, not a function: call one of its functions as '{}.fn(...)'",
                        name, name
                    ),
                )]);
            }
            match scope.unqualified.get(name) {
                Some(resolved) => *name = resolved.clone(),
                None => {
                    // Defined only behind an alias? Say so,
                    // with the qualified spelling — or, if
                    // it is private there (v3.27), say that
                    // instead of suggesting a call that
                    // would also fail.
                    for (alias, target, path) in &scope.aliases {
                        let target_file = &loaded[*target];
                        if let Some(func) = target_file
                            .functions
                            .iter()
                            .find(|func| &func.display_name == name)
                        {
                            let message = if is_private(target_file, func) {
                                format!(
                                    "function '{}' is private in module '{}' ({}): only 'pub fn' functions are exported from a file that uses 'pub' (mark it 'pub fn {}' in {}, then call '{}.{}(...)')",
                                    name, alias, target_file.display, name, target_file.display, alias, name
                                )
                            } else {
                                format!(
                                    "function '{}' is not in this file's flat namespace: it belongs to module '{}' (import \"{}\" as {}) — call '{}.{}(...)', or flat-import the file without 'as'",
                                    name, alias, path, alias, alias, name
                                )
                            };
                            return Err(vec![Diagnostic::new(display, *line, *column, message)]);
                        }
                    }
                    // Private in a file this file flat-
                    // reaches (v3.27): name it, do not claim
                    // the file was not imported.
                    if let Some((_, origin)) = scope
                        .private_elsewhere
                        .iter()
                        .find(|(private_name, _)| private_name == name)
                    {
                        return Err(vec![Diagnostic::new(
                            display,
                            *line,
                            *column,
                            format!(
                                "function '{}' is private in {}: only 'pub fn' functions are exported from a file that uses 'pub' (call an exported function, or mark it 'pub fn {}' in {})",
                                name, origin, name, origin
                            ),
                        )]);
                    }
                    if name != "main" {
                        // Defined somewhere this file cannot
                        // see, or nowhere at all: either way
                        // the call must fail in this file's
                        // scope, never bind globally.
                        if let Some(origin) = scope.defined_elsewhere.get(name) {
                            return Err(vec![Diagnostic::new(
                                display,
                                *line,
                                *column,
                                format!(
                                    "function '{}' is not in this file's namespace: it is defined in {}, which this file does not flat-import (flat-import that file, or namespace it with 'as <alias>' and call <alias>.{}(...))",
                                    name, origin, name
                                ),
                            )]);
                        }
                        return Err(vec![Diagnostic::new(
                            display,
                            *line,
                            *column,
                            format!(
                                "function '{}' is not defined (define it with 'fn {}(...) => ...')",
                                name, name
                            ),
                        )]);
                    }
                    // 'main' falls through to the
                    // typechecker's established diagnostic.
                }
            }
            for arg in args.iter_mut() {
                rewrite_expr(arg, scope, loaded, display)?;
            }
            Ok(())
        }
        ast::Expr::Var { name, line, column } => {
            if scope.alias_target(name).is_some() {
                return Err(vec![Diagnostic::new(
                    display,
                    *line,
                    *column,
                    format!(
                        "module alias '{}' is not a value: call one of its functions as '{}.fn(...)' (an alias cannot be stored, passed or printed)",
                        name, name
                    ),
                )]);
            }
            Ok(())
        }
        ast::Expr::Unary { expr, .. } | ast::Expr::Len { value: expr, .. } => {
            rewrite_expr(expr, scope, loaded, display)
        }
        ast::Expr::Binary { left, right, .. } => {
            rewrite_expr(left, scope, loaded, display)?;
            rewrite_expr(right, scope, loaded, display)
        }
        ast::Expr::If {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            rewrite_expr(cond, scope, loaded, display)?;
            rewrite_expr(then_expr, scope, loaded, display)?;
            rewrite_expr(else_expr, scope, loaded, display)
        }
        ast::Expr::ArrayLit { elems, .. } => {
            for elem in elems {
                rewrite_expr(elem, scope, loaded, display)?;
            }
            Ok(())
        }
        ast::Expr::Index { array, index, .. } => {
            rewrite_expr(array, scope, loaded, display)?;
            rewrite_expr(index, scope, loaded, display)
        }
        ast::Expr::Clone { value, .. } => rewrite_expr(value, scope, loaded, display),
        ast::Expr::Push { array, value, .. } => {
            rewrite_expr(array, scope, loaded, display)?;
            rewrite_expr(value, scope, loaded, display)
        }
        ast::Expr::MapLit { entries, .. } => {
            for (key, value) in entries {
                rewrite_expr(key, scope, loaded, display)?;
                rewrite_expr(value, scope, loaded, display)?;
            }
            Ok(())
        }
        ast::Expr::Has { map, key, .. } | ast::Expr::Del { map, key, .. } => {
            rewrite_expr(map, scope, loaded, display)?;
            rewrite_expr(key, scope, loaded, display)
        }
        ast::Expr::JsonBuiltin { args, .. }
        | ast::Expr::HttpBuiltin { args, .. }
        | ast::Expr::SysBuiltin { args, .. } => {
            for arg in args {
                rewrite_expr(arg, scope, loaded, display)?;
            }
            Ok(())
        }
        ast::Expr::IntLit { .. }
        | ast::Expr::FloatLit { .. }
        | ast::Expr::StrLit { .. }
        | ast::Expr::BoolLit { .. } => Ok(()),
    }
}

/// Load the entry file plus its transitive imports (v3.8,
/// CP3) into one merged program. File paths resolve
/// relative to the importing file; absolute local paths
/// are allowed. Bare names resolve only through a
/// grass.lock package pin (v3.19, §81); there is no
/// network fetch and no registry search path. Namespaced
/// imports (v3.24, `import "lib.grass" as lib` /
/// `import "math" as m`) load, pin, count and list in
/// `deps` exactly like flat ones; only naming differs
/// (see `resolve_loaded`).
///
/// The loader plus the canonical path of every file
/// merged (entry first, diamond imports once) — the
/// exact dependency set of the program, from the same
/// loader the compiler uses, so `grass lock`/`verify`
/// can never disagree with what would be compiled.
fn load_program_with_files(
    input: &Path,
    display: &str,
) -> Result<(ast::Program, Vec<PathBuf>, Vec<PathBuf>), Vec<Diagnostic>> {
    load_program_source_with_files(input, display, None)
}

/// load_program_with_files with an entry-source override
/// (v3.17, LSP-lite): the entry text comes from the
/// caller (an editor's unsaved buffer, via `grassc
/// diagnose` stdin) instead of the file on disk, while
/// `input` still names the document, so imports resolve
/// relative to the document's directory and diagnostics
/// name the document path. The override counts against
/// the same file/byte bounds as a file read. If the
/// document exists on disk its canonical path still
/// seeds cycle detection, so an import cycle back to
/// the entry is caught; a not-yet-saved document has no
/// canonical path, and an import naming it fails as an
/// unreadable import (stated limit, BUILD-REPORT §77).
fn load_program_source_with_files(
    input: &Path,
    display: &str,
    entry_source: Option<String>,
) -> Result<(ast::Program, Vec<PathBuf>, Vec<PathBuf>), Vec<Diagnostic>> {
    let mut loader = Loader {
        visited: std::collections::HashMap::new(),
        stack: Vec::new(),
        loaded: Vec::new(),
        completion_order: Vec::new(),
        file_count: 0,
        total_bytes: 0,
        files: Vec::new(),
        watch_files: vec![input.to_path_buf()],
        verified_packages: std::collections::HashMap::new(),
    };
    let entry_canonical = std::fs::canonicalize(input).ok();
    let source = match entry_source {
        Some(source) => {
            loader.file_count += 1;
            if loader.file_count > MAX_MODULE_FILES {
                return Err(vec![Diagnostic::new(
                    display,
                    0,
                    0,
                    format!(
                        "too many imported files (limit {} files per program)",
                        MAX_MODULE_FILES
                    ),
                )]);
            }
            if source.len() as u64 > MAX_MODULE_BYTES {
                return Err(vec![Diagnostic::new(
                    display,
                    0,
                    0,
                    format!(
                        "file too large: {} bytes (limit {} bytes)",
                        source.len(),
                        MAX_MODULE_BYTES
                    ),
                )]);
            }
            loader.total_bytes += source.len() as u64;
            if loader.total_bytes > MAX_TOTAL_BYTES {
                return Err(vec![Diagnostic::new(
                    display,
                    0,
                    0,
                    format!(
                        "imported sources too large in total (limit {} bytes)",
                        MAX_TOTAL_BYTES
                    ),
                )]);
            }
            source
        }
        None => loader.read_source(input, display)?,
    };
    let tokens = lexer::lex(display, &source).map_err(|d| vec![d])?;
    let program = ast::parse(display, &tokens).map_err(|d| vec![d])?;
    // The entry file is loaded-file index 0; its canonical
    // path (when it exists on disk) seeds cycle detection
    // and the deps list, as before.
    loader.loaded.push(LoadedFile {
        display: display.to_string(),
        functions: program.functions,
        imports: Vec::new(),
    });
    if let Some(canonical) = entry_canonical {
        loader.visited.insert(canonical.clone(), 0);
        loader.files.push(canonical.clone());
        loader.stack.push((canonical, display.to_string()));
    }
    let dir = input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let edges = loader.load_imports(&program.imports, display, &dir, 0)?;
    loader.loaded[0].imports = edges;
    let resolved = resolve_loaded(&mut loader, program.main_fn, program.imports)?;
    Ok((resolved, loader.files, loader.watch_files))
}

/// True when two paths name the same existing file:
/// canonical equality (symlinks, `..`, relative vs
/// absolute) or, on Unix, the same device+inode
/// (hardlinks, whose canonical paths differ).
fn same_existing_file(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        if ca == cb {
            return true;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return ma.dev() == mb.dev() && ma.ino() == mb.ino();
        }
    }
    false
}

fn compile_file_inner(
    input: &Path,
    output: &Path,
    as_json: bool,
    mode: rc::Mode,
    policy: rc::Policy,
    target: Target,
) -> Result<Vec<rc::Decision>, Vec<Diagnostic>> {
    let display = input.display().to_string();
    // 1+2. Load entry + imports (lex/parse per file, merged).
    let (program, files, _) = load_program_with_files(input, &display)?;
    // The output must not be a source in its own input
    // closure (v3.25.1 MEDIUM, the doc-overwrite class):
    // `grass build main.grass -o main.grass` replaced the
    // source with a binary. Checked before anything is
    // written, for both targets, hardlinks included.
    if files.iter().any(|f| same_existing_file(output, f)) {
        return Err(vec![Diagnostic::new(
            &display,
            0,
            0,
            format!(
                "refusing to write the output over a source file in its own input closure ('{}'); choose a different -o path",
                output.display()
            ),
        )]);
    }
    // 3. Typecheck to HIR (types.rs: inference + mutability).
    let hir_module = types::typecheck(&display, &program)?;
    if target == Target::Wasm32 {
        // 4w. WebAssembly full parity (v3.29, wasm.rs): the
        // AST gate rejects only the parameter-pair host
        // limit, the encoder consumes the same HIR and merges
        // the embedded runtime. No RC/IR/Cranelift, no cc
        // (and no clang: the runtime blob is embedded): the
        // module is encoded in memory and
        // written via a temp file + rename, so a rejected or
        // unwritable build leaves any existing output untouched
        // (rename replaces a symlink itself, never its target).
        wasm::check_program(&program)?;
        let bytes = wasm::emit(&display, &hir_module)?;
        let tmp_path = object_path_for(output);
        let write_result =
            std::fs::write(&tmp_path, &bytes).and_then(|()| std::fs::rename(&tmp_path, output));
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(vec![Diagnostic::new(
                &display,
                0,
                0,
                format!("could not write wasm output '{}': {err}", output.display()),
            )]);
        }
        let _ = as_json;
        return Ok(Vec::new());
    }
    // 4. Reference-counting placement (rc.rs): retain/release at
    //    syntactic sites, HIR -> slot IR. Mode/policy are inert
    //    compatibility inputs; decisions are always empty.
    let _ = (mode, &policy);
    let decisions: Vec<rc::Decision> = Vec::new();
    let ir_module = rc::lower(&hir_module);
    // 6. Cranelift: IR -> object file.
    // 7. Link: object file -> executable.
    let obj_path = object_path_for(output);
    // Defensive guard: the object path must never be the output path.
    // `object_path_for` makes this unreachable by construction; if it
    // ever happened, deleting the intermediate would delete the
    // program itself (audit F2), so refuse instead of proceeding.
    if obj_path == *output {
        return Err(vec![Diagnostic::new(
            &display,
            0,
            0,
            "internal error: intermediate object path collides with the output path",
        )]);
    }
    let codegen_result = (|| -> Result<(), String> {
        let runtimes = codegen::emit_object(&ir_module, &obj_path)?;
        codegen::link(&obj_path, output, &runtimes)?;
        Ok(())
    })();
    // The object file is an intermediate; never leave it behind, even
    // when linking failed. It is our own temp file (see
    // `object_path_for`), so removing it can never delete the output
    // or a file the user owns.
    let _ = std::fs::remove_file(&obj_path);
    codegen_result.map_err(|msg| vec![Diagnostic::new(&display, 0, 0, msg)])?;

    // Make the output executable (the linker normally does this, but
    // be explicit so a strange umask cannot produce a non-runnable file).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(output) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o111);
            let _ = std::fs::set_permissions(output, perms);
        }
    }
    let _ = as_json; // JSON success output is handled by the caller.
    Ok(decisions)
}

/// Read-only diagnostics (v3.17, LSP-lite): lex, parse,
/// merge imports and typecheck the entry source the
/// caller supplied — no codegen, no link, no execution,
/// no file written. This is the check-only mode whose
/// absence made §69 reject an LSP (every keystroke
/// would have linked a binary); it is exactly the front
/// half of `compile_file_inner`, so the diagnostics are
/// the compiler's own, never a second parser's. Errors
/// only codegen/link could find (a missing `cc`, an
/// OpenSSL link failure) are out of scope by design:
/// diagnose answers "does this source check", not "does
/// it link on this machine". Runs on the same
/// large-stack thread shape as compile: the parser caps
/// nesting at 256, and debug frames at that depth need
/// more than a default stack.
fn diagnose_source(input: &Path, source: String) -> Vec<Diagnostic> {
    let input = input.to_path_buf();
    let work = move || {
        let display = input.display().to_string();
        let program = match load_program_source_with_files(&input, &display, Some(source)) {
            Ok((program, _, _)) => program,
            Err(diags) => return diags,
        };
        match types::typecheck(&display, &program) {
            Ok(_) => Vec::new(),
            Err(diags) => diags,
        }
    };
    match std::thread::Builder::new()
        .name("grassc-diagnose".to_string())
        .stack_size(256 * 1024 * 1024)
        .spawn(work)
    {
        Ok(handle) => match handle.join() {
            Ok(diags) => diags,
            Err(_) => vec![Diagnostic::new(
                "",
                0,
                0,
                "internal error: compiler thread panicked",
            )],
        },
        Err(_) => vec![Diagnostic::new(
            "",
            0,
            0,
            "internal error: could not start compiler thread",
        )],
    }
}

/// Read the diagnose entry source from stdin, bounded
/// (v3.17): at most MAX_MODULE_BYTES, the same cap a
/// module file gets, read as cap+1 so an oversize
/// stream is a clean diagnostic, never an unbounded
/// allocation. Invalid UTF-8 is a diagnostic too —
/// source is text, and the lexer works on chars.
fn read_diagnose_stdin(display: &str) -> Result<String, Vec<Diagnostic>> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::io::stdin()
        .take(MAX_MODULE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| {
            vec![Diagnostic::new(
                display,
                0,
                0,
                format!("could not read source from stdin: {}", e),
            )]
        })?;
    if buf.len() as u64 > MAX_MODULE_BYTES {
        return Err(vec![Diagnostic::new(
            display,
            0,
            0,
            format!(
                "source too large: over {} bytes (limit {} bytes)",
                MAX_MODULE_BYTES, MAX_MODULE_BYTES
            ),
        )]);
    }
    String::from_utf8(buf).map_err(|_| {
        vec![Diagnostic::new(
            display,
            0,
            0,
            "source is not valid UTF-8 (Grass source is UTF-8 text)",
        )]
    })
}

/// `{"diagnostics":[],"decisions":[]}` — decisions are always
/// empty under reference counting; the shape is kept for the Go CLI.
fn success_json(decisions: &[rc::Decision]) -> String {
    let mut out = String::from("{\"diagnostics\":[],\"decisions\":[");
    for (i, d) in decisions.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let chosen = match &d.chosen {
            Some(c) => format!("\"{}\"", diag::json_escape(c)),
            None => "null".to_string(),
        };
        out.push_str(&format!(
            "{{\"kind\":\"{}\",\"line\":{},\"column\":{},\"chosen\":{},\"source\":\"{}\"}}",
            diag::json_escape(&d.kind),
            d.line,
            d.column,
            chosen,
            diag::json_escape(&d.source)
        ));
    }
    out.push_str("]}");
    out
}

/// What the command line asked for.
#[derive(Debug)]
enum Action {
    /// Print usage and exit 0.
    Help,
    /// Print the version and exit 0.
    Version,
    /// Compile this input to this output.
    Compile {
        input: PathBuf,
        output: PathBuf,
        as_json: bool,
        mode: rc::Mode,
        policy_path: Option<PathBuf>,
        target: Target,
    },
    /// List the entry file plus transitive imports as
    /// JSON (v3.13, CP8): read-only, compiles nothing,
    /// writes nothing. The Go CLI hashes these files
    /// for `grass lock` / `grass verify`.
    Deps { input: PathBuf },
    /// Read-only diagnostics for an editor buffer
    /// (v3.17, LSP-lite): entry source on stdin, the
    /// input path names the document (imports resolve
    /// relative to it), JSON diagnostics on stdout,
    /// exit 0 when clean and 1 with diagnostics.
    /// Writes nothing, links nothing, runs nothing.
    Diagnose { input: PathBuf },
}

/// Parse the command line (excluding argv[0]). The error string is
/// already the full message to print to stderr, usage included where
/// the old code printed it.
///
/// `--help` and `--version` are standalone invocations: they must be
/// the only argument. The old code short-circuited on them anywhere in
/// the list, so `grassc compile --version <file> -o <out>` exited 0
/// having compiled nothing (audit I1). Now they are only special in
/// first position, and only alone; anywhere else they fall into the
/// unknown-option arm like any other stray flag.
fn parse_args(args: &[String]) -> Result<Action, String> {
    if let Some(first) = args.first() {
        if first == "--help" || first == "-h" {
            if args.len() == 1 {
                return Ok(Action::Help);
            }
            return Err(format!(
                "grassc: error: '{}' takes no other arguments\n{}\n",
                first,
                usage()
            ));
        }
        if first == "--version" || first == "-V" {
            if args.len() == 1 {
                return Ok(Action::Version);
            }
            return Err(format!(
                "grassc: error: '{}' takes no other arguments\n{}\n",
                first,
                usage()
            ));
        }
    }

    let mut i = 0usize;
    let mut as_json = false;
    let mut mode = rc::Mode::Auto;
    let mut mode_set = false;
    let mut policy_path: Option<PathBuf> = None;
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut command: Option<String> = None;
    let mut target = Target::Native;
    let mut target_set = false;

    while i < args.len() {
        match args[i].as_str() {
            "--diagnostics-json" => as_json = true,
            "--mode" => {
                mode_set = true;
                i += 1;
                if i >= args.len() {
                    return Err(
                        "grassc: error: --mode needs auto, interactive or strict\n".to_string()
                    );
                }
                mode = match args[i].as_str() {
                    "auto" => rc::Mode::Auto,
                    "interactive" => rc::Mode::Interactive,
                    "strict" => rc::Mode::Strict,
                    other => {
                        return Err(format!(
                        "grassc: error: --mode must be auto, interactive or strict (got '{}')\n",
                        other
                    ))
                    }
                };
            }
            "--target" => {
                if target_set {
                    return Err("grassc: error: --target given twice (keep one)\n".to_string());
                }
                target_set = true;
                i += 1;
                if i >= args.len() {
                    return Err("grassc: error: --target needs native or wasm32\n".to_string());
                }
                target = match args[i].as_str() {
                    "native" => Target::Native,
                    "wasm32" => Target::Wasm32,
                    other => {
                        return Err(format!(
                            "grassc: error: --target must be native or wasm32 (got '{other}')\n"
                        ))
                    }
                };
            }
            "--policy" => {
                i += 1;
                if i >= args.len() {
                    return Err("grassc: error: --policy needs a path\n".to_string());
                }
                policy_path = Some(PathBuf::from(&args[i]));
            }
            "compile" if command.is_none() => command = Some("compile".to_string()),
            "deps" if command.is_none() => command = Some("deps".to_string()),
            "diagnose" if command.is_none() => command = Some("diagnose".to_string()),
            "-o" => {
                i += 1;
                if i >= args.len() {
                    return Err("grassc: error: -o needs an output path\n".to_string());
                }
                output = Some(PathBuf::from(&args[i]));
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "grassc: error: unknown option '{}'\n{}\n",
                    other,
                    usage()
                ));
            }
            other
                if matches!(
                    command.as_deref(),
                    Some("compile") | Some("deps") | Some("diagnose")
                ) && input.is_none() =>
            {
                input = Some(PathBuf::from(other));
            }
            other => {
                return Err(format!(
                    "grassc: error: unexpected argument '{}'\n{}\n",
                    other,
                    usage()
                ));
            }
        }
        i += 1;
    }

    if !matches!(
        command.as_deref(),
        Some("compile") | Some("deps") | Some("diagnose")
    ) {
        return Err(usage());
    }
    let input = match input {
        Some(p) => p,
        None => {
            return Err(format!(
                "grassc: error: '{}' needs an input file\n{}\n",
                command.as_deref().unwrap_or("compile"),
                usage()
            ));
        }
    };
    if command.as_deref() == Some("deps") {
        if output.is_some() || as_json || policy_path.is_some() || mode_set || target_set {
            return Err(format!(
                "grassc: error: 'deps' takes only an input file\n{}\n",
                usage()
            ));
        }
        return Ok(Action::Deps { input });
    }
    if command.as_deref() == Some("diagnose") {
        if output.is_some() || as_json || policy_path.is_some() || mode_set || target_set {
            return Err(format!(
                "grassc: error: 'diagnose' takes only an input file (source on stdin)\n{}\n",
                usage()
            ));
        }
        return Ok(Action::Diagnose { input });
    }
    let output = match output {
        Some(p) => p,
        None => {
            return Err(format!(
                "grassc: error: 'compile' needs '-o <output>'\n{}\n",
                usage()
            ));
        }
    };
    Ok(Action::Compile {
        input,
        output,
        as_json,
        mode,
        policy_path,
        target,
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&args) {
        Ok(Action::Help) => {
            print!("{}", usage());
            ExitCode::from(0)
        }
        Ok(Action::Version) => {
            println!("grassc {}", VERSION);
            ExitCode::from(0)
        }
        Ok(Action::Compile {
            input,
            output,
            as_json,
            mode,
            policy_path,
            target,
        }) => {
            let policy = match &policy_path {
                Some(path) => match parse_policy(path) {
                    Ok(policy) => policy,
                    Err(diags) => {
                        emit(&diags, as_json);
                        return ExitCode::from(1);
                    }
                },
                None => rc::Policy::default(),
            };
            match compile_file_target(&input, &output, as_json, mode, policy, target) {
                Ok(decisions) => {
                    if as_json {
                        println!("{}", success_json(&decisions));
                    } else {
                        for d in &decisions {
                            eprintln!(
                                "{}:{}:{}: decision: {} -> {} ({})",
                                input.display(),
                                d.line,
                                d.column,
                                d.kind,
                                d.chosen.as_deref().unwrap_or("undecided"),
                                d.source
                            );
                        }
                    }
                    ExitCode::from(0)
                }
                Err(diags) => {
                    emit(&diags, as_json);
                    ExitCode::from(1)
                }
            }
        }
        Ok(Action::Deps { input }) => {
            let display = input.display().to_string();
            match load_program_with_files(&input, &display) {
                Ok((_, files, watch_files)) => {
                    // "files" is the canonical closure (lock/
                    // verify/doc); "watch" is the unresolved
                    // spelling of the entry and every import
                    // edge (v3.25.1), so watch can see a
                    // symlink repoint the canonical list
                    // cannot. Additive: older readers ignore
                    // the second key.
                    let mut out = String::from("{\"files\":[");
                    for (i, f) in files.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        out.push_str(&format!(
                            "\"{}\"",
                            diag::json_escape(&f.display().to_string())
                        ));
                    }
                    out.push_str("],\"watch\":[");
                    for (i, f) in watch_files.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        out.push_str(&format!(
                            "\"{}\"",
                            diag::json_escape(&f.display().to_string())
                        ));
                    }
                    out.push_str("]}");
                    println!("{out}");
                    ExitCode::from(0)
                }
                Err(diags) => {
                    emit(&diags, true);
                    ExitCode::from(1)
                }
            }
        }
        Ok(Action::Diagnose { input }) => {
            // Always JSON, clean or not: the LSP shell
            // parses one shape. Exit 1 exactly when the
            // diagnostics list is non-empty.
            let display = input.display().to_string();
            let diags = match read_diagnose_stdin(&display) {
                Ok(source) => diagnose_source(&input, source),
                Err(diags) => diags,
            };
            emit(&diags, true);
            if diags.is_empty() {
                ExitCode::from(0)
            } else {
                ExitCode::from(1)
            }
        }
        Err(msg) => {
            eprint!("{msg}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// A fresh temp directory per test, removed afterwards. Names carry
    /// pid + nanos + test name so parallel tests never share a dir.
    fn test_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "grassc-test-{}-{}-{}",
            std::process::id(),
            nanos,
            name
        ));
        std::fs::create_dir_all(&dir).expect("create test dir");
        dir
    }

    /// Time lex+parse+typecheck in-process (v2.2.4). The
    /// deep-type timing tests used to time full compile
    /// (codegen + cc link), where link/codegen noise under VM
    /// contention swamped the signal: audit223 measured 3.81s
    /// contended, then 11.48s in a fresh-clone run against a
    /// 10s bound — a flake, not a regression. Every quadratic
    /// these tests guard lived in typecheck, so time that
    /// phase alone: fixed cost is sub-second, quadratic cost
    /// is seconds, and no subprocess contention enters.
    fn typecheck_timed(src: &str) -> std::time::Duration {
        let start = std::time::Instant::now();
        let tokens = lexer::lex("timing.grass", src).expect("lex");
        let program = ast::parse("timing.grass", &tokens).expect("parse");
        types::typecheck("timing.grass", &program).expect("typecheck");
        start.elapsed()
    }

    fn write_source(dir: &Path, name: &str, source: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, source).expect("write test source");
        p
    }

    fn run_binary(path: &Path) -> (String, i32) {
        run_binary_timeout(path, 120)
    }

    /// Run a compiled program with a hard timeout (v2.1.4).
    /// Before this, `Command::output()` waited forever: one hung
    /// program hung the whole suite silently (quiet test.sh
    /// captures stage output, so nothing showed which test was
    /// stuck — the 2026-12-18 phone run sat 23+ minutes with no
    /// output). A timeout now kills the program and panics with
    /// its name and partial stdout, so the failure is loud and
    /// bounded. Stdout goes to a file so partial output survives
    /// the kill without pipe-buffer deadlocks.
    fn run_binary_timeout(path: &Path, timeout_secs: u64) -> (String, i32) {
        let out_file = path.with_extension("stdout");
        let stdout = std::fs::File::create(&out_file).expect("create stdout capture");
        let mut child = Command::new(path)
            .stdout(stdout)
            .spawn()
            .expect("run built program");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
        let status = loop {
            match child.try_wait().expect("wait built program") {
                Some(status) => break status,
                None => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        let partial = std::fs::read_to_string(&out_file).unwrap_or_default();
                        panic!(
                            "compiled program {} timed out after {timeout_secs}s \
                             (killed); partial stdout: {partial:?}",
                            path.display()
                        );
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        };
        let stdout = std::fs::read_to_string(&out_file).unwrap_or_default();
        let _ = std::fs::remove_file(&out_file);
        (stdout, status.code().unwrap_or(-1))
    }

    /// Run a test-helper subprocess (VA-capped program, cap
    /// probe) with stdout to a file and a hard deadline
    /// (v2.1.5). `Command::output()` drains pipes but waits
    /// forever; every subprocess wait in the suite is bounded
    /// so a hang is a named failure, not a stage timeout.
    fn run_bounded_capture(
        mut cmd: Command,
        capture: &Path,
        what: &str,
        timeout_secs: u64,
    ) -> (String, i32) {
        let stdout_file = std::fs::File::create(capture).expect("create capture file");
        let mut child = cmd
            .stdout(stdout_file)
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {what}: {e}"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
        let status = loop {
            match child.try_wait().expect("wait bounded subprocess") {
                Some(status) => break status,
                None => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("{what} timed out after {timeout_secs}s (killed)");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        };
        let stdout = std::fs::read_to_string(capture).unwrap_or_default();
        let _ = std::fs::remove_file(capture);
        (stdout, status.code().unwrap_or(-1))
    }

    const HELLO: &str = "fn main() {\n    print(\"Hello, Grass\")\n}\n";

    #[test]
    fn object_path_never_equals_output() {
        // Audit F2: the intermediate must never be the output, for any
        // output name — including one that already ends in `.o`.
        for out in [
            "hello",
            "hello.o",
            "hello.grassc-1.o",
            "a/b/program",
            "a/b/program.o",
            ".hidden",
        ] {
            let output = PathBuf::from(out);
            let obj = object_path_for(&output);
            assert_ne!(obj, output, "object path collided with output {out}");
            assert_ne!(
                obj.file_name().unwrap(),
                output.file_name().unwrap(),
                "object file name must differ from the output name for {out}"
            );
        }
        // Two calls must not return the same path (parallel/sequential
        // builds in one process must not share an object file).
        let a = object_path_for(Path::new("hello"));
        let b = object_path_for(Path::new("hello"));
        assert_ne!(a, b);
    }

    #[test]
    fn build_to_dot_o_output_produces_runnable_executable() {
        // Audit F2, the headline case: `-o hello.o` must leave a
        // working executable called `hello.o` behind.
        let dir = test_dir("dot-o");
        let input = write_source(&dir, "hello.grass", HELLO);
        let output = dir.join("hello.o");
        let r = compile_file(&input, &output, false);
        assert!(r.is_ok(), "compile to hello.o failed: {r:?}");
        assert!(output.exists(), "hello.o does not exist after build");
        let (stdout, code) = run_binary(&output);
        assert_eq!(code, 0);
        assert_eq!(stdout, "Hello, Grass\n");
        // No intermediate litter: no `.o` or hidden `.grassc-` file left.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".o") && n != "hello.o" || n.contains("grassc-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "leftover intermediates: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_leaves_no_intermediate_object() {
        let dir = test_dir("no-intermediate");
        let input = write_source(&dir, "hello.grass", HELLO);
        let output = dir.join("hello");
        assert!(compile_file(&input, &output, false).is_ok());
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("Hello, Grass\n", 0));
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !names.iter().any(|n| n.contains("grassc-")),
            "intermediate object left behind: {names:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn any_string_and_multiple_prints_compile() {
        // Audit F4 (decision): the superset is intended. Any string
        // literal compiles, and so do several print statements.
        let dir = test_dir("multi-print");
        let src = "fn main() {\n    print(\"Hi\")\n    print(\"Bye\");\n}\n";
        let input = write_source(&dir, "multi.grass", src);
        let output = dir.join("multi");
        assert!(compile_file(&input, &output, false).is_ok());
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("Hi\nBye\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_unterminated_string() {
        let dir = test_dir("bad-quote");
        let input = write_source(&dir, "bad.grass", "fn main() {\n    print(\"Hello)\n}\n");
        let r = compile_file(&input, &dir.join("out"), false);
        let diags = r.expect_err("unterminated string must fail");
        assert_eq!(diags.len(), 1);
        assert!(diags[0].message.contains("unterminated string"));
        assert_eq!(diags[0].line, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn print_number_now_compiles() {
        // v0.1 rejected print(42); v0.2 numbers are real values.
        let dir = test_dir("print-number");
        let input = write_source(&dir, "n.grass", "fn main() {\n    print(42)\n}\n");
        let output = dir.join("n");
        assert!(compile_file(&input, &output, false).is_ok());
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("42\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fizzbuzz_output_is_correct() {
        // The v0.2 proof: a real program that computes and decides.
        // 1..=15 must print exactly the FizzBuzz lines, in order.
        let dir = test_dir("fizzbuzz");
        let src = "fn main() {\n    i := 1\n    while i <= 15 {\n        if i % 15 == 0 {\n            print(\"FizzBuzz\")\n        } else if i % 3 == 0 {\n            print(\"Fizz\")\n        } else if i % 5 == 0 {\n            print(\"Buzz\")\n        } else {\n            print(i)\n        }\n        i = i + 1\n    }\n}\n";
        let input = write_source(&dir, "fizzbuzz.grass", src);
        let output = dir.join("fizzbuzz");
        assert!(compile_file(&input, &output, false).is_ok());
        let (stdout, code) = run_binary(&output);
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "1\n2\nFizz\n4\nBuzz\nFizz\n7\n8\nFizz\nBuzz\n11\nFizz\n13\n14\nFizzBuzz\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn arithmetic_and_if_expression() {
        let dir = test_dir("calc");
        let src = "fn main() {\n    x := 1 + 2 * 3\n    y := (1 + 2) * 3\n    z := 10 - 4 - 3\n    print(x)\n    print(y)\n    print(z)\n    print(-x)\n    s := if x == 7 { \"seven\" } else { \"other\" }\n    print(s)\n    print(x > y)\n    print(x == 7)\n}\n";
        let input = write_source(&dir, "calc.grass", src);
        let output = dir.join("calc");
        assert!(compile_file(&input, &output, false).is_ok());
        let (stdout, code) = run_binary(&output);
        assert_eq!(code, 0);
        assert_eq!(stdout, "7\n9\n3\n-7\nseven\nfalse\ntrue\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn while_with_if_expression_condition() {
        // A while condition that is itself an `if` value: the
        // condition must be re-evaluated every iteration, not once.
        let dir = test_dir("while-ifexpr");
        let src = "fn main() {\n    i := 0\n    while if i < 3 { true } else { false } {\n        print(i)\n        i = i + 1\n    }\n}\n";
        let input = write_source(&dir, "w.grass", src);
        let output = dir.join("w");
        assert!(compile_file(&input, &output, false).is_ok());
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("0\n1\n2\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_undeclared_variable() {
        let dir = test_dir("undeclared");
        let input = write_source(&dir, "bad.grass", "fn main() {\n    print(y)\n}\n");
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("undeclared var must fail");
        assert!(diags[0].message.contains("not declared"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_redeclare() {
        let dir = test_dir("redeclare");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn main() {\n    x := 1\n    x := 2\n}\n",
        );
        let diags = compile_file(&input, &dir.join("out"), false).expect_err("redeclare must fail");
        assert!(diags[0].message.contains("already declared"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_assign_immutable() {
        // v0.4: `let` is immutable — assigning to it is a compile
        // error, reported at the assignment's exact line and column
        // (line 3, `x` at column 5), not at column 1.
        let dir = test_dir("assign-immutable");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn main() {\n    let x = 1\n    x = 2\n}\n",
        );
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("assign to let must fail");
        assert!(diags[0].message.contains("immutable"), "{diags:?}");
        assert_eq!((diags[0].line, diags[0].column), (3, 5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn let_mut_and_colon_eq_assign() {
        // v0.4 option A: `let mut` and `:=` are both mutable.
        let dir = test_dir("let-mut");
        let src = "fn main() {\n    let mut x = 1\n    x = 2\n    print(x)\n    y := 10\n    y = y + 5\n    print(y)\n    let c = 42\n    print(c)\n}\n";
        let input = write_source(&dir, "lm.grass", src);
        let output = dir.join("lm");
        assert!(compile_file(&input, &output, false).is_ok());
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("2\n15\n42\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_column_is_accurate() {
        // v0.4: type errors point at the exact token — `square` in
        // `    print(square("a"))` starts at column 11 on line 3.
        let dir = test_dir("accurate-col");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn square(x) => x * x\nfn main() {\n    print(square(\"a\"))\n}\n",
        );
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("square(\"a\") must fail");
        assert!(
            diags[0].message.contains("argument to 'square'"),
            "{diags:?}"
        );
        assert_eq!((diags[0].line, diags[0].column), (3, 11));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_redeclare_immutable_names_it() {
        // v0.4: redeclaring an immutable variable says so.
        let dir = test_dir("redeclare-immut");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn main() {\n    let x = 1\n    let x = 2\n}\n",
        );
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("redeclare let must fail");
        assert!(diags[0].message.contains("immutable"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_assign_type_mismatch() {
        let dir = test_dir("assign-type");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn main() {\n    x := 1\n    x = \"hi\"\n}\n",
        );
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("type mismatch must fail");
        assert!(
            diags[0]
                .message
                .contains("is an integer but this value is a string"),
            "{diags:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_string_arithmetic() {
        let dir = test_dir("string-add");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn main() {\n    print(\"a\" + \"b\")\n}\n",
        );
        let diags = compile_file(&input, &dir.join("out"), false).expect_err("string + must fail");
        assert!(
            diags[0]
                .message
                .contains("needs two integers or two floats"),
            "{diags:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_non_bool_condition() {
        let dir = test_dir("nonbool-cond");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn main() {\n    x := 1\n    if x { print(1) }\n}\n",
        );
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("non-bool if must fail");
        assert!(
            diags[0].message.contains("needs a true/false condition"),
            "{diags:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_if_expression_branch_mismatch() {
        let dir = test_dir("ifexpr-mismatch");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn main() {\n    s := if true { 1 } else { \"x\" }\n}\n",
        );
        let diags = compile_file(&input, &dir.join("out"), false)
            .expect_err("mismatched if branches must fail");
        assert!(diags[0].message.contains("same type"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn string_equality_runs() {
        // v3.3: `==` / `!=` on strings is exact byte equality.
        let dir = test_dir("string-eq");
        let src = "fn pick(cmd) {\n if cmd == \"start\" { return 1 }\n if cmd != \"stop\" { return 2 }\n return 3\n}\n\
            fn main() {\n \
            s := \"halo\"\n t := concat(\"ha\", \"lo\")\n \
            print(s == t)\n print(s != t)\n print(\"a\" == \"b\")\n print(\"a\" != \"b\")\n \
            print(\"\" == \"\")\n print(\"é\" == \"é\")\n \
            print(pick(\"start\"))\n print(pick(\"stop\"))\n print(pick(\"x\"))\n \
            print(s == \"halo\" && t != \"x\")\n}\n";
        let input = write_source(&dir, "prog.grass", src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("string equality must compile");
        let (stdout, _stderr, code) = run_capture(Command::new(&out), &dir, 120);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "true\nfalse\nfalse\ntrue\ntrue\ntrue\n1\n3\n2\ntrue\n"
        );
    }

    #[test]
    fn error_string_equality_only_known_at_call_site() {
        // The operand type is a bare parameter, pinned to a string only
        // by a later call: the deferred check still refuses it, with a
        // message that says why.
        let dir = test_dir("string-eq-poly");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn same(a, b) => a == b\nfn main() {\n    print(same(\"a\", \"a\"))\n}\n",
        );
        let diags = compile_file(&input, &dir.join("out"), false)
            .expect_err("polymorphic string == must fail");
        assert!(
            diags[0].message.contains("cannot compare strings"),
            "{diags:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_missing_main() {
        // A block-bodied helper alone is not a program: no `main`.
        let dir = test_dir("wrong-fn");
        let input = write_source(&dir, "bad.grass", "fn other() {\n    return 1\n}\n");
        let diags = compile_file(&input, &dir.join("out"), false).expect_err("no main must fail");
        assert!(diags[0].message.contains("main"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_empty_main() {
        let dir = test_dir("empty-main");
        let input = write_source(&dir, "bad.grass", "fn main() {\n}\n");
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("empty main must fail");
        assert!(diags[0].message.contains("empty"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_missing_file() {
        let dir = test_dir("missing-file");
        let r = compile_file(&dir.join("nope.grass"), &dir.join("out"), false);
        let diags = r.expect_err("missing file must fail");
        assert!(diags[0].message.contains("could not read file"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_code_after_main() {
        // v0.3: functions may follow main, but a bare statement may not.
        let dir = test_dir("after-main");
        let src = "fn main() {\n    print(\"x\")\n}\nprint(\"y\")\n";
        let input = write_source(&dir, "bad.grass", src);
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("code after main must fail");
        assert!(diags[0].message.contains("expected 'fn'"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- v0.3 functions: end-to-end ---

    #[test]
    fn fib_output_is_correct() {
        // The v0.3 proof: recursion, inference, and calls all working.
        let dir = test_dir("fib");
        let src = "fn fib(n) => if n < 2 { n } else { fib(n - 1) + fib(n - 2) }\nfn main() {\n    print(fib(10))\n    print(fib(0))\n    print(fib(1))\n}\n";
        let input = write_source(&dir, "fib.grass", src);
        let out = dir.join("fib");
        compile_file(&input, &out, false).expect("fib must compile");
        let (stdout, code) = run_binary(&out);
        assert_eq!(code, 0);
        assert_eq!(stdout, "55\n0\n1\n", "fib(10) must be 55");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn square_and_greet() {
        // A number function and a string function in one program.
        let dir = test_dir("square-greet");
        let src = "fn square(x) => x * x\nfn greet(name) => \"hi\"\nfn main() {\n    print(square(7))\n    print(greet(\"anyone\"))\n}\n";
        let input = write_source(&dir, "sg.grass", src);
        let out = dir.join("sg");
        compile_file(&input, &out, false).expect("square+greet must compile");
        let (stdout, code) = run_binary(&out);
        assert_eq!(code, 0);
        assert_eq!(stdout, "49\nhi\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn forward_reference_and_mutual_recursion() {
        // main calls a function defined after it; even/odd call each
        // other — both directions of "defined later" must work.
        let dir = test_dir("fwd-mutual");
        let src = "fn main() {\n    print(double(21))\n    print(even(4))\n    print(odd(3))\n}\nfn double(x) => x * 2\nfn even(n) => if n == 0 { true } else { odd(n - 1) }\nfn odd(n) => if n == 0 { false } else { even(n - 1) }\n";
        let input = write_source(&dir, "fm.grass", src);
        let out = dir.join("fm");
        compile_file(&input, &out, false).expect("forward refs must compile");
        let (stdout, code) = run_binary(&out);
        assert_eq!(code, 0);
        assert_eq!(stdout, "42\ntrue\ntrue\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn id_passthrough_prints() {
        // `fn id(x) => x` returns its parameter's type: the call's
        // type resolves from the argument, so printing works.
        let dir = test_dir("id-pass");
        let src = "fn id(x) => x\nfn main() {\n    print(id(42))\n    print(id(\"hello\"))\n    print(id(true))\n}\n";
        let input = write_source(&dir, "id.grass", src);
        let out = dir.join("id");
        compile_file(&input, &out, false).expect("id passthrough must compile");
        let (stdout, code) = run_binary(&out);
        assert_eq!(code, 0);
        assert_eq!(stdout, "42\nhello\ntrue\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_call_with_wrong_type() {
        // `square`'s body forces its parameter to be a number, so
        // calling it with a string is a compile error, not a crash.
        let dir = test_dir("wrong-arg-type");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn square(x) => x * x\nfn main() {\n    print(square(\"a\"))\n}\n",
        );
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("square(\"a\") must fail");
        assert!(
            diags[0].message.contains("argument to 'square'"),
            "{diags:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_call_wrong_arity() {
        let dir = test_dir("wrong-arity");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn add(a, b) => a + b\nfn main() {\n    print(add(1))\n}\n",
        );
        let diags = compile_file(&input, &dir.join("out"), false).expect_err("add(1) must fail");
        assert!(
            diags[0].message.contains("expects 2 arguments but got 1"),
            "{diags:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_call_undefined_function() {
        let dir = test_dir("undefined-fn");
        let input = write_source(&dir, "bad.grass", "fn main() {\n    print(nope(1))\n}\n");
        let diags = compile_file(&input, &dir.join("out"), false).expect_err("nope(1) must fail");
        assert!(diags[0].message.contains("not defined"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_call_main() {
        let dir = test_dir("call-main");
        let input = write_source(&dir, "bad.grass", "fn main() {\n    print(main())\n}\n");
        let diags = compile_file(&input, &dir.join("out"), false).expect_err("main() must fail");
        assert!(diags[0].message.contains("cannot be called"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_function_return_conflict() {
        // `f`'s body returns its parameter, but one call site treats
        // the result as a number while another passes a string: the
        // two cannot both be true, so the compiler must refuse.
        let dir = test_dir("return-conflict");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn id(x) => x\nfn main() {\n    y := id(\"a\") + 1\n    print(y)\n}\n",
        );
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("conflicting uses must fail");
        assert!(
            diags[0]
                .message
                .contains("needs two integers or two floats"),
            "{diags:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- argument parsing (audit I1) ---

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn version_alone_is_a_version_action() {
        assert!(matches!(
            parse_args(&args(&["--version"])),
            Ok(Action::Version)
        ));
        assert!(matches!(parse_args(&args(&["-V"])), Ok(Action::Version)));
    }

    #[test]
    fn help_alone_is_a_help_action() {
        assert!(matches!(parse_args(&args(&["--help"])), Ok(Action::Help)));
        assert!(matches!(parse_args(&args(&["-h"])), Ok(Action::Help)));
    }

    #[test]
    fn version_with_other_args_is_an_error() {
        // `grassc --version compile` must not silently ignore the rest.
        let err = parse_args(&args(&["--version", "compile"]))
            .expect_err("--version with extra args must fail");
        assert!(err.contains("takes no other arguments"), "{err}");
    }

    #[test]
    fn version_after_compile_is_an_unknown_option() {
        // The audit's exact case: this used to exit 0 having compiled
        // nothing. Now it is an error, like any stray flag.
        let err = parse_args(&args(&["compile", "--version", "x.grass", "-o", "x"]))
            .expect_err("--version after compile must fail");
        assert!(err.contains("unknown option '--version'"), "{err}");
    }

    #[test]
    fn help_after_compile_is_an_unknown_option() {
        let err =
            parse_args(&args(&["compile", "--help"])).expect_err("--help after compile must fail");
        assert!(err.contains("unknown option '--help'"), "{err}");
    }

    #[test]
    fn compile_args_still_parse() {
        match parse_args(&args(&["compile", "x.grass", "-o", "out"])) {
            Ok(Action::Compile {
                input,
                output,
                as_json,
                ..
            }) => {
                assert_eq!(input, PathBuf::from("x.grass"));
                assert_eq!(output, PathBuf::from("out"));
                assert!(!as_json);
            }
            other => panic!("expected Compile, got {other:?}"),
        }
    }

    #[test]
    fn arrays_end_to_end() {
        // v0.5: literal, print, len, index, index-assign, arrays as
        // function arguments, and `first` at two element types in
        // one program (generalization + instantiation).
        let dir = test_dir("arrays");
        let input = write_source(
            &dir,
            "arrays.grass",
            "fn sum_from(a, i) => if i >= len(a) { 0 } else { a[i] + sum_from(a, i + 1) }\n\
             fn first(a) => a[0]\n\
             fn main() {\n\
             \x20   a := [5, 2, 8, 1]\n\
             \x20   print(a)\n\
             \x20   print(len(a))\n\
             \x20   print(sum_from(a, 0))\n\
             \x20   print(first(a))\n\
             \x20   print(first([\"x\", \"y\"]))\n\
             \x20   a[0] = 99\n\
             \x20   print(a)\n\
             \x20   print(len(\"hello\"))\n\
             \x20   print([true, false])\n\
             }\n",
        );
        let output = dir.join("arrays");
        assert!(compile_file(&input, &output, false).is_ok());
        let (stdout, code) = run_binary(&output);
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "[5, 2, 8, 1]\n4\n16\n5\nx\n[99, 2, 8, 1]\n5\n[true, false]\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn array_bubble_sort() {
        // v0.5: while loops + index assignment sort an array in
        // place.
        let dir = test_dir("bubble-sort");
        let input = write_source(
            &dir,
            "sort.grass",
            "fn main() {\n\
             \x20   a := [5, 2, 8, 1, 9, 3]\n\
             \x20   n := len(a)\n\
             \x20   i := 0\n\
             \x20   while i < n {\n\
             \x20       j := 0\n\
             \x20       while j + 1 < n - i {\n\
             \x20           if a[j] > a[j + 1] {\n\
             \x20               t := a[j]\n\
             \x20               a[j] = a[j + 1]\n\
             \x20               a[j + 1] = t\n\
             \x20           }\n\
             \x20           j = j + 1\n\
             \x20       }\n\
             \x20       i = i + 1\n\
             \x20   }\n\
             \x20   print(a)\n\
             }\n",
        );
        let output = dir.join("sort");
        assert!(compile_file(&input, &output, false).is_ok());
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("[1, 2, 3, 5, 8, 9]\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_arrays_and_empty_array() {
        let dir = test_dir("nested-arrays");
        let input = write_source(
            &dir,
            "nested.grass",
            "fn main() {\n\
             \x20   a := [[1, 2], [3]]\n\
             \x20   print(a[0][1])\n\
             \x20   print(len(a[0]))\n\
             \x20   e := []\n\
             \x20   print(len(e))\n\
             }\n",
        );
        let output = dir.join("nested");
        assert!(compile_file(&input, &output, false).is_ok());
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("2\n2\n0\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn array_bounds_error_is_a_message_not_a_crash() {
        // v0.5: an out-of-range index prints the index and the array
        // length and exits 1 — it does not read arbitrary memory.
        let dir = test_dir("bounds");
        let input = write_source(
            &dir,
            "oob.grass",
            "fn main() {\n    a := [1, 2, 3]\n    print(a[5])\n}\n",
        );
        let output = dir.join("oob");
        assert!(compile_file(&input, &output, false).is_ok());
        let (stdout, code) = run_binary(&output);
        assert_eq!(code, 1);
        assert_eq!(stdout, ""); // fatal to stderr (v3.3.1)
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn array_negative_index_error() {
        let dir = test_dir("bounds-negative");
        let input = write_source(
            &dir,
            "oob.grass",
            "fn main() {\n    a := [1, 2, 3]\n    a[-1] = 9\n}\n",
        );
        let output = dir.join("oob");
        assert!(compile_file(&input, &output, false).is_ok());
        let (stdout, code) = run_binary(&output);
        assert_eq!(code, 1);
        assert_eq!(stdout, ""); // fatal to stderr (v3.3.1)
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_mixed_array_elements() {
        let dir = test_dir("mixed-array");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn main() {\n    a := [1, \"two\"]\n    print(a)\n}\n",
        );
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("mixed array must fail");
        assert!(diags[0].message.contains("same type"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_index_string_and_number() {
        let dir = test_dir("index-non-array");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn main() {\n    s := \"hi\"\n    print(s[0])\n}\n",
        );
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("indexing a string must fail");
        assert!(
            diags[0].message.contains("cannot index a string"),
            "{diags:?}"
        );
        let input = write_source(
            &dir,
            "bad2.grass",
            "fn main() {\n    x := 5\n    print(x[0])\n}\n",
        );
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("indexing a number must fail");
        assert!(
            diags[0].message.contains("cannot index an integer"),
            "{diags:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_len_of_number() {
        let dir = test_dir("len-number");
        let input = write_source(&dir, "bad.grass", "fn main() { print(len(42)) }\n");
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("len of a number must fail");
        assert!(diags[0].message.contains("len(...) needs"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_index_assign_immutable() {
        // v0.5: an immutable array's elements cannot change either.
        let dir = test_dir("index-assign-immutable");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn main() {\n    let a = [1, 2]\n    a[0] = 9\n}\n",
        );
        let diags = compile_file(&input, &dir.join("out"), false)
            .expect_err("index-assign to let array must fail");
        assert!(diags[0].message.contains("immutable"), "{diags:?}");
        assert_eq!((diags[0].line, diags[0].column), (3, 5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_array_equality() {
        let dir = test_dir("array-eq");
        let input = write_source(&dir, "bad.grass", "fn main() {\n    print([1] == [1])\n}\n");
        let diags = compile_file(&input, &dir.join("out"), false).expect_err("array == must fail");
        assert!(
            diags[0].message.contains("cannot compare arrays"),
            "{diags:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_print_nested_array() {
        let dir = test_dir("print-nested");
        let input = write_source(&dir, "bad.grass", "fn main() {\n    print([[1]])\n}\n");
        let diags = compile_file(&input, &dir.join("out"), false)
            .expect_err("printing a nested array must fail");
        assert!(diags[0].message.contains("nested arrays"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_infinite_type() {
        // `f([a])` would need `a` to be an array of itself, forever:
        // the occurs check refuses it instead of looping.
        let dir = test_dir("infinite-type");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn f(a) => f([a])\nfn main() { print(f(1)) }\n",
        );
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("infinite type must fail");
        assert!(diags[0].message.contains("infinite type"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_caller_defined_before_callee_is_still_checked() {
        // Inference soundness regression: before v0.5, bodies were
        // checked in definition order and a call to a not-yet-checked
        // function did not constrain the caller's variables, so this
        // compiled and printed a string pointer times two. Checking
        // callees first (and generalizing) closes the hole.
        let dir = test_dir("type-hole");
        let input = write_source(
            &dir,
            "bad.grass",
            "fn f(x) => g(x)\nfn g(y) => y * 2\nfn main() { print(f(\"hi\")) }\n",
        );
        let diags = compile_file(&input, &dir.join("out"), false).expect_err("f(\"hi\") must fail");
        assert!(diags[0].message.contains("expects an integer"), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- ownership: reference counting (rc.rs, v2.0.0) ----

    fn compile_and_run(name: &str, src: &str) -> (String, i32) {
        let dir = test_dir(name);
        let input = write_source(&dir, "prog.grass", src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let result = run_binary(&out);
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    /// Like `compile_and_run`, but captures stdout and stderr
    /// separately (file-captured, bounded): runtime diagnostics
    /// belong on stderr (v2.1.6), and the tests assert which
    /// stream each message used.
    fn compile_and_run_capture(name: &str, src: &str) -> (String, String, i32) {
        let dir = test_dir(name);
        let input = write_source(&dir, "prog.grass", src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let result = run_capture(Command::new(&out), &dir, 120);
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    /// Run a command capturing stdout+stderr to files with a
    /// hard deadline; returns (stdout, stderr, exit code), with
    /// -1 for death by signal.
    fn run_capture(mut cmd: Command, dir: &Path, timeout_secs: u64) -> (String, String, i32) {
        let out_file = dir.join("capture.stdout");
        let err_file = dir.join("capture.stderr");
        let stdout = std::fs::File::create(&out_file).expect("create stdout capture");
        let stderr = std::fs::File::create(&err_file).expect("create stderr capture");
        let mut child = cmd
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .expect("run capture command");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
        let status = loop {
            match child.try_wait().expect("wait capture command") {
                Some(status) => break status,
                None => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("capture command timed out after {timeout_secs}s (killed)");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        };
        (
            std::fs::read_to_string(&out_file).unwrap_or_default(),
            std::fs::read_to_string(&err_file).unwrap_or_default(),
            status.code().unwrap_or(-1),
        )
    }

    fn compile_error(name: &str, src: &str) -> Vec<Diagnostic> {
        let dir = test_dir(name);
        let input = write_source(&dir, "bad.grass", src);
        let diags = compile_file(&input, &dir.join("out"), false).expect_err("must fail");
        let _ = std::fs::remove_dir_all(&dir);
        diags
    }

    #[test]
    fn move_and_revive() {
        // `b := a` shares; reassigning `a` releases its reference.
        // A double-free would abort in libc, so a clean exit is
        // evidence the counts are exact.
        let (stdout, code) = compile_and_run(
            "move-revive",
            "fn main() {\n    a := [1, 2, 3]\n    b := a\n    print(b)\n    a = [9, 9]\n    print(a)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[1, 2, 3]\n[9, 9]\n");
    }

    #[test]
    fn use_after_move_is_legal_sharing() {
        // v2.0.0 RC: `b := a` shares; `a` stays usable and a
        // write through `b` is visible through `a`.
        let (stdout, code) = compile_and_run(
            "use-after-move-legal",
            "fn main() {\n    a := [1, 2]\n    b := a\n    b[0] = 9\n    print(a)\n    print(b)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[9, 2]\n[9, 2]\n");
    }

    #[test]
    fn id_result_shares_argument() {
        // v2.0.0 RC: storing id(b) shares b; b stays usable.
        let (stdout, code) = compile_and_run(
            "id-share",
            "fn id(x) => x\nfn main() {\n    b := [1, 2, 3]\n    print(id(b))\n    c := id(b)\n    c[0] = 9\n    print(b)\n    print(c)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[1, 2, 3]\n[9, 2, 3]\n[9, 2, 3]\n");
    }

    #[test]
    fn element_is_borrowed_not_owned() {
        // row shares m[0]: m stays usable, and reassigning row
        // must not free m's element.
        let (stdout, code) = compile_and_run(
            "elem-borrow",
            "fn first(a) => a[0]\nfn main() {\n    m := [[1], [2]]\n    row := first(m)\n    row = [9]\n    print(row)\n    print(m[0])\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[9]\n[1]\n");
    }

    #[test]
    fn wrap_shares_its_argument() {
        // v2.0.0 RC: wrap(c) contains c itself, not a copy, and
        // c stays usable.
        let (stdout, code) = compile_and_run(
            "wrap-share",
            "fn wrap(x) => [x]\nfn main() {\n    c := [1, 2, 3]\n    w := wrap(c)\n    inner := w[0]\n    inner[0] = 9\n    print(c)\n    print(w[0])\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[9, 2, 3]\n[9, 2, 3]\n");
    }

    #[test]
    fn loop_declaration_drops_previous_iteration() {
        let (stdout, code) = compile_and_run(
            "loop-decl-drop",
            "fn main() {\n    i := 0\n    total := 0\n    while i < 100000 {\n        t := [i, i + 1]\n        total = total + t[0]\n        i = i + 1\n    }\n    print(total)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "4999950000\n");
    }

    #[test]
    fn temporaries_are_freed() {
        let (stdout, code) = compile_and_run(
            "temps",
            "fn id(x) => x\nfn main() {\n    print([7, 8, 9])\n    print(len([1, 2]))\n    print(id([1, 2]))\n    i := 0\n    while i < len([1, 2, 3]) {\n        i = i + 1\n    }\n    print(i)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[7, 8, 9]\n2\n[1, 2]\n3\n");
    }

    #[test]
    fn recursive_result_aliases_argument() {
        // grow may return its argument (or a fresh array): under
        // RC both are exact, and the argument stays usable.
        let (stdout, code) = compile_and_run(
            "grow",
            "fn grow(a, n) => if n == 0 { a } else { grow([7], n - 1) }\nfn main() {\n    a := [1]\n    b := grow(a, 2)\n    print(b)\n    print(a)\n    c := grow([5], 0)\n    print(c)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[7]\n[1]\n[5]\n");
    }

    #[test]
    fn branch_alias_keeps_original_usable() {
        // v2.0.0 RC: aliasing inside a branch does not move.
        let (stdout, code) = compile_and_run(
            "branch-alias",
            "fn main() {\n    a := [1]\n    c := true\n    if c {\n        b := a\n        b[0] = 9\n        print(b)\n    }\n    print(a)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[9]\n[9]\n");
    }

    #[test]
    fn error_declared_in_branch_used_after() {
        let diags = compile_error(
            "decl-branch",
            "fn main() {\n    c := true\n    if c {\n        a := [1]\n    }\n    print(a)\n}\n",
        );
        assert!(
            diags[0].message.contains("may not be initialized"),
            "{diags:?}"
        );
    }

    #[test]
    fn same_array_twice_in_one_literal_shares() {
        // v2.0.0 RC: [a, a] holds the same array twice; each
        // element reference is counted separately.
        let (stdout, code) = compile_and_run(
            "dup-share",
            "fn dup(a) => [a, a]\nfn main() { x := [1]; d := dup(x); first := d[0]; first[0] = 9; print(x); print(d[1]); print(len(d)) }\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[9]\n[9]\n2\n");
    }

    #[test]
    fn index_assign_through_alias() {
        let (stdout, code) = compile_and_run(
            "index-assign-alias",
            "fn main() {\n    a := [1]\n    b := a\n    a[0] = 9\n    print(b)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[9]\n");
    }

    #[test]
    fn numbers_still_copy() {
        // Counting tracks arrays only: numbers and strings copy.
        let (stdout, code) = compile_and_run(
            "numbers-copy",
            "fn id(x) => x\nfn main() {\n    x := 42\n    y := x\n    print(x)\n    print(y)\n    z := id(x)\n    print(x)\n    print(z)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "42\n42\n42\n42\n");
    }

    // ---- v0.6.1 audit round-4 regressions ----

    #[test]
    fn audit_sec1_if_value_mixing_move_and_borrow_does_not_free_element() {
        // SEC-1: `b := if c { x } else { m[0] }` claimed ownership,
        // so `b = [5]` freed m's element while m stayed live and
        // print(m[0]) read the next allocation ([777]).
        let (stdout, code) = compile_and_run(
            "audit-sec1",
            "fn main() {\n    m := [[1], [2]]\n    x := [9]\n    b := if 1 > 2 { x } else { m[0] }\n    b = [5]\n    c := [777]\n    print(m[0])\n    print(c)\n    print(b)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[1]\n[777]\n[5]\n");
        // Same hole through a function summary.
        let (stdout, code) = compile_and_run(
            "audit-sec1-fn",
            "fn pick(c, x, m) => if c { x } else { m[0] }\nfn main() {\n    m := [[1], [2]]\n    x := [9]\n    b := pick(1 > 2, x, m)\n    b = [5]\n    c := [777]\n    print(m[0])\n    print(b)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[1]\n[5]\n");
    }

    #[test]
    fn audit_h1_polymorphic_equality_rejects_arrays_and_strings() {
        for src in [
            "fn eq(a, b) => a == b\nfn main() { print(eq([1], [1])) }\n",
            "fn eq(a, b) => a == b\nfn main() { print(eq(\"a\", \"b\")) }\n",
            "fn eq(a, b) => a == b\nfn wrap(x) => eq(x, x)\nfn main() { print(wrap([1])) }\n",
        ] {
            let diags = compile_error("audit-h1", src);
            assert!(
                diags[0].message.contains("cannot compare"),
                "{src}: {diags:?}"
            );
        }
        let (stdout, code) = compile_and_run(
            "audit-h1-num",
            "fn eq(a, b) => a == b\nfn main() { print(eq(1, 1)) print(eq(true, false)) }\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "true\nfalse\n");
    }

    #[test]
    fn audit_m1_looking_through_if_value_borrows() {
        let (stdout, code) = compile_and_run(
            "audit-m1",
            "fn main() {\n    a := [1]\n    b := [2]\n    print(if true { a } else { b })\n    print(a)\n    print(len(if false { a } else { b }))\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[1]\n[1]\n1\n");
    }

    #[test]
    fn audit_m2_borrowed_literal_elements_are_not_moved() {
        let (stdout, code) = compile_and_run(
            "audit-m2",
            "fn first(a) => a[0]\nfn id(x) => x\nfn main() {\n    a := [1]\n    b := [2]\n    print(len([a, b]))\n    print(a)\n    x := first([a, b])\n    print(x)\n    a = [9]\n    print(x)\n    print(id([a, b])[0])\n    print(a)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "2\n[1]\n[1]\n[1]\n[9]\n[9]\n");
    }

    #[test]
    fn audit_m3_recursive_fresh_argument_is_owned() {
        // Output alone cannot prove the drop; a double-free or a
        // use-after-free would abort or corrupt. The leak itself
        // was measured by RSS in the audit; ownership here is what
        // makes the end-of-main / temporary drop exist.
        let (stdout, code) = compile_and_run(
            "audit-m3",
            "fn grow(a, n) => if n == 0 { a } else { grow([7], n - 1) }\nfn main() {\n    c := grow([5], 0)\n    print(c)\n    print(grow([6], 0))\n    a := [1]\n    b := grow(a, 2)\n    print(b)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[5]\n[6]\n[7]\n");
    }

    #[test]
    fn audit_l1_reassign_may_return_fresh_or_same() {
        let (stdout, code) = compile_and_run(
            "audit-l1",
            "fn pick(a, c) => if c { [9] } else { a }\nfn main() {\n    a := [1]\n    a = pick(a, true)\n    print(a)\n    a = pick(a, false)\n    print(a)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[9]\n[9]\n");
    }

    #[test]
    fn audit_l2_i64_min_literal() {
        let (stdout, code) = compile_and_run(
            "audit-l2",
            "fn main() { print(-9223372036854775808) print(9223372036854775807) }\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "-9223372036854775808\n9223372036854775807\n");
    }

    #[test]
    fn no_args_is_an_error() {
        let err = parse_args(&args(&[])).expect_err("no args must fail");
        assert!(err.contains("grassc"), "{err}");
    }

    // ---- v0.7 interactive decisions (inert under RC v2.0.0) ----

    const AMBIGUOUS: &str = "fn main() {\n    m := [[1], [2]]\n    x := [9]\n    b := if 1 > 2 { x } else { m[0] }\n    b[0] = 5\n    print(m[0])\n    print(b)\n}\n";

    #[test]
    fn decision_auto_inert_sharing() {
        // v2.0.0 RC: no ambiguous ownership, no decisions; b
        // shares m[0] so the write is visible in m.
        let dir = test_dir("decision-auto");
        let input = write_source(&dir, "prog.grass", AMBIGUOUS);
        let out = dir.join("prog");
        let decisions = compile_file(&input, &out, false).expect("compiles");
        assert!(decisions.is_empty(), "{decisions:?}");
        let (stdout, code) = run_binary(&out);
        assert_eq!(code, 0);
        assert_eq!(stdout, "[5]\n[5]\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decision_clone_policy_inert() {
        // Clone policy is accepted but inert under RC: sharing
        // semantics, no decisions.
        let dir = test_dir("decision-clone");
        let input = write_source(&dir, "prog.grass", AMBIGUOUS);
        let out = dir.join("prog");
        let policy = rc::Policy {
            ambiguous_ownership: Some(rc::Strategy::Clone),
        };
        let decisions =
            compile_file_with(&input, &out, false, rc::Mode::Auto, policy).expect("compiles");
        assert!(decisions.is_empty(), "{decisions:?}");
        let (stdout, code) = run_binary(&out);
        assert_eq!(code, 0);
        assert_eq!(stdout, "[5]\n[5]\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decision_reject_and_strict_inert() {
        // Reject policy and strict mode no longer refuse: there
        // is no ambiguous ownership left to reject.
        let dir = test_dir("decision-reject");
        let input = write_source(&dir, "prog.grass", AMBIGUOUS);
        let out = dir.join("prog");
        let policy = rc::Policy {
            ambiguous_ownership: Some(rc::Strategy::Reject),
        };
        let decisions = compile_file_with(&input, &out, false, rc::Mode::Auto, policy)
            .expect("reject policy is inert");
        assert!(decisions.is_empty(), "{decisions:?}");
        let decisions =
            compile_file_with(&input, &out, false, rc::Mode::Strict, rc::Policy::default())
                .expect("strict mode is inert");
        assert!(decisions.is_empty(), "{decisions:?}");
        let (stdout, code) = run_binary(&out);
        assert_eq!((stdout.as_str(), code), ("[5]\n[5]\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decision_interactive_inert() {
        let dir = test_dir("decision-interactive");
        let input = write_source(&dir, "prog.grass", AMBIGUOUS);
        let out = dir.join("prog");
        let decisions = compile_file_with(
            &input,
            &out,
            false,
            rc::Mode::Interactive,
            rc::Policy::default(),
        )
        .expect("compiles");
        assert!(decisions.is_empty(), "{decisions:?}");
        let (stdout, code) = run_binary(&out);
        assert_eq!((stdout.as_str(), code), ("[5]\n[5]\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn policy_file_parses_and_rejects_unknown() {
        let dir = test_dir("policy-parse");
        let good = write_source(
            &dir,
            "grass.policy",
            "# c\nambiguous-ownership = \"clone\"\n",
        );
        let policy = parse_policy(&good).expect("parses");
        assert_eq!(policy.ambiguous_ownership, Some(rc::Strategy::Clone));
        let bad = write_source(&dir, "bad.policy", "ambiguous-ownership = \"yolo\"\n");
        assert!(parse_policy(&bad).is_err());
        let unknown = write_source(&dir, "unknown.policy", "speed = \"fast\"\n");
        assert!(parse_policy(&unknown).is_err());
        // Audit SEC6-7: an explicitly named missing policy errors.
        assert!(parse_policy(&dir.join("nope.policy")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- v0.8 collections QoL ----

    #[test]
    fn logic_short_circuits() {
        let (stdout, code) = compile_and_run(
            "logic",
            "fn main() { x := 0 print(x != 0 && 10 / x > 1) print(true || 10 / x > 1) print(1 < 2 && 3 < 4 || false) }\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "false\ntrue\ntrue\n");
    }

    #[test]
    fn for_break_continue() {
        let (stdout, code) = compile_and_run(
            "for-break",
            "fn main() {\n    total := 0\n    for x in [5, 2, 8, 1, 9] {\n        if x == 8 { continue }\n        if x == 9 { break }\n        total = total + x\n    }\n    print(total)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "8\n");
    }

    #[test]
    fn break_outside_loop_errors() {
        let diags = compile_error("break-outside", "fn main() { break }\n");
        assert!(
            diags[0].message.contains("outside a loop"),
            "{}",
            diags[0].message
        );
    }

    #[test]
    fn push_grows_functionally() {
        let (stdout, code) = compile_and_run(
            "push-grow",
            "fn main() {\n    a := []\n    i := 0\n    while i < 5 { a = push(a, i * i) i = i + 1 }\n    print(a)\n    b := push(a, 99)\n    print(a)\n    print(b)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "[0, 1, 4, 9, 16]\n[0, 1, 4, 9, 16]\n[0, 1, 4, 9, 16, 99]\n"
        );
    }

    #[test]
    fn push_keeps_borrower_valid() {
        // b borrows m[0]; growing m must not free under b.
        let (stdout, code) = compile_and_run(
            "push-borrower",
            "fn main() {\n    m := [[1], [2]]\n    row := m[0]\n    m = push(m, [3])\n    print(row)\n    print(m[2])\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[1]\n[3]\n");
    }

    // ---- v0.9 block-bodied functions ----

    #[test]
    fn block_function_returns() {
        let (stdout, code) = compile_and_run(
            "block-fn",
            "fn classify(n) {\n    if n < 0 { return \"negative\" }\n    if n == 0 { return \"zero\" }\n    return \"positive\"\n}\nfn sum(a) {\n    total := 0\n    for x in a { total = total + x }\n    return total\n}\nfn main() { print(classify(0 - 5)) print(classify(0)) print(sum([1, 2, 3, 4])) }\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "negative\nzero\n10\n");
    }

    #[test]
    fn block_function_returning_owned_local() {
        // The returned local must not be dropped before the return.
        let (stdout, code) = compile_and_run(
            "block-fn-owned",
            "fn grow(a, v) {\n    b := push(a, v)\n    return b\n}\nfn main() { a := [1, 2] print(grow(a, 3)) print(a) }\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[1, 2, 3]\n[1, 2]\n");
    }

    #[test]
    fn missing_return_errors() {
        let diags = compile_error(
            "missing-return",
            "fn f(n) { if n > 0 { return 1 } }\nfn main() { print(f(1)) }\n",
        );
        assert!(
            diags[0].message.contains("without returning"),
            "{}",
            diags[0].message
        );
    }

    #[test]
    fn return_in_main_errors() {
        let diags = compile_error("return-main", "fn main() { return 1 }\n");
        assert!(
            diags[0].message.contains("block-bodied"),
            "{}",
            diags[0].message
        );
    }

    // ---- audit round 5 (v1.0.1) ----

    #[test]
    fn audit5_sec1_return_aliasing_call() {
        let (stdout, code) = compile_and_run(
            "audit5-sec1",
            "fn id(a) => a\nfn f() { x := [1, 2]; return id(x) }\nfn main() { r := f(); c := [777, 777]; print(r); print(c) }\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[1, 2]\n[777, 777]\n");
    }

    #[test]
    fn audit5_hb_borrowed_variable_move() {
        let (stdout, code) = compile_and_run(
            "audit5-hb",
            "fn main() {\n    m := [[1], [2]]\n    row := m[0]\n    b := row\n    b = [9]\n    print(m[0])\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[1]\n");
    }

    #[test]
    fn audit5_pick_polymorphic_no_clone_crash() {
        let (stdout, code) = compile_and_run(
            "audit5-pick",
            "fn pick(c, x, m) => if c { x } else { m[0] }\nfn main() { print(pick(1 > 2, 5, [7])) }\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "7\n");
    }

    #[test]
    fn audit5_for_variable_reusable() {
        let (stdout, code) = compile_and_run(
            "audit5-for-reuse",
            "fn main() { for x in [1, 2] { print(x) } for x in [3] { print(x) } }\n",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "1\n2\n3\n");
    }

    // ---- fuzzing (foundation): compiler must never panic ----

    /// Deterministic xorshift64* — reproducible fuzz corpus, no
    /// external crates, same cases on every machine and run.
    struct FuzzRng(u64);
    impl FuzzRng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545F4914F6CDD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// Frontend pipeline only (lex -> parse -> types -> RC
    /// placement). Codegen/link are exercised by compile_and_run
    /// tests; fuzzing targets the stages that consume untrusted
    /// source.
    fn fuzz_frontend(src: &str) {
        let Ok(tokens) = lexer::lex("fuzz.grass", src) else {
            return;
        };
        let Ok(program) = ast::parse("fuzz.grass", &tokens) else {
            return;
        };
        let Ok(hir) = types::typecheck("fuzz.grass", &program) else {
            return;
        };
        let _ = rc::lower(&hir);
    }

    #[test]
    fn fuzz_token_soup_never_panics() {
        const TOKENS: &[&str] = &[
            "fn",
            "main",
            "let",
            "mut",
            "if",
            "else",
            "while",
            "for",
            "in",
            "break",
            "continue",
            "return",
            "print",
            "len",
            "push",
            "has",
            "del",
            "true",
            "false",
            "x",
            "y",
            "a",
            "m",
            "f",
            "0",
            "1",
            "42",
            "9223372036854775807",
            "9223372036854775808",
            "\"s\"",
            "(",
            ")",
            "{",
            "}",
            "[",
            "]",
            ",",
            ";",
            ":",
            ":=",
            "=",
            "=>",
            "+",
            "-",
            "*",
            "/",
            "%",
            "==",
            "!=",
            "<",
            "<=",
            ">",
            ">=",
            "&&",
            "||",
            "#c\n",
        ];
        let mut rng = FuzzRng(0x9E3779B97F4A7C15);
        for case in 0..3000 {
            let n = 1 + rng.below(60);
            let mut src = String::new();
            for _ in 0..n {
                src.push_str(TOKENS[rng.below(TOKENS.len())]);
                src.push(' ');
            }
            let result = std::panic::catch_unwind(|| fuzz_frontend(&src));
            assert!(result.is_ok(), "panic on fuzz case {}: {:?}", case, src);
        }
    }

    #[test]
    fn fuzz_mutated_programs_never_panic() {
        const SEEDS: &[&str] = &[
            "fn main() { a := [1, 2, 3]; print(a[0] + len(a)) }",
            "fn id(a) => a\nfn f() { x := [1]; return id(x) }\nfn main() { print(f()) }",
            "fn pick(c, x, m) => if c { x } else { m[0] }\nfn main() { print(pick(true, [1], [[2]])) }",
            "fn main() { m := [[1], [2]]; for row in m { print(row) } }",
            "fn grow(a, v) { b := push(a, v); return b }\nfn main() { print(grow([1], 2)) }",
            "fn main() { x := 0; while x < 3 { x = x + 1; if x == 2 { continue } print(x) } }",
            "fn main() { m := {\"a\": [1]}; m[\"b\"] = [2]; print(has(m, \"a\")); print(del(m, \"b\")); for k in m { print(m[k]) } }",
        ];
        const CHARS: &[u8] = b"abcxyz01(){}[],;:=+-%<>!&|# \"\n";
        let mut rng = FuzzRng(0xD1B54A32D192ED03);
        for case in 0..3000 {
            let mut bytes = SEEDS[rng.below(SEEDS.len())].as_bytes().to_vec();
            for _ in 0..1 + rng.below(8) {
                match rng.below(3) {
                    0 if !bytes.is_empty() => {
                        let i = rng.below(bytes.len());
                        bytes[i] = CHARS[rng.below(CHARS.len())];
                    }
                    1 if !bytes.is_empty() => {
                        bytes.remove(rng.below(bytes.len()));
                    }
                    _ => {
                        let i = rng.below(bytes.len() + 1);
                        bytes.insert(i, CHARS[rng.below(CHARS.len())]);
                    }
                }
            }
            let src = String::from_utf8_lossy(&bytes).into_owned();
            let result = std::panic::catch_unwind(|| fuzz_frontend(&src));
            assert!(result.is_ok(), "panic on mutated case {}: {:?}", case, src);
        }
    }

    // ---- property tests: ownership invariants, reproducible ----

    /// Generated programs with known semantics: every array value is
    /// a sentinel the test computes independently. If ownership
    /// frees early (UAF/double-free), output diverges or the
    /// process dies — either way the test fails. Deterministic
    /// seed: same programs on every run and machine. This is
    /// dynamic detection over generated cases, not formal proof;
    /// the invariant (one owner, move nulls, borrowed never freed)
    /// lives in borrow.rs, these tests guard it against regression.
    // Sharded x5 (v2.4.1 speed): same 115 cases, same seed,
    // same shapes — each shard replays the RNG draws before
    // its range so case values are identical to the single
    // serial test; shards run in parallel across threads.
    #[test]
    fn property_ownership_sentinels_1() {
        property_ownership_sentinels_range(0, 23);
    }
    #[test]
    fn property_ownership_sentinels_2() {
        property_ownership_sentinels_range(23, 46);
    }
    #[test]
    fn property_ownership_sentinels_3() {
        property_ownership_sentinels_range(46, 69);
    }
    #[test]
    fn property_ownership_sentinels_4() {
        property_ownership_sentinels_range(69, 92);
    }
    #[test]
    fn property_ownership_sentinels_5() {
        property_ownership_sentinels_range(92, 115);
    }

    fn property_ownership_sentinels_range(start: usize, end: usize) {
        let mut rng = FuzzRng(0xA0761D6478BD642F);
        for _ in 0..start * 3 {
            rng.below(800);
        }
        for case in start..end {
            let a = 100 + rng.below(800) as i64;
            let b = 100 + rng.below(800) as i64;
            let c = 100 + rng.below(800) as i64;
            // Rotate through aliasing shapes that historically broke:
            // borrowed element + reassign holder, return aliasing
            // call, push under borrower, if-value owned/borrowed.
            let (src, expected) = match case % 23 {
                0 => (
                    format!(
                        "fn main() {{ m := [[{a}], [{b}]]; row := m[0]; h := row; h = [{c}]; print(m[0]); print(h) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                1 => (
                    format!(
                        "fn id(x) => x\nfn f() {{ x := [{a}, {b}]; return id(x) }}\nfn main() {{ r := f(); d := [{c}, {c}]; print(r); print(d) }}"
                    ),
                    format!("[{a}, {b}]\n[{c}, {c}]\n"),
                ),
                2 => (
                    format!(
                        "fn main() {{ m := [[{a}], [{b}]]; row := m[0]; m = push(m, [{c}]); print(row); print(m[2]); print(len(m)) }}"
                    ),
                    format!("[{a}]\n[{c}]\n3\n"),
                ),
                3 => (
                    format!(
                        "fn main() {{ m := [[{a}], [{b}]]; x := [{c}]; h := if 1 > 2 {{ x }} else {{ m[0] }}; h = [{b}]; print(m[0]); print(h) }}"
                    ),
                    format!("[{a}]\n[{b}]\n"),
                ),
                // Round-7 shapes (brief §0): join exact/element,
                // if-value borrowing, depth-3, for-store-out,
                // return container, index base call.
                4 => (
                    format!(
                        "fn f(a, m, c) {{ b := a; if c {{ b = m[0] }} return b }}\nfn main() {{ mm := [[{a}], [{b}]]; r := f([{c}], mm, true); r = [{b}]; e := [{c}]; print(mm[0]); print(e); print(r) }}"
                    ),
                    format!("[{a}]\n[{c}]\n[{b}]\n"),
                ),
                5 => (
                    format!(
                        "fn main() {{ print(if 1 < 2 {{ [{a}] }} else {{ [{b}] }}); print(len(if 1 < 2 {{ [{a}] }} else {{ [{b}] }})) }}"
                    ),
                    format!("[{a}]\n1\n"),
                ),
                6 => (
                    format!(
                        "fn main() {{ row := [[[{a}]]][0]; print(row[0]); b := [{c}]; for x in [[{a}], [{b}]] {{ b = x }} print(b) }}"
                    ),
                    format!("[{a}]\n[{b}]\n"),
                ),
                7 => (
                    format!(
                        "fn id(x) => x\nfn f() {{ x := [{a}]; return [id(x)] }}\nfn main() {{ r := f(); e := [{c}]; print(r[0]); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                8 => (
                    format!(
                        "fn first(a) => a[0]\nfn main() {{ row := first([[[{a}]]])[0]; e := [{c}]; print(row); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                // Round-8 shapes: stored push over fresh base
                // (SA8-1), polymorphic for-store-out (SA8-2).
                9 => (
                    format!(
                        "fn id(x) => x\nfn main() {{ r := id(push([[{a}]], [{b}])); e := [{c}]; print(r[0]); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                10 => (
                    format!(
                        "fn f(x) {{ b := [[0]]; for e in [[x]] {{ b = e }} return b }}\nfn main() {{ r := f([{a}]); e := [{c}]; print(r[0]); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                // Round-9 shapes: borrowed-result argument
                // (SEC9-1), for-store-out escape (SEC9-2), for over
                // borrowed result (SEC9-3), ambiguous container
                // escape (SA9-2), declared-leak container return
                // (SA9-3), depth index chain (SEC9-4).
                11 => (
                    format!(
                        "fn first(a) => a[0]\nfn f(x) => first(push([[x]], [x]))\nfn main() {{ r := f([{a}]); e := [{c}]; print(r[0]); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                12 => (
                    format!(
                        "fn f(x) {{ b := [[[0]]]; for e in [[x]] {{ b = [e] }} return b }}\nfn main() {{ r := f([{a}]); e := [{c}]; print(r[0][0]); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                13 => (
                    format!(
                        "fn first(a) => a[0]\nfn f(x) {{ b := [[0]]; for e in first(push([[[x]]], [[x]])) {{ b = e }} return b }}\nfn main() {{ r := f([{a}]); e := [{c}]; print(r[0]); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                14 => (
                    format!(
                        "fn f(a, c) {{ x := [{a}]; b := if c {{ a }} else {{ x }}; return [b] }}\nfn main() {{ m := [[{b}]]; r := f(m[0], false); e := [{c}]; print(r[0]); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                15 => (
                    format!(
                        "fn id(x) => x\nfn f(a) {{ x := [a]; return [id(x)] }}\nfn main() {{ r := f([{a}]); e := [{c}]; print(r[0][0]); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                16 => (
                    format!(
                        "fn id(x) => x\nfn main() {{ r := id([[ [{a}] ]])[0][0]; e := [{c}]; print(r); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                // Round-10 shapes: contained borrowed element
                // (SEC10-1), laundered borrowed result (SEC10-2),
                // unrelated-argument proof (SA10-1), AliasAny
                // CloneFree (SA10-2), push base, mention-only.
                17 => (
                    format!(
                        "fn wrap(a) => [a]\nfn f(a) {{ b := wrap(a[0]); return b }}\nfn main() {{ r := f([[{a}]]); e := [{c}]; print(r[0]); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                18 => (
                    format!(
                        "fn wrap(a) => [a]\nfn first(a) => a[0]\nfn f(x) {{ b := wrap(first([[x]])); return b }}\nfn main() {{ r := f([{a}]); e := [{c}]; print(r[0][0]); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                19 => (
                    format!(
                        "fn pick(a, b) => a[0]\nfn f(x) {{ c := pick(x, [[{b}]]); return c }}\nfn main() {{ r := f([{a}]); e := [{c}]; print(r); print(e) }}"
                    ),
                    format!("{a}\n[{c}]\n"),
                ),
                20 => (
                    format!(
                        "fn grow(a, n) => if n == 0 {{ a }} else {{ grow(push(a, [{b}]), n - 1) }}\nfn main() {{ b := [[0]]; for e in [[[{a}]]] {{ b = grow(e, 0); c := [{c}]; print(e[0]); print(b[0]); print(c) }} }}"
                    ),
                    format!("[{a}]\n[{a}]\n[{c}]\n"),
                ),
                21 => (
                    format!(
                        "fn f(a) {{ b := push(a, [{b}]); return b }}\nfn main() {{ r := f([[{a}]]); e := [{c}]; print(r[0]); print(e) }}"
                    ),
                    format!("[{a}]\n[{c}]\n"),
                ),
                _ => (
                    format!(
                        "fn wrap(a) => [a]\nfn main() {{ for e in [[{a}]] {{ c := wrap(len(e)); print(c[0]) }} }}"
                    ),
                    "1\n".to_string(),
                ),
            };
            let (stdout, code) = compile_and_run(&format!("prop-own-{case}"), &src);
            assert_eq!(code, 0, "case {case} src: {src}");
            assert_eq!(stdout, expected, "case {case} src: {src}");
        }
    }

    /// Loop-carried ownership: declaration inside a loop body drops
    /// the previous iteration's array exactly once. Sentinel sum
    /// must be exact across many iterations (a double-free would
    /// crash or corrupt; a leak is not detected here by design).
    #[test]
    fn property_loop_ownership_sum() {
        let mut rng = FuzzRng(0xE7037ED1A0B428DB);
        for case in 0..10 {
            let n = 50 + rng.below(200) as i64;
            let src = format!(
                "fn main() {{ total := 0; i := 0; while i < {n} {{ a := [i, i + 1]; b := a; total = total + b[0] + b[1]; i = i + 1 }} print(total) }}"
            );
            let expected: i64 = (0..n).map(|i| 2 * i + 1).sum();
            let (stdout, code) = compile_and_run(&format!("prop-loop-{case}"), &src);
            assert_eq!(code, 0, "case {case}");
            assert_eq!(stdout, format!("{expected}\n"), "case {case}");
        }
    }

    // ---- golden diagnostics: error text is a contract ----

    /// Exact diagnostic messages for the errors users actually hit.
    /// If wording changes, this test fails and the change must be
    /// deliberate (update the golden string in the same commit).
    #[test]
    fn golden_diagnostics() {
        fn first_diag(src: &str) -> String {
            let dir = std::env::temp_dir().join("grass-golden");
            std::fs::create_dir_all(&dir).unwrap();
            let input = dir.join("golden.grass");
            let output = dir.join("golden-bin");
            std::fs::write(&input, src).unwrap();
            match compile_file(&input, &output, false) {
                Ok(_) => panic!("expected compile error for: {src}"),
                Err(diags) => format!(
                    "{}:{}: {}",
                    diags[0].line, diags[0].column, diags[0].message
                ),
            }
        }
        let cases: &[(&str, &str)] = &[
            (
                "fn main() { print(y) }",
                "1:19: variable 'y' is not declared (declare it first with 'y := ...' or 'let y = ...')",
            ),
            (
                "fn main() { if true { a := [1] } print(a) }",
                "1:40: variable 'a' may not be initialized here (it is declared inside a branch or loop that may not run; declare it before the branch instead)",
            ),
            (
                "fn main() { let a = [1]; a[0] = 2 }",
                "1:26: cannot assign to an element of 'a': 'a' is immutable (declared with 'let'; use 'a := [...]' or 'let mut a = [...]' to make it mutable)",
            ),
            (
                "fn main() { break }",
                "1:13: 'break' outside a loop",
            ),
            (
                "fn f() { x := 1 }\nfn main() { print(f()) }",
                "1:4: function 'f' may finish without returning (every path needs a 'return')",
            ),
            (
                "fn main() { let m = {\"a\": 1}; m[\"b\"] = 2 }",
                "1:31: cannot assign to an entry of 'm': 'm' is immutable (declared with 'let'; use 'm := {...}' or 'let mut m = {...}' to make it mutable)",
            ),
            (
                "fn main() { m := {\"a\": 1, \"b\": \"x\"}; print(m) }",
                "1:32: map values must all have the same type (found an integer and a string; Grass maps are homogeneous — use json_parse for mixed JSON values)",
            ),
        ];
        for (src, expected) in cases {
            assert_eq!(&first_diag(src), expected, "src: {src}");
        }
    }
    // ---- audit round 6 (v1.0.2): tests written first, proven
    // failing at 46a7703 before the fix ----

    fn compile_and_run_policy(name: &str, src: &str, strategy: rc::Strategy) -> (String, i32) {
        let dir = test_dir(name);
        let input = write_source(&dir, "prog.grass", src);
        let out = dir.join("prog");
        compile_file_with(
            &input,
            &out,
            false,
            rc::Mode::Auto,
            rc::Policy {
                ambiguous_ownership: Some(strategy),
            },
        )
        .expect("program must compile");
        let result = run_binary(&out);
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    /// Leak assertion. A per-call leak (~26 B/call x 2M = ~52 MB)
    /// must fail; a leak-free loop stays flat. Two mechanisms:
    ///
    /// - VA cap (preferred, unchanged on glibc/VM): `ulimit -v`
    ///   (RLIMIT_AS); a leaking program dies on OOM.
    /// - RSS growth (fallback): poll VmRSS in /proc/<pid>/status
    ///   and fail if peak-minus-minimum growth exceeds cap/2.
    ///   Needed on Termux/Android, where bionic/Scudo virtual-
    ///   address reservations exceed a 48 MB RLIMIT_AS before
    ///   main() runs, so even a trivial program cannot start
    ///   under the cap (phone evidence v2.0.0: all 12 capped
    ///   tests exit 2, empty stdout; every other test passed).
    ///   RSS growth still bites there: leaked blocks are touched,
    ///   so resident memory grows ~52 MB however much VA the
    ///   allocator pre-reserved. Minimum (not first) sample is
    ///   the baseline, so a pre-exec fork image of the test
    ///   process cannot mask growth.
    ///
    /// The mode is chosen by probing: a trivial allocating
    /// program must start and print under the cap, else RSS mode.
    /// GRASS_LEAK_CAP_MODE=va|rss forces a mode (debugging and
    /// proving the RSS path bites on the VM). If neither mechanism
    /// can run, the helper panics — a leak test must never pass
    /// silently because the platform could not enforce it.
    #[derive(Clone, Copy, PartialEq)]
    enum CapMode {
        Va,
        Rss,
    }

    fn cap_mode(cap_kb: u64) -> CapMode {
        use std::collections::HashMap;
        use std::sync::{Mutex, OnceLock};
        if let Ok(forced) = std::env::var("GRASS_LEAK_CAP_MODE") {
            return match forced.as_str() {
                "va" => CapMode::Va,
                "rss" => CapMode::Rss,
                other => panic!("GRASS_LEAK_CAP_MODE={other:?}: expected \"va\" or \"rss\""),
            };
        }
        static CACHE: OnceLock<Mutex<HashMap<u64, CapMode>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(mode) = cache.lock().unwrap().get(&cap_kb) {
            return *mode;
        }
        // Probe outside the lock: compiling takes a moment and
        // parallel capped tests should not serialize on it. Two
        // probes racing is harmless (same answer, own temp dirs).
        let dir = test_dir("cap-probe");
        let input = write_source(&dir, "probe.grass", "fn main() { a := [7]; print(a[0]) }");
        let out = dir.join("probe");
        compile_file(&input, &out, false).expect("cap probe must compile");
        let script = format!("ulimit -v {cap_kb} && exec {}", out.display());
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(script);
        let (probe_stdout, probe_code) =
            run_bounded_capture(cmd, &dir.join("probe.stdout"), "cap probe", 30);
        let _ = std::fs::remove_dir_all(&dir);
        let mode = match (probe_code, probe_stdout.as_str()) {
            (0, "7\n") => CapMode::Va,
            // Cannot start under the cap on this platform (Termux/
            // bionic VA reservations): fall back to RSS growth.
            _ => CapMode::Rss,
        };
        cache.lock().unwrap().insert(cap_kb, mode);
        mode
    }

    /// Parse VmRSS (KB) from /proc/<pid>/status contents.
    fn parse_vmrss_kb(status: &str) -> Option<u64> {
        status.lines().find_map(|line| {
            line.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
    }

    /// RSS growth (KB): largest rise above the minimum sample
    /// seen so far. The running minimum is the post-exec
    /// baseline (a pre-exec fork image is large, then RSS drops
    /// at exec); growth before that drop does not count.
    fn rss_growth_kb(samples: &[u64]) -> Option<u64> {
        let mut min_so_far = *samples.first()?;
        let mut growth = 0;
        for &kb in samples {
            min_so_far = min_so_far.min(kb);
            growth = growth.max(kb - min_so_far);
        }
        Some(growth)
    }

    fn run_rss_capped(out: &Path, cap_kb: u64) -> (String, i32) {
        run_rss_capped_env(out, cap_kb, &[])
    }

    fn run_rss_capped_env(out: &Path, cap_kb: u64, envs: &[(&str, &Path)]) -> (String, i32) {
        // Stdout goes to a file, never a pipe read after exit
        // (v2.1.5): the pipe version deadlocked on any program
        // printing more than the pipe buffer (~64 KB) — child
        // blocks on write, parent polls try_wait forever. That
        // is exactly the 2026-12-18 phone hang: Termux forces
        // RSS mode, and audit212_f1_for_name_reuse's leak loop
        // prints 200k lines. VM runs VA mode (`.output()` drains
        // concurrently), so it never showed there. Reproduced on
        // x86 with GRASS_LEAK_CAP_MODE=rss. A 120s deadline also
        // bounds the wait itself, like run_binary_timeout.
        let allowance_kb = cap_kb / 2;
        let out_file = out.with_extension("rss-stdout");
        let stdout_file = std::fs::File::create(&out_file).expect("create RSS stdout capture");
        // Stderr to a file too, surfaced on nonzero exit:
        // discarding it made the v3.27 phone failure
        // (empty stdout, exit 1) undiagnosable from the
        // screenshot — the fatal message was the evidence.
        let err_file = out.with_extension("rss-stderr");
        let stderr_file = std::fs::File::create(&err_file).expect("create RSS stderr capture");
        let mut command = Command::new(out);
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command
            .stdout(stdout_file)
            .stderr(stderr_file)
            .spawn()
            .expect("run RSS-capped program");
        let pid = child.id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        let mut samples: Vec<u64> = Vec::new();
        let status = loop {
            if let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/status")) {
                if let Some(kb) = parse_vmrss_kb(&text) {
                    samples.push(kb);
                }
            }
            match child.try_wait().expect("wait RSS-capped program") {
                Some(status) => break status,
                None => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        let partial = std::fs::read_to_string(&out_file).unwrap_or_default();
                        panic!(
                            "RSS-capped program {} timed out after 120s \
                             (killed); partial stdout tail: {:?}",
                            out.display(),
                            &partial[partial.len().saturating_sub(200)..]
                        );
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        };
        let stdout = std::fs::read_to_string(&out_file).unwrap_or_default();
        let _ = std::fs::remove_file(&out_file);
        let stderr = std::fs::read_to_string(&err_file).unwrap_or_default();
        let _ = std::fs::remove_file(&err_file);
        if status.code() != Some(0) && !stderr.is_empty() {
            eprintln!(
                "RSS-capped program {} exited {:?}; stderr tail: {:?}",
                out.display(),
                status.code(),
                &stderr[stderr.len().saturating_sub(500)..]
            );
        }
        let growth = rss_growth_kb(&samples).unwrap_or_else(|| {
            panic!(
                "leak test cannot enforce on this platform: VA cap \
                 probe failed and no VmRSS samples could be read \
                 from /proc/{pid}/status; refusing to pass silently"
            )
        });
        assert!(
            growth <= allowance_kb,
            "leak: RSS grew {growth} KB (min {} KB, peak {} KB, \
             {} samples), allowance {allowance_kb} KB (cap {cap_kb} KB)",
            samples.iter().min().unwrap(),
            samples.iter().max().unwrap(),
            samples.len()
        );
        (stdout, status.code().unwrap_or(-1))
    }

    fn compile_and_run_capped(name: &str, src: &str, cap_kb: u64) -> (String, i32) {
        compile_and_run_capped_mode(name, src, cap_kb, None)
    }

    /// `force` pins the enforcement mechanism instead of
    /// probing. The HTTP leak test forces RSS: in VA mode
    /// the 32 MiB RLIMIT_AS floor lets a ~20 KiB/fetch leak
    /// (~20 MB over 1000 fetches) pass on Linux, while the
    /// RSS allowance (cap/2 = 16 MB) catches it — the
    /// v2.3.1 audit bisected the VA detection floor to
    /// 20-24 MB cumulative. RSS is also what the phone
    /// enforces, so the gate now measures the same thing
    /// on both platforms.
    fn compile_and_run_capped_mode(
        name: &str,
        src: &str,
        cap_kb: u64,
        force: Option<CapMode>,
    ) -> (String, i32) {
        compile_and_run_capped_env(name, src, cap_kb, force, &[])
    }

    /// Like `compile_and_run_capped_mode`, with extra
    /// environment for the child only. The HTTP leak test
    /// passes SSL_CERT_FILE this way: setting it on this
    /// process raced the other parallel HTTP tests, whose
    /// children inherited it and then lost it mid-flight
    /// (v3.2.0 gate flake at threads=4).
    fn compile_and_run_capped_env(
        name: &str,
        src: &str,
        cap_kb: u64,
        force: Option<CapMode>,
        envs: &[(&str, &Path)],
    ) -> (String, i32) {
        let dir = test_dir(name);
        let input = write_source(&dir, "prog.grass", src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let result = match force.unwrap_or_else(|| cap_mode(cap_kb)) {
            CapMode::Va => {
                let script = format!("ulimit -v {cap_kb} && exec {}", out.display());
                let mut cmd = Command::new("sh");
                for (key, value) in envs {
                    cmd.env(key, value);
                }
                cmd.arg("-c").arg(script);
                run_bounded_capture(
                    cmd,
                    &dir.join("prog.stdout"),
                    &format!("VA-capped program {name}"),
                    120,
                )
            }
            CapMode::Rss => run_rss_capped_env(&out, cap_kb, envs),
        };
        let _ = std::fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn rss_growth_uses_minimum_as_baseline() {
        // Pre-exec fork image (large), post-exec baseline, leak.
        assert_eq!(
            rss_growth_kb(&[200_000, 3_000, 4_000, 60_000]),
            Some(57_000)
        );
        assert_eq!(rss_growth_kb(&[3_000, 3_500]), Some(500));
        assert_eq!(rss_growth_kb(&[]), None);
        assert_eq!(
            parse_vmrss_kb("Name:\tprog\nVmRSS:\t   12345 kB\nVmHWM:\t 20000 kB\n"),
            Some(12345)
        );
        assert_eq!(parse_vmrss_kb("Name:\tprog\n"), None);
    }

    #[test]
    fn audit6_sec4_fresh_literal_element() {
        for (name, src, expected) in [
            (
                "a6-4a",
                "fn main() { row := [[1], [2]][0]; print(row) }",
                "[1]\n",
            ),
            (
                "a6-4b",
                "fn first(a) => a[0]\nfn main() { r := first([[7]]); print(r) }",
                "[7]\n",
            ),
            ("a6-4c", "fn main() { print([[1], [2]][0]) }", "[1]\n"),
            (
                "a6-4d",
                "fn main() { a := [1]; row := [a, [2]][0]; print(row) }",
                "[1]\n",
            ),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
    }

    #[test]
    fn audit6_sec5_for_fresh_and_siblings() {
        let (stdout, code) = compile_and_run(
            "a6-5a",
            "fn main() { for x in [[1], [2]] { b := x; print(b) } }",
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "[1]\n[2]\n");
        for (name, src) in [
            ("a6-5b", "fn main() { m := [[1], [2]]; row := [m[0]][0]; b := row; b = [9]; print(m[0]) }"),
            ("a6-5c", "fn main() { m := [[1], [2]]; row := push([], m[0])[0]; b := row; b = [9]; print(m[0]) }"),
            ("a6-5d", "fn wrap(x) => [x]\nfn main() { m := [[1], [2]]; row := wrap(m[0])[0]; b := row; b = [9]; print(m[0]) }"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, "[1]\n", "{name}");
        }
    }

    #[test]
    fn audit6_sec1_return_index_literal() {
        for (name, src) in [
            ("a6-1a", "fn f() { x := [1, 2]; return [x, [9]][0] }\nfn main() { r := f(); c := [777, 777]; print(r); print(c) }"),
            ("a6-1b", "fn f() { x := [1, 2]; return [x][0] }\nfn main() { r := f(); c := [777, 777]; print(r); print(c) }"),
            ("a6-1c", "fn f() { x := [1, 2]; b := [x, [9]]; return b[0] }\nfn main() { r := f(); c := [777, 777]; print(r); print(c) }"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, "[1, 2]\n[777, 777]\n", "{name}");
        }
    }

    #[test]
    fn audit6_sec2_summary_fresh_param_alias() {
        for (name, src) in [
            ("a6-2a", "fn f(a) { b := a; return b }\nfn main() { m := [[1], [2]]; r := f(m[0]); r = [9]; print(m[0]) }"),
            ("a6-2b", "fn f(a, c) { x := [3]; return if c { a } else { x } }\nfn main() { m := [[1], [2]]; r := f(m[0], true); r = [9]; print(m[0]) }"),
            ("a6-2c", "fn id(x) => x\nfn f(a) { return id(a) }\nfn main() { m := [[1], [2]]; r := f(m[0]); r = [9]; print(m[0]) }"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, "[1]\n", "{name}");
        }
    }

    #[test]
    fn audit6_sec3_ambiguous_move() {
        for (name, src) in [
            ("a6-3a", "fn main() { m := [[1], [2]]; b := [3]; if 1 < 2 { b = m[0] } d := b; d = [9]; print(m[0]) }"),
            ("a6-3b", "fn id(x) => x\nfn main() { m := [[1], [2]]; b := [3]; if 1 < 2 { b = m[0] } c := id(b); c = [9]; print(m[0]) }"),
            ("a6-3c", "fn f(a, c) { b := [3]; if c { b = a } return b }\nfn main() { m := [[1], [2]]; r := f(m[0], true); r = [9]; print(m[0]) }"),
            ("a6-3d", "fn main() { m := [[1], [2]]; b := [3]; i := 0; while i < 1 { b = m[0]; i = i + 1 } d := b; d = [9]; print(m[0]) }"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, "[1]\n", "{name}");
        }
    }

    #[test]
    fn audit6_sa3_self_assignment() {
        for (name, src, expected) in [
            ("a6-sa3a", "fn main() { row := [[1], [2]][0]; row = push([], row)[0]; print(row) }", "[1]\n"),
            ("a6-sa3b", "fn wrap(x) => [x]\nfn main() { row := [[1], [2]][0]; row = wrap(row)[0]; print(row) }", "[1]\n"),
            ("a6-sa3c", "fn f(a) { a = push([], a)[0]; return a }\nfn main() { m := [[1], [2]]; print(f(m[0])); print(m[0]) }", "[1]\n[1]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
    }

    #[test]
    fn audit6_sa4_conditional_return_no_leak() {
        let (stdout, code) = compile_and_run_capped(
            "a6-sa4",
            "fn f(c) { x := [1]; y := [2]; return if c { x } else { y } }\nfn main() { i := 0; s := 0; while i < 2000000 { r := f(i % 2 == 0); s = s + r[0]; i = i + 1 } print(s) }",
            49152,
        );
        assert_eq!(code, 0, "stdout: {stdout}");
        assert_eq!(stdout, "3000000\n");
    }

    #[test]
    fn audit5_sec2_clone_policy_inert_under_rc() {
        // Clone policy used to change semantics; under RC it is
        // inert and sharing/write-through always applies.
        let src = "fn pick(c, x, m) => if c { x } else { m[0] }\nfn main() { print(pick(1 > 2, 5, [7])) }";
        let (stdout, code) = compile_and_run_policy("a5-clone-int", src, rc::Strategy::Clone);
        assert_eq!(code, 0);
        assert_eq!(stdout, "7\n");
        let src = "fn pick(c, x, m) => if c { x } else { m[0] }\nfn main() { print(pick(1 > 2, \"hi\", [\"yo\"])) }";
        let (stdout, code) = compile_and_run_policy("a5-clone-str", src, rc::Strategy::Clone);
        assert_eq!(code, 0);
        assert_eq!(stdout, "yo\n");
        let src = "fn main() { m := [[1], [5]]; x := [9]; b := if 1 > 2 { x } else { m[0] }; b[0] = 42; print(m[0]); print(b) }";
        let (stdout, code) = compile_and_run_policy("a5-clone-arr", src, rc::Strategy::Clone);
        assert_eq!(code, 0);
        assert_eq!(stdout, "[42]\n[42]\n");
    }

    #[test]
    fn audit6_ma_moved_in_owned_no_leak() {
        let (stdout, code) = compile_and_run_capped(
            "a6-ma",
            "fn grow(a, v) { b := push(a, v); return b }\nfn main() { i := 0; s := 0; while i < 2000000 { r := grow([1], 2); s = s + r[1]; i = i + 1 } print(s) }",
            49152,
        );
        assert_eq!(code, 0, "stdout: {stdout}");
        assert_eq!(stdout, "4000000\n");
    }

    // ---- audit round 7 (v1.0.3): tests written first, proven
    // failing at b1d5bf1 before the fix (see commit message) ----

    #[test]
    fn audit7_sec1_exact_alias_join() {
        for (name, src, expected) in [
            ("a7-1a", "fn f(a, m, c) { b := a; if c { b = m[0] } return b }\nfn main() { mm := [[1], [2]]; r := f([9], mm, true); r = [8]; e := [777]; print(mm[0]); print(e); print(r) }", "[1]\n[777]\n[8]\n"),
            ("a7-1b", "fn f(a, m, c) { b := m[0]; if c { b = a } return b }\nfn main() { mm := [[1], [2]]; r := f([9], mm, false); r = [8]; e := [777]; print(mm[0]); print(e); print(r) }", "[1]\n[777]\n[8]\n"),
            ("a7-1c", "fn f(a, m, c) { b := [0]; if c { b = a } else { b = m[0] } return b }\nfn main() { mm := [[1], [2]]; r := f([9], mm, false); r = [8]; e := [777]; print(mm[0]); print(e); print(r) }", "[1]\n[777]\n[8]\n"),
            ("a7-1d", "fn f(a, m) { b := a; i := 0; while i < 1 { b = m[0]; i = i + 1 } return b }\nfn main() { mm := [[1], [2]]; r := f([9], mm); r = [8]; e := [777]; print(mm[0]); print(e); print(r) }", "[1]\n[777]\n[8]\n"),
            ("a7-1e", "fn f(a, m) { b := a; for x in m { b = x } return b }\nfn main() { mm := [[1], [2]]; r := f([9], mm); r = [8]; e := [777]; print(mm[1]); print(e); print(r) }", "[2]\n[777]\n[8]\n"),
            ("a7-1f", "fn id(x) => x\nfn f(a, m, c) { b := a; if c { b = m[0] } d := b; return id(d) }\nfn main() { mm := [[1], [2]]; r := f([9], mm, true); r = [8]; e := [777]; print(mm[0]); print(e); print(r) }", "[1]\n[777]\n[8]\n"),
            // Controls: exact+fresh, exact+local, two exact params,
            // direct return-if (already sound).
            ("a7-1g", "fn f(a, c) { b := a; if c { b = [5] } return b }\nfn main() { r := f([9], false); print(r); r = [8]; print(r) }", "[9]\n[8]\n"),
            ("a7-1h", "fn f(a, d, c) { b := a; if c { b = d } return b }\nfn main() { r := f([9], [7], true); print(r) }", "[7]\n"),
            ("a7-1i", "fn f(a, m, c) { return if c { a } else { m[0] } }\nfn main() { mm := [[1], [2]]; r := f([9], mm, false); r = [8]; print(mm[0]); print(r) }", "[1]\n[8]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
    }

    #[test]
    fn audit7_sec2_if_value_borrowing() {
        for (name, src, expected) in [
            (
                "a7-2a",
                "fn main() { print(if 1 < 2 { [1] } else { [2] }) }",
                "[1]\n",
            ),
            (
                "a7-2b",
                "fn main() { print(len(if 1 < 2 { [7] } else { [8] })) }",
                "1\n",
            ),
            (
                "a7-2c",
                "fn main() { a := [3]; print(if 1 < 2 { [1] } else { a }); print(a) }",
                "[1]\n[3]\n",
            ),
            (
                "a7-2d",
                "fn main() { m := [[4]]; print(if 1 > 2 { [1] } else { m[0] }); print(m[0]) }",
                "[4]\n[4]\n",
            ),
            (
                "a7-2e",
                "fn show(x) => len(x)\nfn main() { print(show(if 1 < 2 { [1, 2] } else { [3] })) }",
                "2\n",
            ),
            (
                "a7-2f",
                "fn main() { print([if 1 < 2 { [5] } else { [6] }, [777]][0]) }",
                "[5]\n",
            ),
            (
                "a7-2g",
                "fn main() { print(push(if 1 < 2 { [1] } else { [2] }, 9)) }",
                "[1, 9]\n",
            ),
            (
                "a7-2h",
                "fn main() { for x in if 1 < 2 { [[1]] } else { [[2]] } { print(x) } }",
                "[1]\n",
            ),
            (
                "a7-2i",
                "fn main() { print((if 1 < 2 { [[1]] } else { [[2]] })[0]) }",
                "[1]\n",
            ),
            (
                "a7-2j",
                "fn main() { b := if 1 < 2 { [7] } else { [8] }; print(b) }",
                "[7]\n",
            ),
            (
                "a7-2k",
                "fn id(x) => x\nfn main() { print(id(if 1 < 2 { [7] } else { [8] })) }",
                "[7]\n",
            ),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
    }

    #[test]
    fn audit7_sec3_depth3_and_store_out() {
        for (name, src, expected) in [
            ("a7-3a", "fn main() { row := [[[1]]][0]; print(row[0]) }", "[1]\n"),
            ("a7-3b", "fn main() { row := [[[1]]][0][0]; print(row) }", "[1]\n"),
            ("a7-3c", "fn main() { b := [0]; for x in [[1], [2]] { b = x } print(b) }", "[2]\n"),
            ("a7-3d", "fn id(x) => x\nfn main() { row := id([[[1]]])[0]; print(row[0]) }", "[1]\n"),
            ("a7-3e", "fn main() { c := [[[1]]]; print(c[0][0]) }", "[1]\n"),
            ("a7-3f", "fn main() { print([[[1]]][0][0]) }", "[1]\n"),
            ("a7-3g", "fn main() { row := [[1], [2]][0]; print(row) }", "[1]\n"),
            ("a7-3h", "fn main() { b := [0]; m := [[1], [2]]; for x in m { b = x } print(b); print(m[1]) }", "[2]\n[2]\n"),
            ("a7-3i", "fn main() { c := [[0]]; for x in [[1], [2]] { c[0] = x } print(c[0]) }", "[2]\n"),
            ("a7-3j", "fn main() { row := [[[[1]]]][0]; print(row[0][0]) }", "[1]\n"),
            ("a7-3k", "fn main() { for x in [[1], [2]] { for x in [[3]] { print(x) } print(x) } }", "[3]\n[1]\n[3]\n[2]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
    }

    #[test]
    fn audit7_sa4_sa2_return_container_and_index_base() {
        for (name, src, expected) in [
            ("a7-4a", "fn id(x) => x\nfn f() { x := [1]; return [id(x)] }\nfn main() { r := f(); e := [777]; print(r[0]); print(e) }", "[1]\n[777]\n"),
            ("a7-4b", "fn id(x) => x\nfn f() { x := [1]; return push([], id(x)) }\nfn main() { r := f(); e := [777]; print(r[0]); print(e) }", "[1]\n[777]\n"),
            ("a7-4c", "fn id(x) => x\nfn wrap(x) => [x]\nfn f() { x := [1]; return wrap(id(x)) }\nfn main() { r := f(); e := [777]; print(r[0]); print(e) }", "[1]\n[777]\n"),
            ("a7-4d", "fn first(a) => a[0]\nfn main() { row := first([[[7]]])[0]; e := [777]; print(row); print(e) }", "[7]\n[777]\n"),
            ("a7-4f", "fn id(x) => x\nfn f() { x := [1]; return [[id(x)]] }\nfn main() { r := f(); e := [777]; print(r[0][0]); print(e) }", "[1]\n[777]\n"),
            ("a7-4e", "fn id(x) => x\nfn f(c) { x := [1]; return if c { [id(x)] } else { [[9]] } }\nfn main() { r := f(true); e := [777]; print(r[0]); print(e); r2 := f(false); print(r2[0]) }", "[1]\n[777]\n[9]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
    }

    #[test]
    fn audit7_leak_shapes_flat() {
        // SEC7-4: first([[7]]) in a loop must not leak per call.
        let (stdout, code) = compile_and_run_capped(
            "a7-leak-first",
            "fn first(a) => a[0]\nfn main() { i := 0; s := 0; while i < 2000000 { r := first([[7]]); s = s + r[0]; i = i + 1 } print(s) }",
            49152,
        );
        assert_eq!(code, 0, "stdout: {stdout}");
        assert_eq!(stdout, "14000000\n");
        // SA7-5: mixed param/local return must not leak per call.
        let (stdout, code) = compile_and_run_capped(
            "a7-leak-mixed",
            "fn f(a, c) { x := [3]; return if c { a } else { x } }\nfn main() { m := [[1]]; i := 0; s := 0; while i < 2000000 { r := f(m[0], false); s = s + r[0]; i = i + 1 } print(s); print(m[0]) }",
            49152,
        );
        assert_eq!(code, 0, "stdout: {stdout}");
        assert_eq!(stdout, "6000000\n[1]\n");
        // SA-4 id/mixed forms (brief §0 missing tests).
        let (stdout, code) = compile_and_run_capped(
            "a7-leak-sa4id",
            "fn id(x) => x\nfn f(c) { x := [1]; return if c { id(x) } else { [9] } }\nfn main() { i := 0; s := 0; while i < 2000000 { r := f(i % 2 == 0); s = s + r[0]; i = i + 1 } print(s) }",
            49152,
        );
        assert_eq!(code, 0, "stdout: {stdout}");
        assert_eq!(stdout, "10000000\n");
    }

    #[test]
    fn audit7_missing_round6_tests() {
        // pick with literal arguments (SEC6-4), auto and clone.
        let src = "fn pick(c, x, m) => if c { x } else { m[0] }\nfn main() { print(pick(true, [5], [[7]])); print(pick(false, [5], [[7]])) }";
        let (stdout, code) = compile_and_run("a7-pick-lit", src);
        assert_eq!((stdout.as_str(), code), ("[5]\n[7]\n", 0));
        let (stdout, code) = compile_and_run_policy("a7-pick-lit-clone", src, rc::Strategy::Clone);
        assert_eq!((stdout.as_str(), code), ("[5]\n[7]\n", 0));
        // mixed id form of SEC6-2.
        let (stdout, code) = compile_and_run(
            "a7-sec62-id",
            "fn id(x) => x\nfn f(a, c) { x := [3]; return if c { id(a) } else { x } }\nfn main() { m := [[1], [2]]; r := f(m[0], true); r = [9]; print(m[0]) }",
        );
        assert_eq!((stdout.as_str(), code), ("[1]\n", 0));
    }

    #[test]
    fn audit7_sa5_no_decisions_under_rc() {
        // No clone/leak decisions exist under RC, in either the
        // polymorphic or the concrete shape.
        let dir = test_dir("a7-sa5");
        let input = write_source(&dir, "prog.grass", "fn pick(c, x, m) => if c { x } else { m[0] }\nfn main() { print(pick(true, [5], [[7]])) }");
        let decisions = compile_file_with(
            &input,
            &dir.join("prog"),
            false,
            rc::Mode::Auto,
            rc::Policy {
                ambiguous_ownership: Some(rc::Strategy::Clone),
            },
        )
        .expect("compile");
        assert!(decisions.is_empty(), "{decisions:?}");
        let input = write_source(
            &dir,
            "prog2.grass",
            "fn main() { m := [[1]]; x := [9]; b := if 1 > 2 { x } else { m[0] }; print(b) }",
        );
        let decisions = compile_file_with(
            &input,
            &dir.join("prog2"),
            false,
            rc::Mode::Auto,
            rc::Policy {
                ambiguous_ownership: Some(rc::Strategy::Clone),
            },
        )
        .expect("compile");
        assert!(decisions.is_empty(), "{decisions:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- audit round 8 (v1.0.4): tests written first, proven
    // failing at 7554689 before the fix (fail-at-base list is in
    // BUILD-REPORT §26) ----

    #[test]
    fn audit8_sa1_push_fresh_base() {
        for (name, src, expected) in [
            ("a8-1a", "fn id(x) => x\nfn main() { r := id(push([[1]], [2])); e := [777]; print(r[0]); print(e) }", "[1]\n[777]\n"),
            ("a8-1b", "fn id(x) => x\nfn f() { return id(push([[1]], [2])) }\nfn main() { r := f(); e := [777]; print(r[0]); print(e) }", "[1]\n[777]\n"),
            ("a8-1c", "fn id(x) => x\nfn main() { c := [[0]]; c[0] = id(push([[1]], [2]))[0]; e := [777]; print(c[0]); print(e) }", "[1]\n[777]\n"),
            ("a8-1d", "fn id(x) => x\nfn main() { r := id(if 1 < 2 { push([[1]], [2]) } else { [[3]] }); e := [777]; print(r[0]); print(e) }", "[1]\n[777]\n"),
            // Controls: stored push (already cloned), print push.
            ("a8-1e", "fn main() { r := push([[1]], [2]); e := [777]; print(r[0]); print(e) }", "[1]\n[777]\n"),
            ("a8-1f", "fn main() { print(push([[1]], [2])[0]) }", "[1]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
    }

    #[test]
    fn audit8_sa2_declared_leak_honored() {
        for (name, src, expected) in [
            ("a8-2a", "fn f(x) { b := [[0]]; for e in [[x]] { b = e } return b }\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            // Control: store-out over a named variable.
            ("a8-2b", "fn main() { b := [[0]]; for e in [b] { b = e } print(b[0]) }", "[0]\n"),
            ("a8-2c", "fn main() { b := [0]; for x in [[1], [2]] { b = x } print(b) }", "[2]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
    }

    #[test]
    fn audit8_sec1_leak_shapes_flat() {
        // (a) SA7-5 via second local.
        let (stdout, code) = compile_and_run_capped(
            "a8-leak-second-local",
            "fn f(a, c) { x := [3]; b := if c { a } else { x }; return b }\nfn main() { m := [[1]]; i := 0; s := 0; while i < 2000000 { r := f(m[0], false); s = s + r[0]; i = i + 1 } print(s); print(m[0]) }",
            49152,
        );
        assert_eq!((stdout.as_str(), code), ("6000000\n[1]\n", 0));
        // (b) pick with literal arguments: untaken arg ownerless.
        let (stdout, code) = compile_and_run_capped(
            "a8-leak-pick-literal",
            "fn pick(x, y, c) => if c { x } else { y }\nfn main() { i := 0; s := 0; while i < 2000000 { r := pick([7], [8], true); s = s + r[0]; i = i + 1 } print(s) }",
            49152,
        );
        assert_eq!((stdout.as_str(), code), ("14000000\n", 0));
        // (c) borrowed result through identity wrapper.
        let (stdout, code) = compile_and_run_capped(
            "a8-leak-id-first",
            "fn id(x) => x\nfn first(a) => a[0]\nfn main() { i := 0; s := 0; while i < 2000000 { r := id(first([[7]])); s = s + r[0]; i = i + 1 } print(s) }",
            49152,
        );
        assert_eq!((stdout.as_str(), code), ("14000000\n", 0));
        let (stdout, code) = compile_and_run_capped(
            "a8-leak-len-id-first",
            "fn id(x) => x\nfn first(a) => a[0]\nfn main() { i := 0; s := 0; while i < 2000000 { s = s + len(id(first([[7]]))); i = i + 1 } print(s) }",
            49152,
        );
        assert_eq!((stdout.as_str(), code), ("2000000\n", 0));
    }

    #[test]
    fn audit8_sa3_borrowing_branch_literal() {
        for (name, src, expected) in [
            ("a8-3a", "fn main() { a := [1]; print(len(if 1 < 2 { [a] } else { [[2]] })); print(a) }", "1\n[1]\n"),
            ("a8-3b", "fn main() { a := [1]; print((if 1 < 2 { [a] } else { [[2]] })[0]); print(a) }", "[1]\n[1]\n"),
            ("a8-3c", "fn main() { a := [1]; b := [2]; print(len(if 1 > 2 { [a] } else { [b] })); print(a); print(b) }", "1\n[1]\n[2]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
    }

    #[test]
    fn audit8_sa4_w1_no_boundary_clone_under_rc() {
        // Mixed param/local return shares under RC: the write
        // through r is visible in m, and nothing is announced.
        let dir = test_dir("a8-sa4");
        let input = write_source(&dir, "prog.grass",
            "fn f(a, c) { x := [3]; return if c { a } else { x } }\nfn main() { m := [[1]]; r := f(m[0], true); r[0] = 99; print(m[0]); print(r) }");
        let decisions = compile_file(&input, &dir.join("prog"), false).expect("compile");
        assert!(decisions.is_empty(), "{decisions:?}");
        let (stdout, code) = run_binary(&dir.join("prog"));
        assert_eq!((stdout.as_str(), code), ("[99]\n[99]\n", 0));
        // W1 shape compiles under strict (inert) with no decisions.
        let input = write_source(
            &dir,
            "w1.grass",
            "fn main() { m := [[4]]; x := [5]; print(if 1 < 2 { m[0] } else { x }) }",
        );
        let decisions = compile_file_with(
            &input,
            &dir.join("w1"),
            false,
            rc::Mode::Strict,
            rc::Policy::default(),
        )
        .expect("strict compile");
        assert!(decisions.is_empty(), "{decisions:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit8_sec2_no_declared_leak_under_rc() {
        let dir = test_dir("a8-sec2");
        for (name, src, expected) in [
            ("dup", "fn f(a) { b := [a][0]; return b }\nfn main() { print(f([7])) }", "[7]\n"),
            ("sum", "fn main() { s := 0; for x in [[7]] { s = s + x[0] } print(s) }", "7\n"),
            ("sa82", "fn f(x) { b := [[0]]; for e in [[x]] { b = e } return b }\nfn main() { r := f([7]); print(r[0]) }", "[7]\n"),
        ] {
            let input = write_source(&dir, &format!("{name}.grass"), src);
            let decisions = compile_file(&input, &dir.join(name), false).expect("compile");
            assert!(decisions.is_empty(), "{name}: {decisions:?}");
            let (stdout, code) = run_binary(&dir.join(name));
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- audit round 9 (v1.0.5): tests written first, proven
    // failing at 6ce9e64 (= GitHub 9a73ac3 content) before the
    // fix; fail-at-base list is in the commit message body ----

    #[test]
    fn audit9_sec1_borrowed_result_arg() {
        for (name, src, expected) in [
            ("a9-1a", "fn first(a) => a[0]\nfn f(x) => first(push([[x]], [x]))\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a9-1b", "fn first(a) => a[0]\nfn f(x) { b := first(push([[x]], [x])); return b }\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a9-1c", "fn first(a) => a[0]\nfn id(x) => x\nfn f(x) => id(first(push([[x]], [x])))\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a9-1d", "fn first(a) => a[0]\nfn f(x) => [first(push([[x]], [x]))]\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-1e", "fn first(a) => a[0]\nfn wrap(a) => [a]\nfn f(x) => wrap(first(push([[x]], [x])))\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-1f", "fn first(a) => a[0]\nfn f(x) { c := [[[0]]]; c[0] = first(push([[x]], [x])); return c }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-1g", "fn first(a) => a[0]\nfn f(x, c) => if c { first(push([[x]], [x])) } else { [x] }\nfn main() { r := f([7], true); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a9-1h", "fn first(a) => a[0]\nfn f(x, c) => first(if c { push([[x]], [x]) } else { [[x]] })\nfn main() { r := f([7], true); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a9-1i", "fn first(a) => a[0]\nfn f(x) => first([[[x]][0]])\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a9-1j", "fn first(a) => a[0]\nfn f(x) => first([push([[x]], [x])])\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-1k", "fn first(a) => a[0]\nfn f(x) { return first(push([[[x]]], [[x]])) }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-1l", "fn first(a) => a[0]\nfn f(x) { return first([push([[x]], [x])]) }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-1m", "fn first(a) => a[0]\nfn f(x) { return first([[[x]][0]]) }\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            // Control: concrete types clone, already clean.
            ("a9-1ctl", "fn first(a) => a[0]\nfn main() { r := first(push([[1]], [2])); e := [777]; print(r); print(e) }", "[1]\n[777]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
    }

    #[test]
    fn audit9_sec2_for_store_out_escapes() {
        for (name, src, expected) in [
            ("a9-2a", "fn f(x) { b := [[[0]]]; for e in [[x]] { b = [e] } return b }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-2b", "fn id(x) => x\nfn f(x) { b := [[0]]; for e in [[x]] { b = id(e) } return b }\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a9-2c", "fn first(a) => a[0]\nfn f(x) { b := [[0]]; for e in [[x]] { b = first([e]) } return b }\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a9-2d", "fn wrap(a) => [a]\nfn f(x) { b := [[[0]]]; for e in [[x]] { b = wrap(e) } return b }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-2e", "fn id(x) => x\nfn f(x) { c := [[[0]]]; for e in [[x]] { c[0] = id(e) } return c }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-2f", "fn f(x) { b := [[[0]]]; for e in [[x]] { d := [e]; b = d } return b }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-2g", "fn f(x) { b := [[0]]; for e in [[x]] { b = push([], e)[0] } return b }\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            // Controls: direct store-out, read-only loop.
            ("a9-2ctl", "fn f(x) { b := [[0]]; for e in [[x]] { b = e } return b }\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a9-2ro", "fn f(x) { s := 0; for e in [[x]] { s = s + e[0] } return s }\nfn main() { print(f(7)) }", "7\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
    }

    #[test]
    fn audit9_sec3_for_borrowed_result() {
        for (name, src, expected) in [
            ("a9-3a", "fn first(a) => a[0]\nfn f(x) { b := [[0]]; for e in first(push([[[x]]], [[x]])) { b = e } return b }\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a9-3b", "fn first(a) => a[0]\nfn f(x) { b := [[0]]; for e in first([[[x]]]) { b = e } return b }\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a9-3c", "fn first(a) => a[0]\nfn f(x) => first(first(push([[[x]]], [[x]])))\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a9-3d", "fn first(a) => a[0]\nfn f(x) { b := [[[0]]]; for e in first(push([[[x]]], [[x]])) { b = [e] } return b }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
        // Under RC nothing is leaked or announced.
        let dir = test_dir("a9-3dec");
        let input = write_source(&dir, "nested.grass",
            "fn first(a) => a[0]\nfn f(x) => first(first(push([[[x]]], [[x]])))\nfn main() { print(f([7])[0]) }");
        let decisions = compile_file(&input, &dir.join("nested"), false).expect("compile");
        assert!(decisions.is_empty(), "{decisions:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit9_sa2_ambiguous_escapes() {
        for (name, src, expected) in [
            ("a9-sa2a", "fn f(a, c) { x := [3]; b := if c { a } else { x }; return [b] }\nfn main() { m := [[1]]; r := f(m[0], false); e := [777]; print(r[0]); print(e) }", "[3]\n[777]\n"),
            ("a9-sa2b", "fn f(a, c) { x := [3]; b := if c { a } else { x }; m := [[0]]; m[0] = b; return m }\nfn main() { mm := [[1]]; r := f(mm[0], false); e := [777]; print(r[0]); print(e) }", "[3]\n[777]\n"),
            ("a9-sa2c", "fn wrap(a) => [a]\nfn f(a, c) { x := [3]; b := if c { a } else { x }; return wrap(b) }\nfn main() { m := [[1]]; r := f(m[0], false); e := [777]; print(r[0]); print(e) }", "[3]\n[777]\n"),
            ("a9-sa2d", "fn f(a, c) { x := [3]; b := if c { a } else { x }; return push([[0]], b) }\nfn main() { m := [[1]]; r := f(m[0], false); e := [777]; print(r[1]); print(e) }", "[3]\n[777]\n"),
            ("a9-sa2e", "fn f(a, c) { x := [3]; b := if c { a } else { x }; d := [b]; return d }\nfn main() { m := [[1]]; r := f(m[0], false); e := [777]; print(r[0]); print(e) }", "[3]\n[777]\n"),
            ("a9-sa2f", "fn id(x) => x\nfn f(a, c) { x := [3]; b := if c { a } else { x }; return [id(b)] }\nfn main() { m := [[1]]; r := f(m[0], false); e := [777]; print(r[0]); print(e) }", "[3]\n[777]\n"),
            // Controls: direct return / id return already clone.
            ("a9-sa2ctl", "fn f(a, c) { x := [3]; b := if c { a } else { x }; return b }\nfn main() { m := [[1]]; r := f(m[0], false); e := [777]; print(r); print(e) }", "[3]\n[777]\n"),
            ("a9-sa2ctl2", "fn f(a, c) { x := [3]; b := if c { a } else { x }; return [b] }\nfn main() { m := [[1]]; r := f(m[0], true); e := [777]; print(r[0]); print(e); print(m[0]) }", "[1]\n[777]\n[1]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
    }

    #[test]
    fn audit9_sa3_declared_leak_suppresses_drop() {
        for (name, src, expected) in [
            ("a9-sa3a", "fn id(x) => x\nfn f(a) { x := [a]; return [id(x)] }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-sa3b", "fn id(x) => x\nfn wrap(a) => [a]\nfn f(a) { x := [a]; return wrap(id(x)) }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-sa3c", "fn id(x) => x\nfn f(a) { x := [a]; return push([], id(x)) }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-sa3d", "fn id(x) => x\nfn f(a) { x := [a]; d := [id(x)]; return d }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-sa3e", "fn id(x) => x\nfn f(a) { x := [a]; c := [[[0]]]; c[0] = id(x); return c }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            // Control: concrete local clones at the boundary.
            ("a9-sa3ctl", "fn id(x) => x\nfn f() { x := [1]; return [id(x)] }\nfn main() { r := f(); e := [777]; print(r[0]); print(e) }", "[1]\n[777]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!(code, 0, "{name}");
            assert_eq!(stdout, expected, "{name}");
        }
        // Under RC nothing is leaked or announced.
        let dir = test_dir("a9-sa3dec");
        let input = write_source(&dir, "sa3.grass",
            "fn id(x) => x\nfn f(a) { x := [a]; return [id(x)] }\nfn main() { print(f([7])[0][0]) }");
        let decisions = compile_file(&input, &dir.join("sa3"), false).expect("compile");
        assert!(decisions.is_empty(), "{decisions:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit9_sec4_leak_shapes_flat() {
        // Flat push: source block must not leak per iteration.
        for (name, src, expected) in [
            ("a9-leak-push", "fn main() { i := 0; s := 0; while i < 2000000 { r := push([1], 2); s = s + r[1]; i = i + 1 } print(s) }", "4000000\n"),
            ("a9-leak-push-assign", "fn main() { r := [0]; i := 0; s := 0; while i < 2000000 { r = push([1], 2); s = s + r[1]; i = i + 1 } print(s) }", "4000000\n"),
            ("a9-leak-id-push", "fn id(x) => x\nfn main() { i := 0; s := 0; while i < 2000000 { r := id(push([1], 2)); s = s + r[1]; i = i + 1 } print(s) }", "4000000\n"),
            // Depth residuals: intermediate clone blocks must die.
            ("a9-leak-depth1", "fn id(x) => x\nfn first(a) => a[0]\nfn main() { i := 0; s := 0; while i < 2000000 { r := id(first([[[7]]]))[0]; s = s + r[0]; i = i + 1 } print(s) }", "14000000\n"),
            ("a9-leak-depth2", "fn id(x) => x\nfn main() { i := 0; s := 0; while i < 2000000 { r := id([[[7]]])[0][0]; s = s + r[0]; i = i + 1 } print(s) }", "14000000\n"),
            ("a9-leak-depth3", "fn id(x) => x\nfn main() { i := 0; s := 0; while i < 2000000 { r := id([[[[7]]]])[0][0][0]; s = s + r[0]; i = i + 1 } print(s) }", "14000000\n"),
            // Controls already flat at base.
            ("a9-leak-push-var", "fn main() { a := [1]; i := 0; s := 0; while i < 2000000 { r := push(a, 2); s = s + r[1]; i = i + 1 } print(s) }", "4000000\n"),
            ("a9-leak-len-push", "fn main() { i := 0; s := 0; while i < 2000000 { s = s + len(push([1], 2)); i = i + 1 } print(s) }", "4000000\n"),
            ("a9-leak-first-depth", "fn first(a) => a[0]\nfn main() { i := 0; s := 0; while i < 2000000 { r := first([[[7]]])[0]; s = s + r[0]; i = i + 1 } print(s) }", "14000000\n"),
        ] {
            let (stdout, code) = compile_and_run_capped(name, src, 49152);
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
        // Polymorphic temp escape via container / consumed arg:
        // exact under RC tagging, nothing announced.
        for (name, src, expected) in [
            ("a9-4poly1", "fn f(x) { c := [[[x]][0]]; return c }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a9-4poly2", "fn wrap(a) => [a]\nfn f(x) => wrap([[x]][0])\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
        ] {
            let dir = test_dir(name);
            let input = write_source(&dir, "poly.grass", src);
            let decisions = compile_file(&input, &dir.join("poly"), false).expect("compile");
            assert!(decisions.is_empty(), "{name}: {decisions:?}");
            let (stdout, code) = run_binary(&dir.join("poly"));
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn audit9_sec5_sa4_sharing_and_fresh_local() {
        // SEC9-5 shapes share under RC; nothing is announced.
        let dir = test_dir("a9-sec5");
        for (name, src, expected) in [
            ("first", "fn first(a) => a[0]\nfn main() { m := [[1]]; r := first(m); r[0] = 99; print(m[0]); print(r) }", "[99]\n[99]\n"),
            ("id-first", "fn id(x) => x\nfn first(a) => a[0]\nfn main() { m := [[1]]; r := id(first(m)); r[0] = 99; print(m[0]); print(r) }", "[99]\n[99]\n"),
            ("container", "fn first(a) => a[0]\nfn main() { m := [[1]]; r := [first(m)]; row := r[0]; row[0] = 99; print(m[0]); print(r[0]) }", "[99]\n[99]\n"),
            ("index", "fn main() { m := [[1]]; r := [m[0]][0]; r[0] = 99; print(m[0]); print(r) }", "[99]\n[99]\n"),
        ] {
            let input = write_source(&dir, &format!("{name}.grass"), src);
            let decisions = compile_file(&input, &dir.join(name), false).expect("compile");
            assert!(decisions.is_empty(), "{name}: {decisions:?}");
            let (stdout, code) = run_binary(&dir.join(name));
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
        // Control: direct element borrow still aliases, no clone.
        let (stdout, code) = compile_and_run(
            "a9-sec5ctl",
            "fn main() { m := [[1]]; r := m[0]; r[0] = 99; print(m[0]) }",
        );
        assert_eq!((stdout.as_str(), code), ("[99]\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
        // SA9-4: fresh-vs-local if must be flat (owned on both
        // paths), in return, container and index-assign forms.
        for (name, src, expected) in [
            ("a9-sa4", "fn f(c) { x := [3]; b := if c { [4] } else { x }; return b }\nfn main() { i := 0; s := 0; while i < 2000000 { r := f(true); s = s + r[0]; i = i + 1 } print(s) }", "8000000\n"),
            ("a9-sa4b", "fn f(c) { x := [3]; b := if c { [4] } else { x }; return b }\nfn main() { i := 0; s := 0; while i < 2000000 { r := f(false); s = s + r[0]; i = i + 1 } print(s) }", "6000000\n"),
        ] {
            let (stdout, code) = compile_and_run_capped(name, src, 49152);
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
        // Container form: exact output both branches.
        let (stdout, code) = compile_and_run(
            "a9-sa4c",
            "fn f(c) { x := [3]; b := if c { [4] } else { x }; return [b] }\nfn main() { e := [777]; print(f(true)[0]); print(f(false)[0]); print(e) }",
        );
        assert_eq!((stdout.as_str(), code), ("[4]\n[3]\n[777]\n", 0));
        let (stdout, code) = compile_and_run(
            "a9-sa4d",
            "fn f(c) { x := [3]; m := [[0]]; m[0] = if c { [4] } else { x }; return m }\nfn main() { e := [777]; print(f(true)[0]); print(f(false)[0]); print(e) }",
        );
        assert_eq!((stdout.as_str(), code), ("[4]\n[3]\n[777]\n", 0));
    }
    // ---- audit round 10 (v1.0.6): tests written first, proven
    // failing at 81fdb91 before the fix; fail-at-base list is in
    // the commit message body ----

    #[test]
    fn audit10_sec1_contained_borrowed_element() {
        for (name, src, expected) in [
            ("a10-1a", "fn wrap(a) => [a]\nfn f(a) { b := wrap(a[0]); return b }\nfn main() { r := f([[7]]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a10-1b", "fn f(a) { return [a[0]] }\nfn main() { r := f([[7]]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a10-1c", "fn f(a) => [a[0]]\nfn main() { r := f([[7]]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a10-1d", "fn f(a) { b := [[0]]; b = [a[0]]; return b }\nfn main() { r := f([[7]]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a10-1e", "fn f(a) { c := [[[0]]]; c[0] = [a[0]]; return c }\nfn main() { r := f([[7]]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a10-1f", "fn id(x) => x\nfn f(a) { b := id([a[0]]); return b }\nfn main() { r := f([[7]]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a10-1g", "fn f(a) { b := push([], a[0]); return b }\nfn main() { r := f([[7]]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a10-1h", "fn f(a) { b := a[0]; c := [b]; return c }\nfn main() { r := f([[7]]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a10-1i", "fn f(a) { b := [[0]]; for e in a { b = [e] } return b }\nfn main() { r := f([[7]]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            ("a10-1j", "fn wrap(a) => [a]\nfn f(a) { b := wrap(a[0]); return b }\nfn main() { r := f([[[7]]]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a10-1k", "fn f(a) { b := push(a, [9]); return b }\nfn main() { r := f([[7]]); e := [777]; print(r[0]); print(r[1]); print(e) }", "[7]\n[9]\n[777]\n"),
            ("a10-1l", "fn f(a) { c := [[0]]; c[0] = a[0]; return c }\nfn main() { r := f([[7]]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
            // Controls: direct borrowed return and caller-variable
            // argument were already safe.
            ("a10-1ctl", "fn f(a) { return a[0] }\nfn main() { r := f([[7]]); e := [777]; print(r); print(e) }", "[7]\n[777]\n"),
            ("a10-1ctl2", "fn wrap(a) => [a]\nfn f(a) { b := wrap(a[0]); return b }\nfn main() { m := [[7]]; r := f(m); e := [777]; print(r[0]); print(m[0]); print(e) }", "[7]\n[7]\n[777]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
        // Contained element in main shares under RC.
        let dir = test_dir("a10-1dec");
        let input = write_source(
            &dir,
            "c.grass",
            "fn main() { m := [[1]]; c := [m[0]]; r := c[0]; r[0] = 99; print(m[0]); print(c[0]) }",
        );
        let decisions = compile_file(&input, &dir.join("c"), false).expect("compile");
        assert!(decisions.is_empty(), "{decisions:?}");
        let (stdout, code) = run_binary(&dir.join("c"));
        assert_eq!((stdout.as_str(), code), ("[99]\n[99]\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit10_sec2_laundered_escapes() {
        for (name, src, expected) in [
            ("a10-2a", "fn wrap(a) => [a]\nfn first(a) => a[0]\nfn f(x) { b := wrap(first([[x]])); return b }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a10-2b", "fn first(a) => a[0]\nfn f(x) { return [first([[x]])] }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a10-2c", "fn first(a) => a[0]\nfn f(x) { b := first([[x]]); return [b] }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a10-2d", "fn wrap(a) => [a]\nfn first(a) => a[0]\nfn f(x) { b := [[[0]]]; for e in first([[[x]]]) { b = wrap(e) } return b }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a10-2e", "fn first(a) => a[0]\nfn f(x) { b := [[[0]]]; for e in first([[[x]]]) { b = [e] } return b }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a10-2f", "fn first(a) => a[0]\nfn f(x) { c := [[[0]]]; for e in first([[[x]]]) { c[0] = e } return c }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a10-2g", "fn first(a) => a[0]\nfn f(a) { x := [a]; b := first([x]); return [b] }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a10-2h", "fn id(x) => x\nfn f(a, c) { x := [3]; b := id(if c { x } else { a[0] }); return [b] }\nfn main() { m := [[1]]; r := f(m, true); e := [777]; print(r[0]); print(e) }", "[3]\n[777]\n"),
            ("a10-2i", "fn first(a) => a[0]\nfn f(x, y) { return [first([[x]]), first([[y]])] }\nfn main() { r := f([7], [8]); e := [777]; print(r[0][0]); print(r[1][0]); print(e) }", "[7]\n[8]\n[777]\n"),
            ("a10-2j", "fn first(a) => a[0]\nfn rid(a, n) => if n == 0 { a } else { rid(a, n - 1) }\nfn f(x) { b := rid(first([[x]]), 2); return [b] }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a10-2k", "fn rfirst(a, n) => if n == 0 { a[0] } else { rfirst(a, n - 1) }\nfn f(x) { b := rfirst([[x]], 2); return [b] }\nfn main() { r := f([7]); e := [777]; print(r[0][0]); print(e) }", "[7]\n[777]\n"),
            ("a10-2l", "fn sink(m, v) { m[0] = v; return 0 }\nfn f(a, m) { x := sink(m, a[0]); return x }\nfn main() { c := [[0]]; print(f([[7]], c)); e := [777]; print(c[0]); print(e) }", "0\n[7]\n[777]\n"),
            ("a10-2m", "fn f(a, m) { m[0] = a[0]; return 0 }\nfn main() { c := [[0]]; print(f([[7]], c)); e := [777]; print(c[0]); print(e) }", "0\n[7]\n[777]\n"),
            // Control: identity escape was already safe.
            ("a10-2ctl", "fn id(x) => x\nfn first(a) => a[0]\nfn f(x) { b := id(first([[x]])); return b }\nfn main() { r := f([7]); e := [777]; print(r[0]); print(e) }", "[7]\n[777]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
    }

    #[test]
    fn audit10_sa1_unrelated_arg_proof() {
        for (name, src, expected) in [
            ("a10-sa1a", "fn pick(a, b) => a[0]\nfn f(x) { c := pick(x, [[1]]); return c }\nfn main() { r := f([7]); e := [777]; print(r); print(e) }", "7\n[777]\n"),
            ("a10-sa1b", "fn second(a, b) => b[0]\nfn f(x) { c := second([[1]], x); return c }\nfn main() { r := f([7]); e := [777]; print(r); print(e) }", "7\n[777]\n"),
            ("a10-sa1c", "fn pick(a, b) => a[0]\nfn f(x) { c := pick(x, [[1]]); return c }\nfn main() { r := f([[7]]); e := [777]; print(r[0]); print(e) }", "7\n[777]\n"),
            // Control: concrete borrowed result still clones.
            ("a10-sa1ctl", "fn pick(a, b) => a[0]\nfn main() { r := pick([[7]], [[1]]); e := [777]; print(r); print(e) }", "[7]\n[777]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
    }

    #[test]
    fn audit10_sa2_clonefree_aliasany() {
        let (stdout, code) = compile_and_run(
            "a10-sa2a",
            "fn grow(a, n) => if n == 0 { a } else { grow(push(a, [1]), n - 1) }\nfn main() { b := [[0]]; for e in [[[7]]] { b = grow(e, 0); c := [777]; print(e[0]); print(b[0]); print(c) } }",
        );
        assert_eq!((stdout.as_str(), code), ("[7]\n[7]\n[777]\n", 0));
        // Control: recursive growth still moves and works.
        let (stdout, code) = compile_and_run(
            "a10-sa2ctl",
            "fn grow(a, n) => if n == 0 { a } else { grow(push(a, [1]), n - 1) }\nfn main() { b := grow([[7]], 2); print(len(b)); print(b[0]); print(b[2]) }",
        );
        assert_eq!((stdout.as_str(), code), ("3\n[7]\n[1]\n", 0));
    }

    #[test]
    fn audit10_sec3_borrowing_leaks_flat() {
        for (name, src, expected) in [
            ("a10-leak-wrap", "fn wrap(a) => [a]\nfn f(a, c) { x := [3]; b := if c { a } else { x }; return len(wrap(b)) }\nfn main() { i := 0; s := 0; while i < 2000000 { s = s + f([1], true); i = i + 1 } print(s) }", "2000000\n"),
            ("a10-leak-push", "fn f(a, c) { x := [3]; b := if c { a } else { x }; return len(push([], b)) }\nfn main() { i := 0; s := 0; while i < 2000000 { s = s + f([1], true); i = i + 1 } print(s) }", "2000000\n"),
            ("a10-leak-idwrap", "fn id(x) => x\nfn wrap(a) => [a]\nfn main() { i := 0; s := 0; while i < 2000000 { for e in [[7]] { s = s + len(id(wrap(e))) } i = i + 1 } print(s) }", "2000000\n"),
            ("a10-leak-litwrap", "fn wrap(a) => [a]\nfn main() { i := 0; s := 0; while i < 2000000 { for e in [[7]] { s = s + len([wrap(e)]) } i = i + 1 } print(s) }", "2000000\n"),
            ("a10-leak-pushwrap", "fn wrap(a) => [a]\nfn main() { i := 0; s := 0; while i < 2000000 { for e in [[7]] { s = s + len(push(wrap(e), [1])) } i = i + 1 } print(s) }", "4000000\n"),
            // Control already flat at base.
            ("a10-leak-ctl", "fn f(a, c) { x := [3]; b := if c { a } else { x }; return len([b]) }\nfn main() { i := 0; s := 0; while i < 2000000 { s = s + f([1], true); i = i + 1 } print(s) }", "2000000\n"),
        ] {
            let (stdout, code) = compile_and_run_capped(name, src, 49152);
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
    }

    #[test]
    fn audit10_sa4_mention_only_markers() {
        let dir = test_dir("a10-sa4");
        for (name, src, expected) in [
            ("wrap-len", "fn wrap(a) => [a]\nfn main() { for e in [[7]] { c := wrap(len(e)); print(c[0]) } }", "1\n"),
            ("int-elem", "fn main() { for e in [[7]] { d := [e[0]]; print(d[0]) } }", "7\n"),
            ("if-cond", "fn main() { for e in [[7]] { b := if len(e) > 0 { [7] } else { [8] }; print(b[0]) } }", "7\n"),
        ] {
            let input = write_source(&dir, &format!("{name}.grass"), src);
            let decisions = compile_file(&input, &dir.join(name), false).expect("compile");
            assert!(
                decisions.is_empty(),
                "{name}: mention-only shape must not announce: {decisions:?}"
            );
            let (stdout, code) = run_binary(&dir.join(name));
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
        for (name, src, expected) in [
            ("a10-sa4-loop", "fn wrap(a) => [a]\nfn main() { i := 0; s := 0; while i < 2000000 { for e in [[7]] { c := wrap(len(e)); s = s + c[0] } i = i + 1 } print(s) }", "2000000\n"),
            ("a10-sa4-if", "fn main() { i := 0; s := 0; while i < 2000000 { for e in [[7]] { b := if len(e) > 0 { [7] } else { [8] }; s = s + b[0] } i = i + 1 } print(s) }", "14000000\n"),
        ] {
            let (stdout, code) = compile_and_run_capped(name, src, 49152);
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
    }

    #[test]
    fn audit10_sa5_id_fresh_local() {
        for (name, src, expected) in [
            ("a10-sa5a", "fn id(x) => x\nfn f(c) { x := [3]; b := if c { [4] } else { id(x) }; return b }\nfn main() { i := 0; s := 0; while i < 2000000 { r := f(true); s = s + r[0]; i = i + 1 } print(s) }", "8000000\n"),
            ("a10-sa5b", "fn id(x) => x\nfn f(c) { x := [3]; b := if c { [4] } else { id(x) }; return b }\nfn main() { i := 0; s := 0; while i < 2000000 { r := f(false); s = s + r[0]; i = i + 1 } print(s) }", "6000000\n"),
            ("a10-sa5c", "fn grow(a, n) => if n == 0 { a } else { grow(push(a, 1), n - 1) }\nfn f(c) { x := [3]; b := if c { [4] } else { grow(x, 0) }; return b }\nfn main() { i := 0; s := 0; while i < 2000000 { r := f(true); s = s + r[0]; i = i + 1 } print(s) }", "8000000\n"),
            // Control: direct fresh-vs-local already flat.
            ("a10-sa5ctl", "fn f(c) { x := [3]; b := if c { [4] } else { x }; return b }\nfn main() { i := 0; s := 0; while i < 2000000 { r := f(true); s = s + r[0]; i = i + 1 } print(s) }", "8000000\n"),
        ] {
            let (stdout, code) = compile_and_run_capped(name, src, 49152);
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
    }

    // ---- v2.0.0 reference counting ----

    #[test]
    fn rc_cycles_are_type_errors() {
        // The occurs check rejects infinite types, so no reference
        // cycle can be constructed; RC never needs a cycle collector.
        for src in [
            "fn main() { a := [[1]]; a[0] = a }\n",
            "fn stash(m, v) { m[0] = v; return 0 }\nfn main() { a := [[1]]; print(stash(a, a)) }\n",
            "fn main() { a := [[1]]; b := [a]; a[0] = b }\n",
        ] {
            let diags = compile_error("rc-cycle", src);
            assert!(!diags.is_empty(), "{src}");
        }
    }

    #[test]
    fn rc_duplicate_unproven_escape_is_exact() {
        // The shape that breaks a header-flag declared leak: an
        // unproven value escapes to a counted consumer twice.
        // Tagging retains per escape, so both releases are exact.
        let (stdout, code) = compile_and_run(
            "rc-dup-escape",
            "fn use(a) => a[0]\nfn f(x) { b := [x][0]; print(use(b) + use(b)); return b }\nfn main() { r := f([7]); e := [777]; print(r); print(e) }\n",
        );
        assert_eq!((stdout.as_str(), code), ("14\n[7]\n[777]\n", 0));
        let (stdout, code) = compile_and_run_capped(
            "rc-dup-escape-loop",
            "fn use(a) => a[0]\nfn f(x) { b := [x][0]; return use(b) + use(b) }\nfn main() { i := 0; s := 0; while i < 2000000 { s = s + f([7]); i = i + 1 } print(s) }\n",
            49152,
        );
        assert_eq!((stdout.as_str(), code), ("28000000\n", 0));
    }

    #[test]
    fn rc_stash_pick_sink_share() {
        for (name, src, expected) in [
            ("rc-stash", "fn stash(m, v) { m[0] = v; return 0 }\nfn main() { c := [[0]]; x := [7]; print(stash(c, x)); x[0] = 9; print(c[0]) }", "0\n[9]\n"),
            ("rc-pick", "fn pick(c, x, m) => if c { x } else { m[0] }\nfn main() { m := [[1]]; r := pick(false, [9], m); r[0] = 5; print(m[0]); print(r) }", "[5]\n[5]\n"),
            ("rc-sink", "fn sink(a) { a[0] = 9; return 0 }\nfn main() { x := [1]; print(sink(x)); print(x) }", "0\n[9]\n"),
            ("rc-first", "fn first(a) => a[0]\nfn main() { m := [[1], [2]]; row := first(m); row[0] = 9; print(m[0]) }", "[9]\n"),
            ("rc-wrap-id", "fn id(x) => x\nfn wrap(x) => [x]\nfn main() { x := [1]; w := wrap(id(x)); inner := w[0]; inner[0] = 9; print(x) }", "[9]\n"),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
    }

    #[test]
    fn rc_nested_arrays_freed_in_loop() {
        // Nested element blocks are freed recursively; flat under cap.
        let (stdout, code) = compile_and_run_capped(
            "rc-nested-loop",
            "fn main() { i := 0; s := 0; while i < 2000000 { m := [[i], [i + 1]]; s = s + m[1][0]; i = i + 1 } print(s) }\n",
            49152,
        );
        assert_eq!(code, 0, "stdout: {stdout}");
        assert_eq!(stdout, "2000001000000\n");
    }

    #[test]
    fn rc_for_store_inside_while_regression() {
        // Released slots are nulled: re-entering a for loop inside
        // a while must not release the previous element again.
        let (stdout, code) = compile_and_run(
            "rc-for-store-while",
            "fn main() { i := 0; while i < 3 { b := [0]; for e in [[7]] { b = e } print(b); i = i + 1 } }\n",
        );
        assert_eq!((stdout.as_str(), code), ("[7]\n[7]\n[7]\n", 0));
        let (stdout, code) = compile_and_run_capped(
            "rc-for-store-loop",
            "fn main() { i := 0; s := 0; while i < 200000 { b0 := [0]; for e0 in [[7]] { b0 = e0 } s = s + b0[0]; i = i + 1 } print(s) }\n",
            49152,
        );
        assert_eq!((stdout.as_str(), code), ("1400000\n", 0));
    }

    #[test]
    fn rc_dialog_example_shares() {
        // The old dialog example: no clone strategy exists under
        // RC; both prints see the write.
        let (stdout, code) = compile_and_run(
            "rc-dialog",
            "fn main() { m := [[1], [2]]; x := [9]; b := if 1 > 2 { x } else { m[0] }; b[0] = 5; print(m[0]); print(b) }\n",
        );
        assert_eq!((stdout.as_str(), code), ("[5]\n[5]\n", 0));
    }

    // ---- maps (v2.1.0) ----

    #[test]
    fn maps_basics() {
        let (stdout, code) = compile_and_run(
            "maps-basics",
            "fn main() {\n m := {\"a\": 1, \"b\": 2}\n print(m)\n print(len(m))\n print(m[\"a\"])\n m[\"c\"] = 3\n m[\"a\"] = 9\n print(m)\n print(has(m, \"b\"))\n print(has(m, \"z\"))\n removed := del(m, \"b\")\n print(removed)\n print(del(m, \"b\"))\n print(m)\n for k in m { print(k)\n print(m[k]) }\n m[\"b\"] = 7\n print(m)\n e := {}\n e[\"x\"] = 5\n print(e)\n key := \"dyn\"\n d := {key: 42}\n print(d[\"dyn\"])\n dup := {\"a\": 1, \"b\": 2, \"a\": 3}\n print(dup)\n print({\"hi\": \"there\"})\n print({\"on\": true, \"off\": false})\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "{\"a\": 1, \"b\": 2}\n2\n1\n{\"a\": 9, \"b\": 2, \"c\": 3}\ntrue\nfalse\ntrue\nfalse\n{\"a\": 9, \"c\": 3}\na\n9\nc\n3\n{\"a\": 9, \"c\": 3, \"b\": 7}\n{\"x\": 5}\n42\n{\"a\": 3, \"b\": 2}\n{\"hi\": there}\n{\"on\": true, \"off\": false}\n"
        );
    }

    #[test]
    fn maps_alias_and_nested() {
        // Write-through sharing like arrays; nested containers via
        // index; polymorphic helpers over maps.
        let (stdout, code) = compile_and_run(
            "maps-alias-nested",
            "fn get_row(m) => m[\"row\"]\nfn wrap_map(x) => {\"v\": x}\nfn id(x) => x\nfn main() {\n m := {\"row\": [7, 8], \"other\": [9]}\n n := m\n n[\"row\"] = [70]\n print(m[\"row\"])\n gone := del(n, \"other\")\n print(has(m, \"other\"))\n r := get_row(m)\n r[0] = 71\n print(m[\"row\"])\n w := wrap_map([1])\n print(w[\"v\"])\n print(id({\"a\": 1}))\n print(id(5))\n nested := {\"inner\": {\"x\": 3}}\n print(nested[\"inner\"])\n print(nested[\"inner\"][\"x\"])\n arr := [{\"a\": 1}, {\"b\": 2}]\n print(arr[1])\n ints := {\"row\": 5}\n print(get_row(ints))\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "[70]\nfalse\n[71]\n[1]\n{\"a\": 1}\n5\n{\"x\": 3}\n3\n{\"b\": 2}\n5\n"
        );
    }

    #[test]
    fn maps_key_escape() {
        // Iterated keys are interned: stored/returned keys survive
        // the map being emptied and dropped.
        let (stdout, code) = compile_and_run(
            "maps-key-escape",
            "fn first_key(m) { probe := has(m, \"row\")\n for k in m { return k }\n return \"none\" }\nfn main() {\n saved := first_key({\"row\": [7]})\n m := {\"alpha\": [1], \"beta\": [2]}\n last := \"none\"\n for k in m { last = k }\n a := del(m, \"alpha\")\n b := del(m, \"beta\")\n m = {\"gamma\": [3]}\n e := [777]\n print(saved)\n print(last)\n print(m[\"gamma\"])\n print(e)\n}\n",
        );
        assert_eq!((stdout.as_str(), code), ("row\nbeta\n[3]\n[777]\n", 0));
    }

    #[test]
    fn maps_missing_key_exits_1() {
        let (stdout, code) = compile_and_run(
            "maps-missing-key",
            "fn main() { m := {\"a\": 1}\n print(m[\"zzz\"]) }\n",
        );
        assert_eq!((stdout.as_str(), code), ("", 1)); // fatal to stderr
    }

    #[test]
    fn maps_type_errors() {
        for src in [
            // mixed value types: no heterogeneous map type yet
            "fn main() { m := {\"a\": 1, \"b\": \"x\"}; print(m) }\n",
            // non-string keys
            "fn main() { m := {1: 2}; print(m) }\n",
            "fn main() { m := {\"a\": 1}; print(m[0]) }\n",
            "fn main() { a := [1]; print(a[\"x\"]) }\n",
            // map equality, direct and via polymorphic instantiation
            "fn main() { m := {\"a\": 1}; print(m == m) }\n",
            "fn eq(a, b) => a == b\nfn main() { print(eq({\"a\": 1}, {\"a\": 1})) }\n",
            // nested / unknown printing, like arrays
            "fn main() { m := {\"inner\": {\"x\": 1}}; print(m) }\n",
            "fn main() { a := [{\"x\": 1}]; print(a) }\n",
            "fn main() { m := {}; print(m) }\n",
            // immutable binding: index-assign and del
            "fn main() { let m = {\"a\": 1}; m[\"b\"] = 2 }\n",
            "fn main() { let m = {\"a\": 1}; r := del(m, \"a\"); print(r) }\n",
            // builtins on the wrong container kind
            "fn main() { a := [1]; print(has(a, \"x\")) }\n",
            "fn main() { a := [1]; print(del(a, \"x\")) }\n",
            "fn main() { m := {\"a\": 1}; print(push(m, 2)) }\n",
            "fn main() { m := {\"a\": 1}; print(has(m, 1)) }\n",
            // has/del are keywords now, not identifiers
            "fn main() { has := 1; print(has) }\n",
        ] {
            let diags = compile_error("maps-type-error", src);
            assert!(!diags.is_empty(), "{src}");
        }
    }

    #[test]
    fn maps_cycles_are_type_errors() {
        // T = Map<T> is rejected by the occurs check, exactly like
        // T = Array<T>: a map cannot contain itself, directly,
        // mutually, or through a polymorphic stash.
        for src in [
            "fn main() { m := {}; m[\"self\"] = m }\n",
            "fn link(x, y) { x[\"v\"] = y; return 0 }\nfn main() { a := {}; b := {}; print(link(a, b)); print(link(b, a)) }\n",
            "fn stash_map(c, v) { c[\"v\"] = v; return 0 }\nfn main() { a := {}; print(stash_map(a, a)) }\n",
        ] {
            let diags = compile_error("maps-cycle", src);
            assert!(!diags.is_empty(), "{src}");
        }
    }

    #[test]
    fn maps_freed_in_loop() {
        // Insert/update/delete/drop of nested values each
        // iteration: header, entries buffer, key copies, and
        // counted values all freed; flat under cap.
        let (stdout, code) = compile_and_run_capped(
            "maps-loop",
            "fn main() { i := 0; s := 0; while i < 500000 { m := {\"v\": [i]}; m[\"w\"] = [i + 1]; m[\"v\"] = [7]; gone := del(m, \"w\"); s = s + m[\"v\"][0]; i = i + 1 } print(s) }\n",
            49152,
        );
        assert_eq!((stdout.as_str(), code), ("3500000\n", 0));
    }

    // ---- audit v2.1 (v2.1.2): tests written first, proven
    // failing at b911098 before the fix ----

    #[test]
    fn audit212_f1_for_name_reuse() {
        // F1: kind proofs were keyed by variable name, so a proof
        // from a for-loop variable poisoned a later same-name
        // declaration whose producer type is unknown (map get on a
        // parameter). Container proof + scalar value released the
        // scalar as a container (segfault); scalar proof +
        // container value leaked it. Proofs must be per-binding.
        for (name, src, expected) in [
            // Headline: loop var is a map (container proof), later
            // k is a scalar from an unknown-typed map get.
            (
                "f1-headline",
                "fn f(m) { for k in [{\"a\": 1}] { print(has(k, \"a\")) }\n k := m[\"v\"]\n return 0 }\nfn main() { print(f({\"v\": 5}))\n print(777) }\n",
                "true\n0\n777\n",
            ),
            // Array-for sibling: loop var is an array element
            // container, later k is a scalar.
            (
                "f1-array-for",
                "fn f(m) { for k in [[1]] { print(k) }\n k := m[\"v\"]\n return k }\nfn main() { print(f({\"v\": 5}))\n print(777) }\n",
                "[1]\n5\n777\n",
            ),
            // Scalar loop var (map key), later k is a container:
            // must be released, and usable before that.
            (
                "f1-scalar-then-container",
                "fn f(m) { for k in {\"a\": 1} { print(k) }\n k := m[\"v\"]\n return k }\nfn main() { print(f({\"v\": [7]}))\n print(777) }\n",
                "a\n[7]\n777\n",
            ),
            // Nested same-name for, then a declaration.
            (
                "f1-nested-for",
                "fn f(m) { for k in [[1]] { for k in [\"a\"] { print(k) }\n print(k) }\n k := m[\"v\"]\n return k }\nfn main() { print(f({\"v\": 5}))\n print(777) }\n",
                "a\n[1]\n5\n777\n",
            ),
            // Sequential same-name fors with different element kinds.
            (
                "f1-sequential-for",
                "fn f(m) { for k in [[1]] { print(k) }\n for k in [\"a\"] { print(k) }\n k := m[\"v\"]\n return k }\nfn main() { print(f({\"v\": [7]}))\n print(777) }\n",
                "[1]\na\n[7]\n777\n",
            ),
            // Control: no loop, same declaration.
            (
                "f1-control",
                "fn f(m) { k := m[\"v\"]\n return k }\nfn main() { print(f({\"v\": 5}))\n print(777) }\n",
                "5\n777\n",
            ),
        ] {
            let (stdout, code) = compile_and_run(name, src);
            assert_eq!((stdout.as_str(), code), (expected, 0), "{name}");
        }
        // Leak variant, capped: scalar proof from map keys must not
        // make the later container declaration leak per call.
        let (stdout, code) = compile_and_run_capped(
            "f1-leak-loop",
            "fn f(m) { for k in {\"a\": 1} { print(k) }\n k := m[\"v\"]\n return 0 }\nfn main() { i := 0; s := 0; while i < 200000 { s = s + f({\"v\": [7, 8]}) + 1; i = i + 1 } print(s) }\n",
            49152,
        );
        assert_eq!(
            code,
            0,
            "stdout tail: {}",
            &stdout[stdout.len().saturating_sub(50)..]
        );
        assert!(stdout.ends_with("200000\n"), "stdout tail");
    }

    #[test]
    fn audit212_f2_deep_nesting_no_leak() {
        // F2: the shape word encoded nesting exponentially
        // (2*(child+1)+kind) and overflowed i64 at ~62 levels,
        // silently leaking inner blocks. Depth 70/100 array and
        // map nesting, created and dropped in a loop, must stay
        // flat under the leak cap.
        for (name, open, close, show) in [
            ("f2-array70", "[", "]", "len(a)"),
            ("f2-array100", "[", "]", "len(a)"),
            ("f2-map70", "{\"v\": ", "}", "len(a)"),
            ("f2-mixed70", "[{\"v\": ", "}]", "len(a)"),
        ] {
            let depth = if name.contains("100") { 100 } else { 70 };
            let lit = format!("{}1{}", open.repeat(depth), close.repeat(depth));
            let src = format!(
                "fn main() {{ i := 0; s := 0; while i < 20000 {{ a := {lit}; s = s + {show}; i = i + 1 }} print(s) }}\n"
            );
            let (stdout, code) = compile_and_run_capped(name, &src, 49152);
            assert_eq!((stdout.as_str(), code), ("20000\n", 0), "{name}");
        }
        // Deep value through an unproven (polymorphic) path: the
        // runtime tag must stay exact at depth.
        let lit = format!("{}7{}", "[".repeat(70), "]".repeat(70));
        let src = format!(
            "fn id(x) => x\nfn main() {{ i := 0; s := 0; while i < 20000 {{ a := id({lit}); s = s + len(a); i = i + 1 }} print(s) }}\n"
        );
        let (stdout, code) = compile_and_run_capped("f2-poly70", &src, 49152);
        assert_eq!((stdout.as_str(), code), ("20000\n", 0));
    }

    #[test]
    fn audit212_f5_nul_in_string_rejected() {
        // Audit F5: a raw NUL byte in a map key silently collided
        // with the truncated key (strcmp). Now a clean diagnostic.
        let dir = test_dir("audit212-f5");
        let src = "fn main() { m := {\"a\u{0}b\": 1, \"a\": 2}; print(len(m)) }\n";
        let input = write_source(&dir, "nul.grass", src);
        let output = dir.join("nul");
        let err = compile_file(&input, &output, false)
            .expect_err("NUL in string must be a compile error");
        assert!(
            err.iter().any(|d| d.message.contains("NUL")),
            "diagnostic must name the NUL byte: {err:?}"
        );
    }

    #[test]
    fn audit212_rc1_deep_shapes_diagnostic() {
        // RC-1: deep nesting and flat operator chains aborted the
        // compiler with stack overflow (SIGABRT, no diagnostic).
        // Beyond the stated nesting limit every deep shape must be
        // a clean diagnostic naming the limit.
        let deep_array = format!(
            "fn main() {{ print(len({}1{})) }}\n",
            "[".repeat(2000),
            "]".repeat(2000)
        );
        let deep_map = format!(
            "fn main() {{ print(len({}1{})) }}\n",
            "{\"v\": ".repeat(2000),
            "}".repeat(2000)
        );
        let deep_paren = format!(
            "fn main() {{ print({}1{}) }}\n",
            "(".repeat(2000),
            ")".repeat(2000)
        );
        let deep_call = format!(
            "fn id(x) => x\nfn main() {{ print({}1{})) }}\n",
            "id(".repeat(2000),
            ")".repeat(2000)
        );
        let deep_unary = format!("fn main() {{ print({}1) }}\n", "-".repeat(2000));
        let deep_index = format!("fn main() {{ a := [1]; print(a{}) }}\n", "[0]".repeat(2000));
        let flat_chain = format!("fn main() {{ print({}) }}\n", vec!["1"; 10000].join(" + "));
        let flat_and = format!(
            "fn main() {{ print({}) }}\n",
            vec!["true"; 10000].join(" && ")
        );
        let deep_block = format!(
            "fn main() {{ {}print(1){} }}\n",
            "if true { ".repeat(2000),
            " }".repeat(2000)
        );
        let deep_else_if = format!(
            "fn main() {{ {}print(1) }} }}\n",
            "if false { print(0) } else ".repeat(2000)
        );
        let deep_if_expr = format!(
            "fn main() {{ print({}1{})) }}\n",
            "if true { ".repeat(2000),
            " } else { 0 }".repeat(2000)
        );
        for (name, src) in [
            ("rc1-array", deep_array),
            ("rc1-map", deep_map),
            ("rc1-paren", deep_paren),
            ("rc1-call", deep_call),
            ("rc1-unary", deep_unary),
            ("rc1-index", deep_index),
            ("rc1-chain", flat_chain),
            ("rc1-and", flat_and),
            ("rc1-block", deep_block),
            ("rc1-else-if", deep_else_if),
            ("rc1-if-expr", deep_if_expr),
        ] {
            let diags = compile_error(name, &src);
            assert!(
                diags[0].message.contains("too deep"),
                "{name}: {:?}",
                diags[0].message
            );
        }
        // Within the limit, deep-but-legal shapes still compile
        // and run exactly.
        let lit = format!("{}7{}", "[".repeat(100), "]".repeat(100));
        let (stdout, code) = compile_and_run(
            "rc1-within-limit",
            &format!("fn main() {{ a := {lit}; print(len(a)) }}\n"),
        );
        assert_eq!((stdout.as_str(), code), ("1\n", 0));
        let chain = vec!["1"; 200].join(" + ");
        let (stdout, code) =
            compile_and_run("rc1-chain-ok", &format!("fn main() {{ print({chain}) }}\n"));
        assert_eq!((stdout.as_str(), code), ("200\n", 0));
    }

    // ---- audit v2.1.2 PASS-WITH-WARNINGS residuals (v2.1.3):
    // tests written first, proven failing at 1accd7f ----

    #[test]
    fn audit213_chained_type_depth_compiles_fast() {
        // Statement-chained type depth (`x0 := [x]`, `x1 := [x0]`,
        // ...) bypassed the parser nesting limit and compile time
        // grew polynomially (800 decls ~18s release at 1accd7f):
        // `ir_ty` re-resolved (full clone) at every nesting level.
        // 800 chained decls must compile and run quickly and
        // exactly; the elapsed bound is generous for slow CI but
        // far below the old polynomial curve in a debug build.
        let mut src = String::from("fn main() {\n x := [1]\n x0 := [x]\n");
        for i in 1..800 {
            src.push_str(&format!(" x{i} := [x{}]\n", i - 1));
        }
        src.push_str(" print(len(x799))\n}\n");
        let elapsed = typecheck_timed(&src);
        let (stdout, code) = compile_and_run("audit213-chain800", &src);
        assert_eq!((stdout.as_str(), code), ("1\n", 0));
        assert!(
            elapsed.as_secs() < 10,
            "chained type depth typecheck took {elapsed:?} (polynomial regression?)"
        );
    }

    #[test]
    fn audit213_recursion_depth_guarded() {
        // Unbounded recursion segfaulted (exit 139, no diagnostic)
        // at f(1000000) on 1accd7f. Deep-but-legal recursion keeps
        // working; past the stack budget the program must stop
        // with a clean message and exit 1, never a signal.
        let (stdout, code) = compile_and_run(
            "audit213-rec-ok",
            "fn f(n) { if n == 0 { return 0 } return f(n - 1) + 1 }\nfn main() { print(f(100000)) }\n",
        );
        assert_eq!((stdout.as_str(), code), ("100000\n", 0));
        // The diagnostic goes to stderr (v2.1.6); stdout stays
        // clean for program output.
        let (stdout, stderr, code) = compile_and_run_capture(
            "audit213-rec-overflow",
            "fn f(n) { if n == 0 { return 0 } return f(n - 1) + 1 }\nfn main() { print(f(1000000)) }\n",
        );
        assert_eq!(code, 1, "stdout: {stdout:?} stderr: {stderr:?}");
        assert_eq!(stdout, "");
        assert!(
            stderr.contains("recursion too deep"),
            "clean recursion diagnostic on stderr expected, got {stderr:?}"
        );
        // Mutual recursion is guarded by the same budget.
        let (stdout, stderr, code) = compile_and_run_capture(
            "audit213-rec-mutual",
            "fn even(n) { if n == 0 { return true } return odd(n - 1) }\nfn odd(n) { if n == 0 { return false } return even(n - 1) }\nfn main() { print(even(1000000)) }\n",
        );
        assert_eq!(code, 1, "stdout: {stdout:?} stderr: {stderr:?}");
        assert!(stderr.contains("recursion too deep"), "got {stderr:?}");
    }

    // ---- phone test hang (v2.1.4): bounded, loud failures ----

    #[test]
    #[should_panic(expected = "timed out after 2s")]
    fn run_binary_timeout_kills_hung_program() {
        // An infinite loop must become a named test failure in
        // bounded time, not a silent suite hang (2026-12-18
        // phone run: 23+ minutes, no output, CPU idle in top).
        let dir = test_dir("hang-timeout");
        let input = write_source(&dir, "prog.grass", "fn main() { while true { } }\n");
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let _ = run_binary_timeout(&out, 2);
    }

    #[test]
    fn rss_capped_large_stdout_no_deadlock() {
        // v2.1.5 regression: run_rss_capped piped stdout and
        // read it only after exit, so a program printing more
        // than the pipe buffer deadlocked (child blocked on
        // write, parent polling). On the phone (RSS mode) that
        // hung audit212_f1_for_name_reuse for the full 1200s
        // stage timeout; VM VA mode masked it. Forcing the RSS
        // runner directly here catches it on any platform.
        let dir = test_dir("rss-large-stdout");
        let input = write_source(
            &dir,
            "prog.grass",
            "fn main() { i := 0; while i < 200000 { print(\"a\"); i = i + 1 } print(i) }\n",
        );
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let (stdout, code) = run_rss_capped(&out, 49152);
        assert_eq!(code, 0);
        assert_eq!(stdout.len(), 200_000 * 2 + 7);
        assert!(stdout.ends_with("200000\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- audit v2.1.5 PASS-WITH-WARNINGS residuals (v2.1.6):
    // tests written first, proven failing at 37e9efb ----

    #[test]
    fn audit215_deep_type_repeated_use_compiles_fast() {
        // Repeated *use* of a deep-typed variable was still
        // quadratic at 37e9efb: a 5000-deep statement chain plus
        // 5000 uses `yi := x4999[0]` took ~13-20s release,
        // because index checking full-clone `resolve()`d the
        // container type (O(depth) allocation) per statement.
        // Head-only resolution makes each use O(1); the whole
        // program must compile and run exactly, fast.
        let mut src = String::from("fn main() {\n x := [1]\n x0 := [x]\n");
        for i in 1..5000 {
            src.push_str(&format!(" x{i} := [x{}]\n", i - 1));
        }
        for i in 0..5000 {
            src.push_str(&format!(" y{i} := x4999[0]\n"));
        }
        src.push_str(" print(len(y4999))\n}\n");
        let elapsed = typecheck_timed(&src);
        let (stdout, code) = compile_and_run("audit215-deepuse", &src);
        assert_eq!((stdout.as_str(), code), ("1\n", 0));
        assert!(
            elapsed.as_secs() < 10,
            "deep-type repeated use typecheck took {elapsed:?} (quadratic regression?)"
        );
    }

    #[test]
    fn audit215_recursion_fallback_small_stack_guarded() {
        // At 37e9efb, pthread_create failure plus a small host
        // main stack segfaulted (exit 139, no message): the
        // inline fallback budget assumed an 8 MiB main stack.
        // The fallback bounds itself by the actual host stack:
        // deep recursion stops cleanly with exit 1 + stderr
        // diagnostic, shallow recursion still runs exactly,
        // never a signal.
        //
        // Forcing (v2.2.1, audit A1): GRASS_NO_DEDICATED_STACK=1
        // makes the wrapper run inline portably. The v2.2.0
        // version forced pthread failure with `ulimit -v 65536`,
        // which prevents exec itself on Termux/bionic, so the
        // test probe-skipped there — and the skip was silent in
        // both test.sh modes, counted as passed (phone gate
        // green-but-skip-void, fallback-on-bionic UNVERIFIED).
        // No probe, no skip now: the assertions run everywhere.
        let dir = test_dir("audit215-rec-fallback");
        let input = write_source(
            &dir,
            "prog.grass",
            "fn f(n) { if n == 0 { return 0 } return f(n - 1) + 1 }\nfn main() { print(f(1000000)) }\n",
        );
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        for stack_kb in [512, 1024] {
            let mut cmd = Command::new("sh");
            cmd.env("GRASS_NO_DEDICATED_STACK", "1")
                .arg("-c")
                .arg(format!("ulimit -s {stack_kb} && exec \"$0\""))
                .arg(&out);
            let (stdout, stderr, code) = run_capture(cmd, &dir, 60);
            assert_eq!(
                code, 1,
                "ulimit -s {stack_kb}: stdout {stdout:?} stderr {stderr:?}"
            );
            assert!(
                stderr.contains("recursion too deep"),
                "ulimit -s {stack_kb}: clean diagnostic expected, got {stderr:?}"
            );
        }
        // Shallow recursion under the same forcing runs exactly.
        let input = write_source(
            &dir,
            "shallow.grass",
            "fn f(n) { if n == 0 { return 0 } return f(n - 1) + 1 }\nfn main() { print(f(100)) }\n",
        );
        let out = dir.join("shallow");
        compile_file(&input, &out, false).expect("shallow program must compile");
        let mut cmd = Command::new("sh");
        cmd.env("GRASS_NO_DEDICATED_STACK", "1")
            .arg("-c")
            .arg("ulimit -s 512 && exec \"$0\"")
            .arg(&out);
        let (stdout, stderr, code) = run_capture(cmd, &dir, 60);
        assert_eq!((stdout.as_str(), code), ("100\n", 0), "stderr: {stderr:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- JSON dynamic value (v2.2.0) ----

    #[test]
    fn json_parse_access_stringify_roundtrip() {
        let (stdout, code) = compile_and_run(
            "json-roundtrip",
            "fn main() {\n v := json_parse(\"{\\\"name\\\": \\\"zyel\\\", \\\"age\\\": 30, \\\"tags\\\": [\\\"a\\\", true, null], \\\"nested\\\": {\\\"x\\\": -5}}\")\n print(json_kind(v))\n print(json_as_string(json_get(v, \"name\")))\n print(json_as_int(json_get(v, \"age\")) + 1)\n print(json_len(json_get(v, \"tags\")))\n print(json_kind(json_at(json_get(v, \"tags\"), 2)))\n print(json_is_null(json_at(json_get(v, \"tags\"), 2)))\n print(json_as_bool(json_at(json_get(v, \"tags\"), 1)))\n print(json_has(v, \"nested\"))\n print(json_has(v, \"nope\"))\n print(json_stringify(v))\n print(v)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "object\nzyel\n31\n3\nnull\ntrue\ntrue\ntrue\nfalse\n{\"name\":\"zyel\",\"age\":30,\"tags\":[\"a\",true,null],\"nested\":{\"x\":-5}}\n{\"name\":\"zyel\",\"age\":30,\"tags\":[\"a\",true,null],\"nested\":{\"x\":-5}}\n"
        );
    }

    #[test]
    fn json_escapes_unicode_and_duplicate_keys() {
        let (stdout, code) = compile_and_run(
            "json-escapes",
            "fn main() {\n print(json_as_string(json_parse(\"\\\"a\\\\u0041\\\\n\\\\\\\"b\\\\\\\"\\\\\\\\\\\\/\\\"\")))\n print(json_stringify(json_parse(\"\\\"x\\\\u00e9\\\\ud83d\\\\ude00\\\"\")))\n print(json_stringify(json_parse(\"{\\\"a\\\": 1, \\\"b\\\": 2, \\\"a\\\": 3}\")))\n print(json_as_int(json_parse(\"-9223372036854775808\")))\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "aA\n\"b\"\\/\n\"x\u{e9}\u{1f600}\"\n{\"a\":3,\"b\":2}\n-9223372036854775808\n"
        );
    }

    #[test]
    fn json_in_containers_functions_and_aliasing() {
        // JSON values in arrays/maps, through polymorphic and
        // json-pinned functions, aliased and reassigned: exact
        // stdout; leak exactness is the harness's job.
        let (stdout, code) = compile_and_run(
            "json-containers",
            "fn id(x) => x\nfn age(v) => json_as_int(json_get(v, \"age\"))\nfn main() {\n v := json_parse(\"{\\\"age\\\": 41, \\\"items\\\": [1, 2]}\")\n print(age(v))\n print(json_as_int(id(json_parse(\"7\"))))\n print(id(3))\n a := [v, json_parse(\"[9]\")]\n print(a)\n m := {\"j\": v}\n print(age(m[\"j\"]))\n b := v\n v = json_parse(\"null\")\n print(age(b))\n print(json_kind(v))\n child := json_get(b, \"items\")\n b = json_parse(\"0\")\n print(json_as_int(json_at(child, 1)))\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "41\n7\n3\n[{\"age\":41,\"items\":[1,2]}, [9]]\n41\n41\nnull\n2\n"
        );
    }

    #[test]
    fn json_runtime_errors_are_clean() {
        for (name, src, want) in [
            ("json-err-kind", "fn main() { print(json_as_int(json_parse(\"\\\"x\\\"\"))) }\n",
             "grass: json_as_int needs an int (found string)\n"),
            ("json-err-key", "fn main() { print(json_get(json_parse(\"{}\"), \"k\")) }\n",
             "grass: json key not found: \"k\"\n"),
            ("json-err-at", "fn main() { print(json_at(json_parse(\"[1] \"), 5)) }\n",
             "grass: json index 5 out of bounds (array length 1)\n"),
            ("json-err-float-overflow", "fn main() { print(json_parse(\"1e999\")) }\n",
             "grass: json parse error at byte 0: float out of range (Grass floats are finite 64-bit f64, up to about 1.7976931348623157e308)\n"),
            ("json-err-float-invalid", "fn main() { print(json_parse(\"1.\")) }\n",
             "grass: json parse error at byte 2: invalid number\n"),
            ("json-err-overflow", "fn main() { print(json_parse(\"9223372036854775808\")) }\n",
             "grass: json parse error at byte 0: integer out of range (Grass integers are 64-bit; write a fraction or exponent for a float)\n"),
            ("json-err-trailing", "fn main() { print(json_parse(\"1 2\")) }\n",
             "grass: json parse error at byte 2: trailing characters after the JSON value\n"),
            ("json-err-len", "fn main() { print(json_len(json_parse(\"3\"))) }\n",
             "grass: json_len needs an array or object (found int)\n"),
        ] {
            let (stdout, stderr, code) = compile_and_run_capture(name, src);
            assert_eq!(
                (stdout.as_str(), stderr.as_str(), code),
                ("", want, 1),
                "{name}"
            );
        }
        // Nesting past the limit is a clean error, not a crash.
        let deep = "[".repeat(200) + &"]".repeat(200);
        let src = format!("fn main() {{ print(json_parse(\"{deep}\")) }}\n");
        let (stdout, stderr, code) = compile_and_run_capture("json-err-deep", &src);
        assert_eq!(code, 1);
        assert_eq!(stdout, "");
        assert!(stderr.contains("nesting too deep (limit 128)"), "{stderr}");
    }

    #[test]
    fn json_type_mixing_is_compile_error() {
        for (name, src, needle) in [
            (
                "json-mix-add",
                "fn main() { v := json_parse(\"1\") print(v + 1) }\n",
                "needs two integers or two floats (found a JSON value",
            ),
            (
                "json-mix-eq",
                "fn main() { v := json_parse(\"1\") print(v == v) }\n",
                "cannot compare JSON values",
            ),
            (
                "json-mix-index",
                "fn main() { v := json_parse(\"{}\" ) print(v[\"a\"]) }\n",
                "cannot index a JSON value",
            ),
            (
                "json-mix-len",
                "fn main() { v := json_parse(\"[]\") print(len(v)) }\n",
                "len(...) does not measure a JSON value",
            ),
            (
                "json-mix-array",
                "fn main() { a := [1, json_parse(\"2\")] print(a) }\n",
                "array elements must all have the same type",
            ),
            (
                "json-mix-parse",
                "fn main() { print(json_parse(1)) }\n",
                "json_parse(...) needs a string",
            ),
            (
                "json-mix-arg",
                "fn f(v) => json_as_int(v)\nfn main() { print(f(1)) }\n",
                "expects a JSON value",
            ),
        ] {
            let diags = compile_error(name, src);
            assert!(
                diags.iter().any(|d| d.message.contains(needle)),
                "{name}: {diags:?}"
            );
        }
    }

    // ---- HTTP builtins (v2.3): loopback TLS server fixture.
    // The embedded CA/server/bad certificates are TEST-ONLY
    // (loopback, generated for this suite, 100-year validity);
    // the server key protects nothing. Tests point OpenSSL's
    // standard SSL_CERT_FILE at the test CA so verification
    // stays ON against a known bundle — there is no insecure
    // mode to test with, by design.

    const HTTP_TEST_CA: &str = r#"-----BEGIN CERTIFICATE-----
MIIDEzCCAfugAwIBAgIUQY+fG5hOLje2brLKCqgZ349moqkwDQYJKoZIhvcNAQEL
BQAwGDEWMBQGA1UEAwwNR3Jhc3MgVGVzdCBDQTAgFw0yNjEyMjAwODQwMjNaGA8y
MTI2MTEyNjA4NDAyM1owGDEWMBQGA1UEAwwNR3Jhc3MgVGVzdCBDQTCCASIwDQYJ
KoZIhvcNAQEBBQADggEPADCCAQoCggEBAMWpI1CRjim77Bg/lglLtB7KDixm7NZK
LaHQO1UmnJBDq2tiflhpG0l0wUSRFeU0B59lsNFvUb+01/jjMrPWPvvbVGgjHuWk
xeR+Nl2JANYM27W2rziiVlJ/5HHBUtdv/KNjaFQRRiSpf7f4Ds3XdxE7mRG1etFZ
MgraiQ2atG41QoHFvfh1adaYQ4dBXLCV9bdPdgdxa/I4eDAqZPWgoRzOpUplguVd
CyzQTSi9I1zc5vPGH2vxjmkD2P6Gub0Xsz5c2pD4mSNuESO3gWRfEeUpowjTLd90
NFeOKmErwtHBbsy/G+/icfN674b311wspJfnzjVIbIAy2/6203JODI8CAwEAAaNT
MFEwHQYDVR0OBBYEFEeVkda6MC6BnBNd92TaR+/zwQXSMB8GA1UdIwQYMBaAFEeV
kda6MC6BnBNd92TaR+/zwQXSMA8GA1UdEwEB/wQFMAMBAf8wDQYJKoZIhvcNAQEL
BQADggEBAMMhOzQbheF0VA0U/irBDwWTpuHX8eE5IuxLsBIuRMuGS9vHUMC4Fosc
ghWXRPxVvbuDFhrCXoKY1KgB0J684P52Cib7Z/XKJVD3f2uSvmiSsn2yTEcEohyl
DkR5vt89hqgX5CH4GcK4hdHygcWU4zIx1/BOJdExksiwWcqYNMymiV9vkNiVp2Gh
3DCwXTYjoVj+uxhNFsZxWFH1YqJBB/TeH2ROX1ayCE/Mcj5ICiAW4W1dr0Eu/iXO
SQ4OXwhAaphLHZMF1gxUILNAuQDH2EUl05pBWVQABHjlj7F4ZwjICx2C4pIb06Ix
f2vR/lW4HIxjUgYulhQ9JfQS+ZQDOAM=
-----END CERTIFICATE-----
"#;
    const HTTP_TEST_CERT: &str = r#"-----BEGIN CERTIFICATE-----
MIIDGjCCAgKgAwIBAgIUCUgnUZpd+WNUwEvG4Mo4v06urlIwDQYJKoZIhvcNAQEL
BQAwGDEWMBQGA1UEAwwNR3Jhc3MgVGVzdCBDQTAgFw0yNjEyMjAwODQwMjNaGA8y
MTI2MTEyNjA4NDAyM1owFDESMBAGA1UEAwwJMTI3LjAuMC4xMIIBIjANBgkqhkiG
9w0BAQEFAAOCAQ8AMIIBCgKCAQEAxiYFk75+NN16lQaxexwY67ua1otP6wQgNLK0
NCUlsPaDFjastUW+RCaGpBkBO+dF1kwWocq26iRpV6d6GeGIijI1pQlI8Xl4dm/6
KXUk1I+AWyS7YD8elPWItUFFgkaTa0KBmmImNSHSpVHUiZ2m8B9i8J2tnMi6Nr+3
rfXb96v5qBkjB4KOID4s7iONkMRCBOZvljBf8BGifnxyeLk5+EqrFbCbAawm1olo
WszFoNfQJT6d9+ZoLe4Jyxu+BPCfXcuCo6E/X5eJmrhl96Cadmpzpp1LSV+D5jgu
b8QBNABKK3y2Pdaa2VHTmhUD65oGQp2hoRl56+xQ2CWSMvCLSQIDAQABo14wXDAa
BgNVHREEEzARhwR/AAABgglsb2NhbGhvc3QwHQYDVR0OBBYEFJHirEMXUeNKneTV
e1LNzlVUJFpfMB8GA1UdIwQYMBaAFEeVkda6MC6BnBNd92TaR+/zwQXSMA0GCSqG
SIb3DQEBCwUAA4IBAQCiD1HwQSIFDC5SllSy3V3W0eDnQ0k79BuVRA7on8i+GD+S
FSCxDHIl3AB0hyCXkZ4hOavGL24Y0b3lb4ueWjMfP4pvaPNcn4N6VgcuNww5u6fu
b1APmDgVQA1N+WzZbw97ZOt7JxmjPh+ze1boOzC0D2pf/M00IjLX5SXaP3BxkxW1
iQpYCUtq8XyMeu98z98N4ub09OPwrkwQKxe8sDt6WvdmpyOV+XVDBOfwc3H2YRs0
ecR2/Chp27X0L5FfdQmXrx0OP+CXEDimd7Ihj69irr0I2+KCyBeYvh/sUiI4fwwz
90vU06lmj48u9/WD3Jk9vuMP91+vrAwg+wwkh6bA
-----END CERTIFICATE-----
"#;
    const HTTP_TEST_KEY: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQDGJgWTvn403XqV
BrF7HBjru5rWi0/rBCA0srQ0JSWw9oMWNqy1Rb5EJoakGQE750XWTBahyrbqJGlX
p3oZ4YiKMjWlCUjxeXh2b/opdSTUj4BbJLtgPx6U9Yi1QUWCRpNrQoGaYiY1IdKl
UdSJnabwH2Lwna2cyLo2v7et9dv3q/moGSMHgo4gPizuI42QxEIE5m+WMF/wEaJ+
fHJ4uTn4SqsVsJsBrCbWiWhazMWg19AlPp335mgt7gnLG74E8J9dy4KjoT9fl4ma
uGX3oJp2anOmnUtJX4PmOC5vxAE0AEorfLY91prZUdOaFQPrmgZCnaGhGXnr7FDY
JZIy8ItJAgMBAAECggEAJ1mvq9qdx7PgPy44GuHGlTIJmufJtDt6hdyjauOhq5YZ
DFVJUSqLkY8xF++bTiEsvlUX/YN7dd5LSUwKNI+UhRVZj+/bG5Fq+eJdBNStvsTM
0czmpUODuENWpeBThH6tkhSAFn+9ZLnV0l0A319+opspE+3MZ6F5UZwbRyHXUETt
8h1/p/0//IOLsjFLbt9GSg3WT282cZPm2ny3fHG4hkGp6UJEtm308wo8EKRtWMMY
jIn0CpP4rsQG70ZHJ0c+CzCgiRYNpOh40CQc/Q/yooSVDsS05rMymw2S6sMdWn/b
RiXgRuNHwVFn34+J/LDa03Y9A0Iyas1mjI8gP9eXzQKBgQD66d1WvxtYmFfoKL1n
GBnrxWdUU6Jg4l2G+hpggyTIwLdSHMteSI/F4E52ivpyB8n2Hw6rrr/aUp+3YNdU
tu7fxEK4Q9pR+l0SNWd2rvs1zkqwvODJ4S/6YBzfA58Ma5xkyoeu4m1oZ54TRkyI
ucm7BJ88XPS0n0nWs/kIhBBbhwKBgQDKKlQ7bRvG0LS3fUpYRYKuBuyZnLrESOwF
C/ljlcPdxi0zMD4BuF6yfhCiF+GhNd8IKBZ7h6QFfg7anwlf2jQ75zdTC1Lmzo6P
OSjJVm+LMzQgteRSwyfcK66TxIn6Hu6wcp4UqItPqVMcV6ZiDWN9ulL3L21qvY++
pr9L69C2rwKBgQD3liTOIC0/srOrZefe/q01NMjNMOmdaECZm9jDOyTk4yUBZWBX
XIph2wARgPm342+p6ON1DS5KpBTtwiU4dnonW2XqpSmcksub2A6L0gYYBcM1umql
SgspqAVVGiGrA9SCsEZKjyseRoB4zHlgwNMKM3lc+uyL/lHCBjzJ5matqQKBgQCS
YKu0i3+9KIhxAwq9dzbzgpf1cYHZdWNPFChybpHvFfrMQXXkEPagDp9Efj4kV7kx
UrVUpBWi1G805EoJWRjQ9s0cF+riq1SVZzGc9jS1eVGZDZpQQnWt+QLigz/UFmmE
4LiNBKw59cPzlZMnE8Kh2jMQPwreanqV9G42LnxkiQKBgQCOBz6n+/9G+/0RP7Db
Bb27JQbLbrzSdgI+T94lUukKsZ26gI0t9Bs1qbFlpDaci5FdtTnPV6WCGOEYnEAd
Mv3Jk+8L2KtVOo2jCTrEbSTsOzHX7acIcxi/DSthogkqeeqXjHywBjfPydSSRck+
RxNmU6MkOAdbNvk6Jaj9N0btUQ==
-----END PRIVATE KEY-----
"#;
    const HTTP_TEST_BAD_CERT: &str = r#"-----BEGIN CERTIFICATE-----
MIIDHDCCAgSgAwIBAgIUJrT7Dn5UAIvAxfyO8Yjz16tAyGwwDQYJKoZIhvcNAQEL
BQAwFDESMBAGA1UEAwwJMTI3LjAuMC4xMCAXDTI2MTIyMDA4NDAyNFoYDzIxMjYx
MTI2MDg0MDI0WjAUMRIwEAYDVQQDDAkxMjcuMC4wLjEwggEiMA0GCSqGSIb3DQEB
AQUAA4IBDwAwggEKAoIBAQDI2Bn4vVTQYgGsg47b06DwHyxp5CW9iT2pb+N0NVqI
ZgniPuzjRVQ+wkiFni9EKFPyXMxxMFBegCenvifbRmY66ASGSjU9tTkT/SX+m+PE
bOHBD5SHyGLmVv2DlHLjcCTgKaut34ojBezSsFI/uQ0s0EcL4vw1jXQLh11WSzwE
H6EQBw//Viib6lfge2palEeTUJuRHtMhKIkNqh8zcnPl+HZ9vRlvuaFQPgc+Aikf
AKwli5VETB2oFlNmC0/G6eUeiRuI7fevU/bCF85xTqIGTuaTd52QVQUFI56LaQny
DQqUgAi7F6YsIdacGX5t9RQ43kehnuSRXDCsULPZhrizAgMBAAGjZDBiMB0GA1Ud
DgQWBBQqzxz353gtsuA8Y5CUgXR6qxRXuTAfBgNVHSMEGDAWgBQqzxz353gtsuA8
Y5CUgXR6qxRXuTAPBgNVHRMBAf8EBTADAQH/MA8GA1UdEQQIMAaHBH8AAAEwDQYJ
KoZIhvcNAQELBQADggEBAEkZDfii9qSc0rCzPSnjueZ1099GI7+uT5HzJTVXSiyq
6UAU+i8Z6Fh8xlrhoUIVgydBlCP/BkF23avRGKnczD6cAwqWzdyjqaO3DvA5lXkf
+jih9abCvtZ9zck9cr7adERtqaYfB+ddYA2AxseCa6/xufaZ+1BSmavc73vy07/x
J7vk+piSVIddqNrM4gFEOohFJkGWPk31823/SCWTaaGU1uNf8BPK+7WrLcOK76eu
FVA2tTeBBffeFBpEsCuvZcSHan1/4nx7bE1vu8HRMql1RXNsjmutWBNHe6SAMtYa
cDXKWY1XPr0B14livaAtoqfJLSNIcstrtcsHEbjtHTc=
-----END CERTIFICATE-----
"#;
    const HTTP_TEST_BAD_KEY: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQDI2Bn4vVTQYgGs
g47b06DwHyxp5CW9iT2pb+N0NVqIZgniPuzjRVQ+wkiFni9EKFPyXMxxMFBegCen
vifbRmY66ASGSjU9tTkT/SX+m+PEbOHBD5SHyGLmVv2DlHLjcCTgKaut34ojBezS
sFI/uQ0s0EcL4vw1jXQLh11WSzwEH6EQBw//Viib6lfge2palEeTUJuRHtMhKIkN
qh8zcnPl+HZ9vRlvuaFQPgc+AikfAKwli5VETB2oFlNmC0/G6eUeiRuI7fevU/bC
F85xTqIGTuaTd52QVQUFI56LaQnyDQqUgAi7F6YsIdacGX5t9RQ43kehnuSRXDCs
ULPZhrizAgMBAAECggEAChnUNI5RFanYK7TyGlwqW+k1cp3myAF++GaIKfAE/Zck
KBzCDSwPcJiUzSOHfQYKMsY4AflMEXSgie8mUgDYY14H3DkfNFtI45h3sLZmXhqb
v/nonmuVjcASP+vXW1jogd2WpMf5Somhv3berBXCc96FtDNWO9tBWtMT/qMKAar+
nDzOqN37aYR0KFbmj07hR1SMHSjr0vYCNl0FRzpu+biyT9TtiZkx1yHKpb46tjnm
9c+1F9/KtJL7a+1XXD1/UR4TvixgZD+yE4rWeQnnTNrgpgRZIajbV+JQKPX4o95k
j/hfsqyQaXqqf65D5sVuEsVz/yd4pB65CwEGRnxdAQKBgQD9NrPyvoDHabgIoVRf
00Y2cG+TVkNI60IxfYUZhvA9oKiHQtxzLyvp8XkNOYZ8nmKW1xwEJ6xnwwnwH25c
Hz6RjBe7/e/wSvCg+3PqIhh/MaqtkZ4/LdqxFIrWco7Pd9LfkE+/NwNT8BgtUvUe
1Vecuzwb0a5ehXkQu4fJoDZoxQKBgQDLDd/wEx0f/gNET7ERgKs5qeIB4jvGLk0V
+xP2bmUlyu4RXRyBFcc8UNFD/tKg+M2GaoAeMV7jiURPeiBssnn2ecp4sEO7iamt
wei0yPf5S8X4UP63ZM8QxobCQCSqzPFvfjaGyzRkZ+pIyvJi7uFwo+JETwyALN5f
znMRaFUDFwKBgQD33MxZGdHFYd8b05BcHNvl/jm55/8FKgUpnMzlKAmSyekuPmy8
87fw0MbGA0F6SzAGp5ptFsjU6T6ZJqtI0ezVXGT/SJvOhAz4CCx3S9je6SdBsAFP
pvsjzA/7yzewLoLlBMaLTrabO7Lu6v22qO+SJFW6hY5CSDUyA9/vpjycYQKBgQCs
kRkdPhFFjCoYlyWj+1cJhaBG+47TSaxHnv+DMqURrloPNbOw3OJbF1AR2nIFTg3V
S5OglVLQS2tbpC4EUtYmK7FwSlT1//PNcPulERr1qnkQJT2kfK8h0abbVYoUAmK5
32jVu8LGBi5tONUwUVYU1aLJbOjx0bAXeiv+wk1ldwKBgBPyCS61CBRpEhYGncgP
DZ1m4pILR1PVMTdeWS0iRqhe0xmAY/4yNj0EM/WATOj00EnWkUCke3d6nuEf1EI6
J+9i+TNlCGaztDctFGlH7fUTft1/zte14qv3Fr8GP8aYaEfU+jcw6agBkNd0zZob
HLNjwQYuGAABYmLFwqjZPUZr
-----END PRIVATE KEY-----
"#;
    const HTTP_TEST_SERVER_C: &str = r##"/* Loopback HTTPS test server for Grass HTTP tests (v2.3).
 * Usage: server CERT KEY COUNT — binds 127.0.0.1:0, prints
 * the port, serves COUNT connections, path-routed. */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <openssl/ssl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int port_no;

static void respond(SSL *ssl, const char *head, const char *body,
                    size_t body_len) {
    SSL_write(ssl, head, (int)strlen(head));
    if (body && body_len) SSL_write(ssl, body, (int)body_len);
}

int main(int argc, char **argv) {
    (void)argc;
    signal(SIGPIPE, SIG_IGN);
    SSL_CTX *ctx = SSL_CTX_new(TLS_server_method());
    if (!ctx || SSL_CTX_use_certificate_file(ctx, argv[1],
                                             SSL_FILETYPE_PEM) != 1 ||
        SSL_CTX_use_PrivateKey_file(ctx, argv[2], SSL_FILETYPE_PEM) != 1)
        return 2;
    int count = atoi(argv[3]);
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in addr = {0};
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = 0;
    if (bind(listener, (struct sockaddr *)&addr, sizeof(addr)) != 0 ||
        listen(listener, 16) != 0)
        return 3;
    socklen_t len = sizeof(addr);
    getsockname(listener, (struct sockaddr *)&addr, &len);
    port_no = ntohs(addr.sin_port);
    printf("%d\n", port_no);
    fflush(stdout);
    int accept_failures = 0;
    for (int i = 0; i < count; i++) {
        int fd = accept(listener, NULL, NULL);
        if (fd < 0) {
            /* Transient accept errors (EINTR, ECONNABORTED
             * under load on the phone) must not kill the
             * server mid-count: every remaining fetch then
             * fails and the leak test dies on an error
             * object, not a leak (v3.27 phone RED). Bounded:
             * a dead listener still exits. A failed accept
             * served nobody, so it does not consume count. */
            if (++accept_failures > 64) return 4;
            i--;
            continue;
        }
        accept_failures = 0;
        SSL *ssl = SSL_new(ctx);
        SSL_set_fd(ssl, fd);
        if (SSL_accept(ssl) != 1) {
            SSL_free(ssl);
            close(fd);
            continue;
        }
        char req[65536] = "";
        size_t used = 0;
        /* Read headers, then Content-Length body bytes. */
        while (used + 1 < sizeof(req) &&
               !strstr(req, "\r\n\r\n")) {
            int n = SSL_read(ssl, req + used,
                             (int)(sizeof(req) - used - 1));
            if (n <= 0) break;
            used += (size_t)n;
            req[used] = '\0';
        }
        req[used] = '\0';
        char method[16] = "", path[1024] = "";
        sscanf(req, "%15s %1023s", method, path);
        long content_length = 0;
        const char *cl = strcasestr(req, "content-length:");
        if (cl) content_length = strtol(cl + 15, NULL, 10);
        char *body_at = strstr(req, "\r\n\r\n");
        size_t have = body_at ? used - (size_t)(body_at + 4 - req) : 0;
        while ((long)have < content_length &&
               used + 1 < sizeof(req)) {
            int n = SSL_read(ssl, req + used,
                             (int)(sizeof(req) - used - 1));
            if (n <= 0) break;
            used += (size_t)n;
            have += (size_t)n;
            req[used] = '\0';
        }
        char head[1024];
        if (strcmp(path, "/ok") == 0) {
            const char *body = "{\"hello\":\"grass\"}";
            snprintf(head, sizeof(head),
                     "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                     "Content-Length: %zu\r\nConnection: close\r\n\r\n",
                     strlen(body));
            respond(ssl, head, body, strlen(body));
        } else if (strcmp(path, "/echo") == 0) {
            /* Body: METHOD|request-body */
            char body[8192];
            int n = snprintf(body, sizeof(body), "%s|%.*s", method,
                             (int)content_length,
                             body_at ? body_at + 4 : "");
            snprintf(head, sizeof(head),
                     "HTTP/1.1 200 OK\r\nContent-Length: %d\r\n"
                     "Connection: close\r\n\r\n", n);
            respond(ssl, head, body, (size_t)n);
        } else if (strcmp(path, "/status") == 0) {
            respond(ssl,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n"
                    "Connection: close\r\n\r\n",
                    "nope", 4);
        } else if (strcmp(path, "/redirect") == 0) {
            respond(ssl,
                    "HTTP/1.1 302 Found\r\nLocation: /ok\r\n"
                    "Content-Length: 0\r\nConnection: close\r\n\r\n",
                    NULL, 0);
        } else if (strcmp(path, "/rel/a") == 0) {
            respond(ssl,
                    "HTTP/1.1 302 Found\r\nLocation: ../ok\r\n"
                    "Content-Length: 0\r\nConnection: close\r\n\r\n",
                    NULL, 0);
        } else if (strcmp(path, "/downgrade") == 0) {
            respond(ssl,
                    "HTTP/1.1 302 Found\r\n"
                    "Location: http://127.0.0.1/ok\r\n"
                    "Content-Length: 0\r\nConnection: close\r\n\r\n",
                    NULL, 0);
        } else if (strcmp(path, "/loop") == 0) {
            respond(ssl,
                    "HTTP/1.1 302 Found\r\nLocation: /loop\r\n"
                    "Content-Length: 0\r\nConnection: close\r\n\r\n",
                    NULL, 0);
        } else if (strcmp(path, "/post-redirect") == 0) {
            respond(ssl,
                    "HTTP/1.1 307 Temporary Redirect\r\n"
                    "Location: /echo\r\nContent-Length: 0\r\n"
                    "Connection: close\r\n\r\n",
                    NULL, 0);
        } else if (strcmp(path, "/chunked") == 0) {
            respond(ssl,
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n"
                    "Connection: close\r\n\r\n"
                    "5\r\nhello\r\n6\r\n grass\r\n0\r\n\r\n",
                    NULL, 0);
        } else if (strcmp(path, "/binary") == 0) {
            const char body[3] = {(char)0xff, (char)0xfe, 'x'};
            respond(ssl,
                    "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n"
                    "Connection: close\r\n\r\n",
                    body, 3);
        } else if (strcmp(path, "/big") == 0) {
            snprintf(head, sizeof(head),
                     "HTTP/1.1 200 OK\r\nContent-Length: %d\r\n"
                     "Connection: close\r\n\r\n",
                     5 * 1024 * 1024);
            SSL_write(ssl, head, (int)strlen(head));
            static char chunk[16384];
            memset(chunk, 'a', sizeof(chunk));
            for (int sent = 0; sent < 5 * 1024 * 1024;
                 sent += (int)sizeof(chunk)) {
                if (SSL_write(ssl, chunk, (int)sizeof(chunk)) <= 0)
                    break;
            }
        } else if (strcmp(path, "/pad") == 0) {
            static char pad[65536];
            memset(pad, 'a', sizeof(pad));
            snprintf(head, sizeof(head),
                     "HTTP/1.1 200 OK\r\nContent-Length: %zu\r\n"
                     "Connection: close\r\n\r\n", sizeof(pad));
            respond(ssl, head, pad, sizeof(pad));
        } else if (strcmp(path, "/upper-redirect") == 0) {
            snprintf(head, sizeof(head),
                     "HTTP/1.1 302 Found\r\n"
                     "Location: HTTPS://127.0.0.1:%d/ok\r\n"
                     "Content-Length: 0\r\nConnection: close\r\n\r\n",
                     port_no);
            respond(ssl, head, NULL, 0);
        } else if (strcmp(path, "/scheme-redirect") == 0) {
            respond(ssl,
                    "HTTP/1.1 302 Found\r\n"
                    "Location: ftp://127.0.0.1/ok\r\n"
                    "Content-Length: 0\r\nConnection: close\r\n\r\n",
                    NULL, 0);
        } else if (strcmp(path, "/dup-cl") == 0) {
            respond(ssl,
                    "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n"
                    "Content-Length: 5\r\nConnection: close\r\n\r\n",
                    "nope!", 5);
        } else if (strcmp(path, "/cl-junk") == 0) {
            respond(ssl,
                    "HTTP/1.1 200 OK\r\nContent-Length: 4junk\r\n"
                    "Connection: close\r\n\r\n",
                    "nope", 4);
        } else if (strcmp(path, "/te-junk") == 0) {
            respond(ssl,
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: xchunked\r\n"
                    "Content-Length: 4\r\nConnection: close\r\n\r\n",
                    "nope", 4);
        } else if (strcmp(path, "/te-gzip") == 0) {
            respond(ssl,
                    "HTTP/1.1 200 OK\r\n"
                    "Transfer-Encoding: gzip, chunked\r\n"
                    "Connection: close\r\n\r\n"
                    "4\r\nnope\r\n0\r\n\r\n",
                    NULL, 0);
        } else if (strcmp(path, "/chunk-junk") == 0) {
            respond(ssl,
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n"
                    "Connection: close\r\n\r\n"
                    "4junk\r\nnope\r\n0\r\n\r\n",
                    NULL, 0);
        } else if (strcmp(path, "/bad-status") == 0) {
            respond(ssl,
                    "HTTP/999.999 200 OK\r\nContent-Length: 4\r\n"
                    "Connection: close\r\n\r\n",
                    "nope", 4);
        } else if (strcmp(path, "/bad-status2") == 0) {
            respond(ssl,
                    "HTTP/1.1 200OK\r\nContent-Length: 4\r\n"
                    "Connection: close\r\n\r\n",
                    "nope", 4);
        } else if (strcmp(path, "/big-headers") == 0) {
            /* 60 KiB reason phrase + 60 KiB header: each line
             * under the per-line cap, the block over 64 KiB. */
            static char big[130000];
            int n = snprintf(big, sizeof(big), "HTTP/1.1 200 ");
            memset(big + n, 'r', 60000);
            n += 60000;
            n += snprintf(big + n, sizeof(big) - (size_t)n,
                          "\r\nX-Pad: ");
            memset(big + n, 'p', 60000);
            n += 60000;
            n += snprintf(big + n, sizeof(big) - (size_t)n,
                          "\r\nContent-Length: 4\r\n"
                          "Connection: close\r\n\r\nnope");
            SSL_write(ssl, big, n);
        } else if (strcmp(path, "/interim-flood") == 0) {
            /* Twenty interim 103 blocks, ~4 KiB of headers
             * each: total header bytes over the 64 KiB cap. */
            static char pad[4096];
            memset(pad, 'p', sizeof(pad) - 1);
            pad[sizeof(pad) - 1] = '\0';
            for (int i = 0; i < 20; i++) {
                snprintf(head, sizeof(head),
                         "HTTP/1.1 103 Early Hints\r\nX-Pad: ");
                SSL_write(ssl, head, (int)strlen(head));
                SSL_write(ssl, pad, (int)strlen(pad));
                SSL_write(ssl, "\r\n\r\n", 4);
            }
            respond(ssl,
                    "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n"
                    "Connection: close\r\n\r\n",
                    "nope", 4);
        } else if (strcmp(path, "/big-trailers") == 0) {
            static char pad[4096];
            memset(pad, 'p', sizeof(pad) - 1);
            pad[sizeof(pad) - 1] = '\0';
            respond(ssl,
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n"
                    "Connection: close\r\n\r\n"
                    "4\r\nnope\r\n0\r\n",
                    NULL, 0);
            for (int i = 0; i < 20; i++) {
                SSL_write(ssl, "X-Trailer: ", 11);
                SSL_write(ssl, pad, (int)strlen(pad));
                SSL_write(ssl, "\r\n", 2);
            }
            SSL_write(ssl, "\r\n", 2);
        } else if (strcmp(path, "/gzip") == 0) {
            respond(ssl,
                    "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n"
                    "Content-Length: 2\r\nConnection: close\r\n\r\n",
                    "xx", 2);
        } else if (strcmp(path, "/headers") == 0) {
            /* Echo the two custom headers (or "none"). */
            const char *auth = strcasestr(req, "authorization:");
            const char *proxy = strcasestr(req, "proxy-authorization:");
            const char *xt = strcasestr(req, "x-test:");
            char body[8192];
            int n = snprintf(body, sizeof(body),
                             "auth=%s|proxy=%s|xt=%s",
                             auth ? "yes" : "none",
                             proxy ? "yes" : "none",
                             xt ? "yes" : "none");
            snprintf(head, sizeof(head),
                     "HTTP/1.1 200 OK\r\nContent-Length: %d\r\n"
                     "Connection: close\r\n\r\n", n);
            respond(ssl, head, body, (size_t)n);
        } else if (strcmp(path, "/headers-redirect") == 0) {
            respond(ssl,
                    "HTTP/1.1 302 Found\r\nLocation: /headers\r\n"
                    "Content-Length: 0\r\nConnection: close\r\n\r\n",
                    NULL, 0);
        } else if (strcmp(path, "/nul-headers") == 0) {
            /* Audit v2.3.2 residual: bytes after an embedded
             * NUL were not counted against the header cap. */
            static char big[200000];
            int n = snprintf(big, sizeof(big),
                             "HTTP/1.1 200 OK\r\n");
            for (int i = 0; i < 4; i++) {
                n += snprintf(big + n, sizeof(big) - (size_t)n,
                              "X-Pad: a");
                big[n++] = '\0';
                memset(big + n, 'b', 40000);
                n += 40000;
                n += snprintf(big + n, sizeof(big) - (size_t)n,
                              "\r\n");
            }
            n += snprintf(big + n, sizeof(big) - (size_t)n,
                          "Content-Length: 4\r\n"
                          "Connection: close\r\n\r\nnope");
            SSL_write(ssl, big, n);
        } else if (strcmp(path, "/cl-wrap") == 0) {
            /* 2^64 + 4 wrapped to 4 at v2.3.2. */
            respond(ssl,
                    "HTTP/1.1 200 OK\r\n"
                    "Content-Length: 18446744073709551620\r\n"
                    "Connection: close\r\n\r\n",
                    "nope", 4);
        } else if (strcmp(path, "/cl-wrap-dup") == 0) {
            respond(ssl,
                    "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n"
                    "Content-Length: 18446744073709551620\r\n"
                    "Connection: close\r\n\r\n",
                    "nope", 4);
        } else if (strcmp(path, "/nul-cl") == 0) {
            static const char resp[] =
                "HTTP/1.1 200 OK\r\nContent-Length: 4\0junk\r\n"
                "Connection: close\r\n\r\nnope";
            SSL_write(ssl, resp, (int)(sizeof(resp) - 1));
        } else if (strcmp(path, "/space-colon") == 0) {
            respond(ssl,
                    "HTTP/1.1 200 OK\r\nContent-Length : 4\r\n"
                    "Connection: close\r\n\r\n",
                    "nope", 4);
        } else if (strcmp(path, "/te-param") == 0) {
            respond(ssl,
                    "HTTP/1.1 200 OK\r\n"
                    "Transfer-Encoding: chunked; x=1\r\n"
                    "Connection: close\r\n\r\n"
                    "4\r\nnope\r\n0\r\n\r\n",
                    NULL, 0);
        } else if (strcmp(path, "/te-bare") == 0) {
            respond(ssl,
                    "HTTP/1.1 200 OK\r\n"
                    "Transfer-Encoding: chunked; x\r\n"
                    "Connection: close\r\n\r\n"
                    "4\r\nnope\r\n0\r\n\r\n",
                    NULL, 0);
        } else if (strcmp(path, "/te-param-bad") == 0) {
            respond(ssl,
                    "HTTP/1.1 200 OK\r\n"
                    "Transfer-Encoding: chunked; <garbage>\r\n"
                    "Connection: close\r\n\r\n"
                    "4\r\nnope\r\n0\r\n\r\n",
                    NULL, 0);
        } else {
            respond(ssl,
                    "HTTP/1.1 500 Server Error\r\nContent-Length: 3\r\n"
                    "Connection: close\r\n\r\n",
                    "bad", 3);
        }
        SSL_shutdown(ssl);
        SSL_free(ssl);
        close(fd);
    }
    close(listener);
    SSL_CTX_free(ctx);
    return 0;
}
"##;

    /// Start the loopback HTTPS server (path-routed, serves
    /// `count` connections) and compile+run a Grass program
    /// whose source contains PORT as a placeholder. Returns
    /// (stdout, exit code). Bounded everywhere: server port
    /// wait 10s, program run via run_capture's deadline,
    /// server reaped or killed after.
    fn compile_and_run_http(
        name: &str,
        src_template: &str,
        count: usize,
        trusted_cert: bool,
    ) -> (String, i32) {
        let dir = test_dir(name);
        std::fs::write(dir.join("ca.pem"), HTTP_TEST_CA).expect("write ca");
        let (cert, key) = if trusted_cert {
            (HTTP_TEST_CERT, HTTP_TEST_KEY)
        } else {
            (HTTP_TEST_BAD_CERT, HTTP_TEST_BAD_KEY)
        };
        std::fs::write(dir.join("server.pem"), cert).expect("write cert");
        std::fs::write(dir.join("server-key.pem"), key).expect("write key");
        std::fs::write(dir.join("server.c"), HTTP_TEST_SERVER_C).expect("write server");
        let server_bin = dir.join("server");
        let mut cc = Command::new("cc");
        cc.arg(dir.join("server.c"))
            .arg("-o")
            .arg(&server_bin)
            .arg("-lssl")
            .arg("-lcrypto");
        let (_, cc_code) = run_bounded_capture(
            cc,
            &dir.join("cc.stdout"),
            "compile http test server (needs OpenSSL headers; Termux: pkg install openssl)",
            120,
        );
        assert_eq!(cc_code, 0, "http test server must compile");
        let port_file = dir.join("port.txt");
        let port_out = std::fs::File::create(&port_file).expect("port file");
        let mut server = Command::new(&server_bin)
            .arg(dir.join("server.pem"))
            .arg(dir.join("server-key.pem"))
            .arg(count.to_string())
            .stdout(port_out)
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn http test server");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let port = loop {
            if let Ok(text) = std::fs::read_to_string(&port_file) {
                if let Ok(port) = text.trim().parse::<u16>() {
                    break port;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "http test server did not print a port"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let src = src_template.replace("PORT", &port.to_string());
        let input = write_source(&dir, "prog.grass", &src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("http program must compile");
        let mut cmd = Command::new(&out);
        cmd.env("SSL_CERT_FILE", dir.join("ca.pem"));
        cmd.env("API_KEY", "test-key");
        cmd.arg("demo");
        cmd.current_dir(&dir);
        let (stdout, _stderr, code) = run_capture(cmd, &dir, 120);
        // Reap the server; kill it if the program made fewer
        // requests than planned (a failing assert above has
        // already named the problem).
        let reap_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match server.try_wait().expect("wait http test server") {
                Some(_) => break,
                None => {
                    if std::time::Instant::now() >= reap_deadline {
                        let _ = server.kill();
                        let _ = server.wait();
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        (stdout, code)
    }

    #[test]
    fn http_get_post_redirect_chunked_and_status() {
        let (stdout, code) = compile_and_run_http(
            "http-happy",
            "fn main() {\n \
             r := http_get(\"https://127.0.0.1:PORT/ok\")\n \
             print(json_as_int(json_get(r, \"status\")))\n \
             print(json_as_string(json_get(r, \"body\")))\n \
             p := http_post_json(\"https://127.0.0.1:PORT/echo\", \"{\\\"a\\\":1}\")\n \
             print(json_as_string(json_get(p, \"body\")))\n \
             d := http_get(\"https://127.0.0.1:PORT/redirect\")\n \
             print(json_as_string(json_get(d, \"body\")))\n \
             c := http_get(\"https://127.0.0.1:PORT/chunked\")\n \
             print(json_as_string(json_get(c, \"body\")))\n \
             s := http_get(\"https://127.0.0.1:PORT/status\")\n \
             print(json_as_int(json_get(s, \"status\")))\n \
             print(json_as_string(json_get(s, \"body\")))\n \
             print(json_has(s, \"error\"))\n}\n",
            6,
            true,
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "200\n{\"hello\":\"grass\"}\nPOST|{\"a\":1}\n\
             {\"hello\":\"grass\"}\nhello grass\n404\nnope\nfalse\n"
        );
    }

    #[test]
    fn http_failures_are_error_values_not_crashes() {
        // Downgrade redirect, redirect loop, oversized body,
        // binary body, gzip body: each is {"error": ...} and
        // the program keeps running (exit 0). Relative redirect
        // and 307 POST preservation succeed.
        let (stdout, code) = compile_and_run_http(
            "http-errors",
            "fn show(r) {\n \
             if json_has(r, \"error\") { print(json_as_string(json_get(r, \"error\"))) } else { print(json_as_int(json_get(r, \"status\"))) }\n \
             return 0\n}\nfn main() {\n \
             print(show(http_get(\"https://127.0.0.1:PORT/downgrade\")))\n \
             print(show(http_get(\"https://127.0.0.1:PORT/loop\")))\n \
             print(show(http_get(\"https://127.0.0.1:PORT/big\")))\n \
             print(show(http_get(\"https://127.0.0.1:PORT/binary\")))\n \
             print(show(http_get(\"https://127.0.0.1:PORT/gzip\")))\n \
             r := http_get(\"https://127.0.0.1:PORT/rel/a\")\n \
             print(json_as_string(json_get(r, \"body\")))\n \
             p := http_post_json(\"https://127.0.0.1:PORT/post-redirect\", \"BODY\")\n \
             print(json_as_string(json_get(p, \"body\")))\n}\n",
            14,
            true,
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "redirect to plain http:// refused (https only)\n0\n\
             too many redirects (limit 5)\n0\n\
             response too large (limit 4 MiB)\n0\n\
             response body is not valid UTF-8 text\n0\n\
             unsupported content-encoding: gzip\n0\n\
             {\"hello\":\"grass\"}\nPOST|BODY\n"
        );
    }

    #[test]
    fn audit232_http_strict_parsing_and_redirects() {
        // v2.3.1 audit LOWs (3)(4)(5): uppercase scheme was
        // fetched as a relative path on the original host;
        // the 64 KiB header cap excluded the status line,
        // interim 1xx blocks, and trailers (~128 KiB
        // effective); duplicate differing Content-Length,
        // trailing junk in CL/chunk-size, substring
        // Transfer-Encoding, non-chunked TE, and lax status
        // lines were all accepted. Each reject below is an
        // {error} value; the two uppercase-scheme fetches
        // succeed against the verified host.
        let (stdout, code) = compile_and_run_http(
            "http-strict",
            "fn main() {\n \
             print(json_as_string(json_get(http_get(\"HTTPS://127.0.0.1:PORT/ok\"), \"body\")))\n \
             print(json_as_string(json_get(http_get(\"https://127.0.0.1:PORT/upper-redirect\"), \"body\")))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/scheme-redirect\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/dup-cl\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/cl-junk\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/te-junk\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/te-gzip\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/chunk-junk\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/bad-status\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/bad-status2\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/big-headers\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/interim-flood\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/big-trailers\"), \"error\"))\n}\n",
            14,
            true,
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "{\"hello\":\"grass\"}\n{\"hello\":\"grass\"}\n\
             true\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\n\
             true\ntrue\ntrue\n"
        );
    }

    #[test]
    fn http_untrusted_certificate_is_error_value() {
        // Self-signed server cert, CA bundle is the test CA:
        // verification must fail as a value, never crash and
        // never silently accept.
        let (stdout, code) = compile_and_run_http(
            "http-bad-cert",
            "fn main() {\n \
             r := http_get(\"https://127.0.0.1:PORT/ok\")\n \
             print(json_has(r, \"error\"))\n \
             print(json_has(r, \"status\"))\n}\n",
            1,
            false,
        );
        assert_eq!((stdout.as_str(), code), ("true\nfalse\n", 0));
    }

    #[test]
    fn http_plain_http_bad_url_and_refused_are_error_values() {
        let (stdout, code) = compile_and_run(
            "http-rejected",
            "fn main() {\n \
             print(http_get(\"http://example.com/\"))\n \
             print(json_has(http_get(\"ftp://x\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:1/\"), \"error\"))\n \
             print(json_has(http_get(\"https://user@127.0.0.1/\"), \"error\"))\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "{\"error\":\"plain http:// is not supported (https only)\"}\n\
             true\ntrue\ntrue\n"
        );
    }

    #[test]
    fn http_result_aliasing_and_child_survive_parent() {
        // RC exactness: alias keeps the tree, the retained
        // body child outlives the parent binding.
        let (stdout, code) = compile_and_run_http(
            "http-rc",
            "fn main() {\n \
             r := http_get(\"https://127.0.0.1:PORT/ok\")\n \
             b := r\n \
             body := json_get(r, \"body\")\n \
             r = http_get(\"http://example.com/\")\n \
             print(json_as_int(json_get(b, \"status\")))\n \
             print(json_as_string(body))\n \
             print(json_has(r, \"error\"))\n}\n",
            1,
            true,
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "200\n{\"hello\":\"grass\"}\ntrue\n");
    }

    #[test]
    fn http_repeated_fetch_does_not_leak() {
        // 1000 fetches of a 64 KiB body, each result dropped
        // by reassignment: a leaked body per fetch would grow
        // RSS by ~64 MB. The body string is owned by the JSON
        // tree (not interned), so dropping the tree frees it.
        // Cap 32768 KB (allowance 16384 KB in RSS mode): the
        // RSS baseline is sampled at exec, before OpenSSL is
        // touched, so one-time TLS init + CA store + allocator
        // arenas count as "growth" — a bounded plateau, not a
        // leak. Measured: phone (bionic) growth 9620 KB at
        // v2.3.0 (gate red against the old 8192 KB allowance,
        // BUILD-REPORT §47); Linux ctx probe flat from fetch
        // 100 to 1000 (8312 -> 8316 KB) and exactly flat to
        // 5000 with the shared context. The 16 MB allowance
        // covers the plateau with margin and is still 4x
        // under the 64 MB leak signal. Enforcement is RSS
        // on every platform (forced, not probed): VA mode's
        // detection floor on Linux is 20-24 MB cumulative
        // (v2.3.1 audit injection), so a ~20 KiB/fetch leak
        // passed there while RSS caught it.
        let dir = test_dir("http-leak-fixture");
        std::fs::write(dir.join("ca.pem"), HTTP_TEST_CA).expect("write ca");
        std::fs::write(dir.join("server.pem"), HTTP_TEST_CERT).expect("write cert");
        std::fs::write(dir.join("server-key.pem"), HTTP_TEST_KEY).expect("write key");
        std::fs::write(dir.join("server.c"), HTTP_TEST_SERVER_C).expect("write server");
        let server_bin = dir.join("server");
        let mut cc = Command::new("cc");
        cc.arg(dir.join("server.c"))
            .arg("-o")
            .arg(&server_bin)
            .arg("-lssl")
            .arg("-lcrypto");
        let (_, cc_code) = run_bounded_capture(
            cc,
            &dir.join("cc.stdout"),
            "compile http leak test server",
            120,
        );
        assert_eq!(cc_code, 0);
        let port_file = dir.join("port.txt");
        let port_out = std::fs::File::create(&port_file).expect("port file");
        let mut server = Command::new(&server_bin)
            .arg(dir.join("server.pem"))
            .arg(dir.join("server-key.pem"))
            // Headroom over the 1000 counted fetches: the
            // program retries a transient transport error
            // (below), and each retry is another connection.
            // The server is killed once the program exits,
            // so unused headroom costs nothing.
            .arg("2000")
            .stdout(port_out)
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn http leak server");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let port = loop {
            if let Ok(text) = std::fs::read_to_string(&port_file) {
                if let Ok(port) = text.trim().parse::<u16>() {
                    break port;
                }
            }
            assert!(std::time::Instant::now() < deadline, "leak server port");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        // SSL_CERT_FILE goes to the child only (see
        // compile_and_run_capped_env): process-global env
        // raced the parallel HTTP tests.
        // The fetch retries a transport error object a
        // bounded number of times (v3.27 phone RED: empty
        // stdout, exit 1 — one of 1000 rapid loopback TLS
        // connections failed transiently under load and
        // json_as_int on the error object fataled; that is
        // a transport flake, not the leak this gate
        // measures). Retrying does not weaken the gate:
        // exactly 1000 successful 64 KiB bodies are still
        // fetched and dropped by reassignment, every
        // dropped error tree is freed the same way, and a
        // persistent failure still fatals after 20 tries.
        let src = format!(
            "fn fetch(url) {{\n \
             r := http_get(url)\n t := 0\n \
             while json_has(r, \"error\") && t < 20 {{\n \
             w := sleep_ms(50)\n r = http_get(url)\n t = t + 1\n }}\n \
             return r\n }}\n \
             fn main() {{\n \
             i := 0\n s := 0\n \
             r := fetch(\"https://127.0.0.1:{port}/pad\")\n \
             while i < 999 {{\n \
             s = s + json_as_int(json_get(r, \"status\"))\n \
             r = fetch(\"https://127.0.0.1:{port}/pad\")\n \
             i = i + 1\n }}\n \
             print(s + json_as_int(json_get(r, \"status\")))\n}}\n"
        );
        let ca = dir.join("ca.pem");
        let (stdout, code) = compile_and_run_capped_env(
            "http-leak",
            &src,
            32768,
            Some(CapMode::Rss),
            &[("SSL_CERT_FILE", &ca)],
        );
        // The program has exited, so no more requests are
        // coming; the server still holds unused retry
        // headroom. Kill it instead of waiting out its
        // remaining count.
        if server.try_wait().expect("wait leak server").is_none() {
            let _ = server.kill();
            let _ = server.wait();
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((stdout.as_str(), code), ("200000\n", 0));
    }

    #[test]
    fn http_type_mixing_is_compile_error() {
        for (name, src, needle) in [
            (
                "http-mix-url",
                "fn main() { print(http_get(42)) }\n",
                "http_get(...) needs a string",
            ),
            (
                "http-mix-body",
                "fn main() { print(http_post_json(\"https://x\", 42)) }\n",
                "http_post_json(...) needs a string",
            ),
            (
                "http-mix-add",
                "fn main() { r := http_get(\"https://x\") print(r + 1) }\n",
                "needs two integers or two floats (found a JSON value",
            ),
            (
                "http-mix-len",
                "fn main() { r := http_get(\"https://x\") print(len(r)) }\n",
                "len(...) does not measure a JSON value",
            ),
            (
                "http-mix-arg",
                "fn f(u) => http_get(u)\nfn main() { print(f(1)) }\n",
                "expects a string",
            ),
        ] {
            let diags = compile_error(name, src);
            assert!(
                diags.iter().any(|d| d.message.contains(needle)),
                "{name}: {diags:?}"
            );
        }
    }

    // ---- usable pack (v2.4): tests written first, proven
    // failing at 6d8a5ad (v2.3.2 + README rewrite) ----

    #[test]
    fn usable_args_env_and_string_builtins() {
        let dir = test_dir("usable-args-env");
        let src = "fn main() {\n \
             print(args())\n print(len(args()))\n \
             print(env(\"GRASS_TEST_KEY\"))\n \
             print(len(env(\"GRASS_TEST_MISSING_XYZ\")))\n \
             print(concat(\"Bearer \", env(\"GRASS_TEST_KEY\")))\n \
             print(contains(\"hello grass\", \"grass\"))\n \
             print(contains(\"hello\", \"z\"))\n \
             print(contains(\"hello\", \"\"))\n \
             print(starts_with(\"hello\", \"he\"))\n \
             print(starts_with(\"hello\", \"lo\"))\n \
             print(trim(\"  hi there \\t\\n\"))\n \
             a := args()\n a[0] = \"changed\"\n print(args())\n}\n";
        let input = write_source(&dir, "prog.grass", src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("usable program must compile");
        let mut cmd = Command::new(&out);
        cmd.args(["one", "two words"])
            .env("GRASS_TEST_KEY", "s3cret")
            .env_remove("GRASS_TEST_MISSING_XYZ");
        let (stdout, _stderr, code) = run_capture(cmd, &dir, 120);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "[one, two words]\n2\ns3cret\n0\nBearer s3cret\ntrue\nfalse\ntrue\ntrue\nfalse\nhi there\n[one, two words]\n"
        );
    }

    #[test]
    fn usable_file_roundtrip_errors_and_caps() {
        let dir = test_dir("usable-file");
        // 4 MiB + 1 byte: over the read cap.
        std::fs::write(dir.join("big.txt"), vec![b'a'; 4 * 1024 * 1024 + 1])
            .expect("write big file");
        std::fs::write(dir.join("bin.txt"), [0xff, 0xfe, b'x']).expect("write bin");
        let src = "fn show(r) => if json_has(r, \"error\") { json_as_string(json_get(r, \"error\")) } else { if json_as_bool(json_get(r, \"ok\")) { \"true\" } else { \"false\" } }\n\
             fn main() {\n \
             print(show(write_file(\"state.txt\", \"hello\")))\n \
             r := read_file(\"state.txt\")\n \
             print(json_as_string(json_get(r, \"content\")))\n \
             print(show(write_file(\"state.txt\", \"v2\")))\n \
             print(json_as_string(json_get(read_file(\"state.txt\"), \"content\")))\n \
             print(show(read_file(\"missing.txt\")))\n \
             print(show(read_file(\"big.txt\")))\n \
             print(show(read_file(\"bin.txt\")))\n \
             print(show(write_file(\"no/such/dir/state.txt\", \"x\")))\n \
             print(show(read_file(\"\")))\n}\n";
        let input = write_source(&dir, "prog.grass", src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("file program must compile");
        let mut cmd = Command::new(&out);
        cmd.current_dir(&dir);
        let (stdout, _stderr, code) = run_capture(cmd, &dir, 120);
        // Atomic write leaves no temp file behind.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("grass-tmp"))
            .collect();
        let state = std::fs::read_to_string(dir.join("state.txt")).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0);
        assert_eq!(state, "v2");
        assert!(leftovers.is_empty(), "temp leftovers: {leftovers:?}");
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines[0], "true");
        assert_eq!(lines[1], "hello");
        assert_eq!(lines[2], "true");
        assert_eq!(lines[3], "v2");
        assert!(lines[4].contains("read_file failed"), "{stdout}");
        assert!(lines[5].contains("too large (limit 4 MiB)"), "{stdout}");
        assert!(lines[6].contains("not valid UTF-8"), "{stdout}");
        assert!(lines[7].contains("write_file failed"), "{stdout}");
        assert!(lines[8].contains("read_file failed"), "{stdout}");
    }

    #[test]
    fn usable_sleep_and_to_int() {
        let (stdout, code) = compile_and_run(
            "usable-sleep-toint",
            "fn show(r) => if json_has(r, \"error\") { \"error\" } else { json_stringify(json_get(r, \"value\")) }\n\
             fn main() {\n \
             print(sleep_ms(0))\n print(sleep_ms(-5))\n print(sleep_ms(30))\n \
             print(show(to_int(\"42\")))\n print(show(to_int(\" -7 \")))\n \
             print(show(to_int(\"+8\")))\n print(show(to_int(\"-9223372036854775808\")))\n \
             print(show(to_int(\"9223372036854775808\")))\n print(show(to_int(\"4.5\")))\n \
             print(show(to_int(\"\")))\n print(show(to_int(\"12x\")))\n print(show(to_int(\"--1\")))\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "0\n0\n30\n42\n-7\n8\n-9223372036854775808\nerror\nerror\nerror\nerror\nerror\n"
        );
    }

    // ---- usability pack (v3.2): exit_code / eprint /
    // now_ms / to_string / split / join / list_dir, from
    // the monitor.grass friction audit ----

    #[test]
    fn usability_string_and_time_builtins() {
        let (stdout, code) = compile_and_run(
            "usability-strings",
            "fn main() {\n \
             print(split(\"a,,b,c\", \",\"))\n \
             print(split(\"\", \",\"))\n \
             print(split(\"abc\", \"x\"))\n \
             print(join([\"x\", \"y\", \"z\"], \"-\"))\n \
             print(join(split(\"a=b=c\", \"=\"), \"/\"))\n \
             print(len(join([], \",\")))\n \
             print(to_string(0))\n print(to_string(-42))\n \
             print(to_string(9223372036854775807))\n \
             print(now_ms() > 1700000000000)\n \
             print(now_ms() >= now_ms())\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "[a, , b, c]\n[]\n[abc]\nx-y-z\na/b/c\n0\n0\n-42\n9223372036854775807\ntrue\ntrue\n"
        );
    }

    #[test]
    fn usability_exit_code_and_eprint() {
        // exit_code is the explicit exit: code clamped,
        // stdout flushed, nothing after it runs. eprint
        // goes to stderr and returns the byte length.
        let (stdout, stderr, code) = compile_and_run_capture(
            "usability-exit",
            "fn fail(msg) {\n written := eprint(msg)\n \
             print(written)\n return exit_code(300)\n}\n\
             fn main() {\n print(\"before\")\n \
             done := fail(\"boom\")\n print(done)\n}\n",
        );
        assert_eq!(code, 255);
        assert_eq!(stdout, "before\n4\n");
        assert_eq!(stderr, "boom\n");
        let (stdout, stderr, code) = compile_and_run_capture(
            "usability-exit-neg",
            "fn main() { done := exit_code(-3) print(done) }\n",
        );
        assert_eq!((stdout.as_str(), stderr.as_str(), code), ("", "", 0));
        // Empty split separator: clean exit, named limit.
        let (stdout, stderr, code) = compile_and_run_capture(
            "usability-split-empty-sep",
            "fn main() { print(split(\"abc\", \"\")) }\n",
        );
        assert_eq!(code, 1);
        assert_eq!(stdout, "");
        assert_eq!(stderr, "grass: split separator must not be empty\n");
    }

    #[test]
    fn audit331_fatal_messages_go_to_stderr() {
        // v3.3.1: every fatal runtime message is stderr, stdout
        // stays program output only. Fail-at-base: all of these
        // printed to stdout at c7027ef.
        for (name, src, want_err) in [
            ("fatal-index", "fn main() { print(\"before\") a := [1] print(a[9]) }\n",
             "grass: index 9 out of bounds (array length 1)\n"),
            ("fatal-key", "fn main() { m := {\"a\": 1} print(m[\"z\"]) }\n",
             "grass: key not found: \"z\"\n"),
            ("fatal-json", "fn main() { print(json_parse(\"1e999\")) }\n",
             "grass: json parse error at byte 0: float out of range (Grass floats are finite 64-bit f64, up to about 1.7976931348623157e308)\n"),
            ("fatal-join", "fn main() { s := \"x\" i := 0 while i < 24 { s = concat(s, s) i = i + 1 } print(join([s, s], \",\")) }\n",
             "grass: join result too large (limit 16 MiB)\n"),
        ] {
            let (stdout, stderr, code) = compile_and_run_capture(name, src);
            assert_eq!(code, 1, "{name}");
            assert_eq!(stderr, want_err, "{name}");
            assert!(
                stdout.is_empty() || stdout == "before\n",
                "{name} stdout polluted: {stdout:?}"
            );
        }
    }

    #[test]
    fn usability_list_dir_sorted_and_errors() {
        let dir = test_dir("usability-listdir");
        let sub = dir.join("entries");
        std::fs::create_dir_all(&sub).expect("mkdir entries");
        for name in ["b.txt", "a.txt", "c"] {
            std::fs::write(sub.join(name), "x").expect("write entry");
        }
        let src = format!(
            "fn main() {{\n \
             d := list_dir(\"{}\")\n \
             print(json_len(json_get(d, \"entries\")))\n \
             print(json_as_string(json_at(json_get(d, \"entries\"), 0)))\n \
             print(json_as_string(json_at(json_get(d, \"entries\"), 2)))\n \
             print(list_dir(\"/nonexistent-dir-xyz\"))\n \
             print(list_dir(\"\"))\n}}\n",
            sub.display()
        );
        let input = write_source(&dir, "prog.grass", &src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let (stdout, code) = run_binary(&out);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "3\na.txt\nc\n{\"error\":\"list_dir failed: No such file or directory\"}\n{\"error\":\"list_dir failed: empty path\"}\n"
        );
    }

    #[test]
    fn audit340_merged_pipe_ordering() {
        // v3.4 audit LOW: print flushes, fatal paths flush
        // stdout before stderr, so a merged 2>&1 pipe keeps
        // "before" ahead of the fatal. Fail-at-base: at
        // 1b88766 the fatal came first (stdout fully buffered
        // into the pipe). The pipeline makes stdout a pipe,
        // not a file; exit codes are asserted separately in
        // audit331_fatal_messages_go_to_stderr.
        for (name, src, want) in [
            (
                "ord-index",
                "fn main() { print(\"before\") a := [1] print(a[9]) }\n",
                "before\ngrass: index 9 out of bounds (array length 1)\n",
            ),
            (
                "ord-split",
                "fn main() { print(\"before\") print(split(\"abc\", \"\")) }\n",
                "before\ngrass: split separator must not be empty\n",
            ),
            (
                "ord-json",
                "fn main() { print(\"before\") print(json_parse(\"1e999\")) }\n",
                "before\ngrass: json parse error at byte 0: float out of range (Grass floats are finite 64-bit f64, up to about 1.7976931348623157e308)\n",
            ),
            (
                "ord-key",
                "fn main() { print(\"before\") m := {\"a\": 1} print(m[\"z\"]) }\n",
                "before\ngrass: key not found: \"z\"\n",
            ),
            (
                "ord-eprint",
                "fn main() { print(\"one\") n := eprint(\"two\") print(\"three\") print(n) }\n",
                "one\ntwo\nthree\n3\n",
            ),
        ] {
            let dir = test_dir(name);
            let input = write_source(&dir, "prog.grass", src);
            let out = dir.join("prog");
            compile_file(&input, &out, false).expect("program must compile");
            let mut cmd = Command::new("sh");
            cmd.arg("-c").arg(format!("{} 2>&1 | cat", out.display()));
            let (merged, _stderr, _code) = run_capture(cmd, &dir, 120);
            let _ = std::fs::remove_dir_all(&dir);
            assert_eq!(merged, want, "{name}");
        }
    }

    #[test]
    fn string_path_builtins_run() {
        // v3.4 substring/replace/path_join: byte indices
        // clamped, end exclusive; replace non-overlapping;
        // path_join single-slash/absolute/empty rules.
        let (stdout, code) = compile_and_run(
            "string-path",
            "fn main() {\n \
             print(substring(\"hello world\", 6, 11))\n \
             print(substring(\"hello\", -5, 99))\n \
             print(len(substring(\"hello\", 4, 2)))\n \
             print(len(substring(\"hello\", 5, 5)))\n \
             print(substring(\"caféx\", 3, 5))\n \
             print(len(substring(\"caféx\", 4, 4)))\n \
             print(replace(\"aaa\", \"aa\", \"b\"))\n \
             print(replace(\"aaaa\", \"aa\", \"b\"))\n \
             print(replace(\"a,b,c\", \",\", \" + \"))\n \
             print(replace(\"keep\", \"x\", \"y\"))\n \
             print(replace(\"abc\", \"abc\", \"\"))\n \
             print(path_join(\"a/b/\", \"c.txt\"))\n \
             print(path_join(\"a//\", \"b\"))\n \
             print(path_join(\"/etc\", \"/var\"))\n \
             print(path_join(\"\", \"x\"))\n \
             print(path_join(\"x\", \"\"))\n \
             print(path_join(\"/\", \"x\"))\n \
             print(path_join(\"a\", \"b/c\"))\n \
             print([substring(\"abcdef\", 1, 4), replace(\"x-x\", \"-\", \"_\")])\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "world\nhello\n0\n0\né\n0\nba\nbb\na + b + c\nkeep\n\na/b/c.txt\na/b\n/var\nx\nx\n/x\na/b/c\n[bcd, x_x]\n"
        );
    }

    #[test]
    fn string_path_fatals_and_replace_cap() {
        // UTF-8 split at either boundary and empty replace
        // search: clean fatal, stderr exact, exit 1, earlier
        // stdout kept. Replace cap: exactly 16 MiB is ok,
        // over is the concat-rule fatal.
        for (name, src, want_out, want_err) in [
            (
                "sub-utf8-end",
                "fn main() { print(\"before\") print(substring(\"caféx\", 0, 4)) }\n",
                "before\n",
                "grass: substring would split a UTF-8 character\n",
            ),
            (
                "sub-utf8-start",
                "fn main() { print(substring(\"caféx\", 4, 6)) }\n",
                "",
                "grass: substring would split a UTF-8 character\n",
            ),
            (
                "replace-empty",
                "fn main() { print(\"before\") print(replace(\"abc\", \"\", \"x\")) }\n",
                "before\n",
                "grass: replace search string must not be empty\n",
            ),
            (
                "replace-cap",
                "fn main() { s := \"x\" i := 0 while i < 23 { s = concat(s, s) i = i + 1 } print(len(replace(s, \"x\", \"xxxx\"))) }\n",
                "",
                "grass: replace result too large (limit 16 MiB)\n",
            ),
        ] {
            let (stdout, stderr, code) = compile_and_run_capture(name, src);
            assert_eq!(code, 1, "{name}");
            assert_eq!(stdout, want_out, "{name}");
            assert_eq!(stderr, want_err, "{name}");
        }
        // Exactly at the cap: 4 MiB of x, each becomes xxxx.
        let (stdout, code) = compile_and_run(
            "replace-cap-exact",
            "fn main() { s := \"x\" i := 0 while i < 22 { s = concat(s, s) i = i + 1 } print(len(replace(s, \"x\", \"xxxx\"))) }\n",
        );
        assert_eq!((stdout.as_str(), code), ("16777216\n", 0));
    }

    #[test]
    fn audit350_cap_early_returns() {
        // v3.4.0 audit LOW F1: the 16 MiB string-result cap
        // was bypassed on early-return branches — a
        // 16,777,217-byte literal (generated here, not a
        // fixture) came back rc0 through replace no-match
        // and path_join empty/absolute branches. Sibling
        // audit: trim/substring/split could likewise return
        // an over-cap result/piece unchanged; concat/join
        // already checked their total. Every branch that
        // produces an over-cap string is now the same clean
        // fatal (stderr, exit 1); exactly at the cap is rc0.
        let over = "a".repeat(16 * 1024 * 1024 + 1);
        for (name, expr, want_err) in [
            (
                "cap350-replace-nomatch",
                "len(replace(s, \"b\", \"c\"))",
                "grass: replace result too large (limit 16 MiB)\n",
            ),
            (
                "cap350-path-empty-a",
                "len(path_join(\"\", s))",
                "grass: path_join result too large (limit 16 MiB)\n",
            ),
            (
                "cap350-path-empty-b",
                "len(path_join(s, \"\"))",
                "grass: path_join result too large (limit 16 MiB)\n",
            ),
            (
                "cap350-trim",
                "len(trim(s))",
                "grass: trim result too large (limit 16 MiB)\n",
            ),
            (
                "cap350-substring",
                "len(substring(s, 0, 16777217))",
                "grass: substring result too large (limit 16 MiB)\n",
            ),
            (
                "cap350-split",
                "len(split(s, \",\")[0])",
                "grass: split result too large (limit 16 MiB)\n",
            ),
            (
                "cap350-concat",
                "len(concat(s, \"\"))",
                "grass: concat result too large (limit 16 MiB)\n",
            ),
            (
                "cap350-join",
                "len(join([s], \"\"))",
                "grass: join result too large (limit 16 MiB)\n",
            ),
        ] {
            let src = format!("fn main() {{ s := \"{over}\" print(\"before\") print({expr}) }}\n");
            let (stdout, stderr, code) = compile_and_run_capture(name, &src);
            assert_eq!(code, 1, "{name}");
            assert_eq!(stdout, "before\n", "{name}");
            assert_eq!(stderr, want_err, "{name}");
        }
        // Absolute-second branch: b itself is over the cap.
        let src = format!(
            "fn main() {{ s := \"/{}\" print(len(path_join(\"x\", s))) }}\n",
            "a".repeat(16 * 1024 * 1024)
        );
        let (stdout, stderr, code) = compile_and_run_capture("cap350-path-absolute", &src);
        assert_eq!(code, 1);
        assert_eq!(stdout, "");
        assert_eq!(stderr, "grass: path_join result too large (limit 16 MiB)\n");
        // Exactly at the cap still succeeds on every branch.
        let exact = "a".repeat(16 * 1024 * 1024);
        let src = format!(
            "fn main() {{ s := \"{exact}\" \
             print(len(replace(s, \"b\", \"c\"))) \
             print(len(path_join(\"\", s))) \
             print(len(path_join(s, \"\"))) \
             print(len(trim(s))) \
             print(len(substring(s, 0, 16777216))) \
             print(len(split(s, \",\")[0])) }}\n"
        );
        let (stdout, code) = compile_and_run("cap350-exact", &src);
        assert_eq!(code, 0);
        assert_eq!(stdout, "16777216\n".repeat(6));
        // Absolute second exactly at the cap.
        let src = format!(
            "fn main() {{ s := \"/{}\" print(len(path_join(\"x\", s))) }}\n",
            "a".repeat(16 * 1024 * 1024 - 1)
        );
        let (stdout, code) = compile_and_run("cap350-path-abs-exact", &src);
        assert_eq!((stdout.as_str(), code), ("16777216\n", 0));
    }

    #[test]
    fn path_file_builtins_host() {
        // v3.4 file_exists/mkdir/remove_file against a real
        // temp dir: idempotent mkdir, file conflict, dir
        // removal refused and untouched, missing is error.
        let dir = test_dir("path-file-host");
        std::fs::write(dir.join("a.txt"), "x").expect("write a.txt");
        let src = format!(
            "fn main() {{\n \
             d := \"{}\"\n \
             print(file_exists(path_join(d, \"a.txt\")))\n \
             print(file_exists(d))\n \
             print(file_exists(path_join(d, \"missing\")))\n \
             print(file_exists(\"\"))\n \
             print(mkdir(path_join(d, \"sub\")))\n \
             print(mkdir(path_join(d, \"sub\")))\n \
             print(mkdir(path_join(d, \"a.txt\")))\n \
             print(mkdir(\"\"))\n \
             print(mkdir(path_join(d, \"no/child\")))\n \
             print(file_exists(path_join(d, \"sub\")))\n \
             print(remove_file(path_join(d, \"a.txt\")))\n \
             print(file_exists(path_join(d, \"a.txt\")))\n \
             print(remove_file(path_join(d, \"a.txt\")))\n \
             print(remove_file(path_join(d, \"sub\")))\n \
             print(file_exists(path_join(d, \"sub\")))\n \
             print(remove_file(\"\"))\n}}\n",
            dir.display()
        );
        let input = write_source(&dir, "prog.grass", &src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let (stdout, code) = run_binary(&out);
        let sub_is_dir = dir.join("sub").is_dir();
        let a_gone = !dir.join("a.txt").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0);
        assert!(sub_is_dir && a_gone);
        assert_eq!(
            stdout,
            "true\ntrue\nfalse\nfalse\n\
             {\"ok\":true}\n{\"ok\":true}\n\
             {\"error\":\"mkdir failed: File exists\"}\n\
             {\"error\":\"mkdir failed: empty path\"}\n\
             {\"error\":\"mkdir failed: No such file or directory\"}\n\
             true\n{\"ok\":true}\nfalse\n\
             {\"error\":\"remove_file failed: No such file or directory\"}\n\
             {\"error\":\"remove_file failed: is a directory\"}\n\
             true\n{\"error\":\"remove_file failed: empty path\"}\n"
        );
    }

    #[test]
    fn append_file_host() {
        // v3.5 append_file against a real temp dir: creates
        // 0600, appends, preserves existing perms, refuses
        // symlink (target untouched) / dir / FIFO, empty
        // path and missing parent are error values, error
        // text never echoes path or content.
        use std::os::unix::fs::PermissionsExt;
        let dir = test_dir("append-file-host");
        std::fs::write(dir.join("keep.txt"), "old\n").unwrap();
        std::fs::set_permissions(dir.join("keep.txt"), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        std::fs::write(dir.join("target.txt"), "secret\n").unwrap();
        std::os::unix::fs::symlink("target.txt", dir.join("link.txt")).unwrap();
        std::fs::create_dir(dir.join("adir")).unwrap();
        assert!(Command::new("mkfifo")
            .arg(dir.join("pipe"))
            .status()
            .unwrap()
            .success());
        let src = "fn main() {\n \
             print(append_file(\"log.txt\", \"one\\n\"))\n \
             print(append_file(\"log.txt\", \"two\\n\"))\n \
             print(append_file(\"keep.txt\", \"new\\n\"))\n \
             print(append_file(\"empty.txt\", \"\"))\n \
             print(append_file(\"link.txt\", \"evil\\n\"))\n \
             print(append_file(\"adir\", \"x\"))\n \
             print(append_file(\"pipe\", \"x\"))\n \
             print(append_file(\"\", \"x\"))\n \
             print(append_file(\"no/such/log.txt\", \"x\"))\n}\n";
        let input = write_source(&dir, "prog.grass", src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let mut cmd = Command::new(&out);
        cmd.current_dir(&dir);
        let (stdout, _stderr, code) = run_capture(cmd, &dir, 15);
        let log = std::fs::read_to_string(dir.join("log.txt")).unwrap_or_default();
        let log_mode = std::fs::metadata(dir.join("log.txt"))
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0);
        let keep = std::fs::read_to_string(dir.join("keep.txt")).unwrap_or_default();
        let keep_mode = std::fs::metadata(dir.join("keep.txt"))
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0);
        let empty_mode = std::fs::metadata(dir.join("empty.txt"))
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0);
        let target = std::fs::read_to_string(dir.join("target.txt")).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0, "stdout: {stdout}");
        assert_eq!(log, "one\ntwo\n");
        assert_eq!(log_mode, 0o600, "new log must be 0600");
        assert_eq!(keep, "old\nnew\n");
        assert_eq!(keep_mode, 0o644, "existing perms preserved");
        assert_eq!(empty_mode, 0o600, "empty append creates 0600");
        assert_eq!(target, "secret\n", "symlink target untouched");
        assert_eq!(
            stdout,
            "{\"ok\":true}\n{\"ok\":true}\n{\"ok\":true}\n\
             {\"ok\":true}\n\
             {\"error\":\"append_file failed: symlink refused\"}\n\
             {\"error\":\"append_file failed: not a regular file\"}\n\
             {\"error\":\"append_file failed: not a regular file\"}\n\
             {\"error\":\"append_file failed: empty path\"}\n\
             {\"error\":\"append_file failed: No such file or directory\"}\n"
        );
        // Over-cap content: error value, nothing created.
        let dir = test_dir("append-file-cap");
        let src = format!(
            "fn main() {{ print(append_file(\"big.log\", \"{}\")) }}\n",
            "a".repeat(16 * 1024 * 1024 + 1)
        );
        let input = write_source(&dir, "prog.grass", &src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let mut cmd = Command::new(&out);
        cmd.current_dir(&dir);
        let (stdout, _stderr, code) = run_capture(cmd, &dir, 15);
        let created = dir.join("big.log").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0);
        assert!(!created, "over-cap append must not create");
        assert_eq!(stdout, "{\"error\":\"content too large (limit 16 MiB)\"}\n");
    }

    #[test]
    fn read_stdin_host() {
        // v3.5 read_stdin: all of stdin to EOF as a JSON
        // ok/content or error value; 4 MiB cap is an error,
        // not a truncation; invalid UTF-8 / NUL are errors;
        // a second call after EOF reads "".
        use std::io::Write;
        let dir = test_dir("read-stdin-host");
        let src = "fn main() {\n \
             r := read_stdin()\n \
             if json_has(r, \"error\") {\n \
             print(json_as_string(json_get(r, \"error\")))\n \
             } else {\n \
             c := json_as_string(json_get(r, \"content\"))\n \
             print(len(c))\n print(c)\n }\n \
             print(len(json_as_string(json_get(read_stdin(), \"content\"))))\n}\n";
        let input = write_source(&dir, "prog.grass", src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let run_with = |data: &[u8]| -> (String, i32) {
            let mut child = Command::new(&out)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn read_stdin program");
            child
                .stdin
                .take()
                .expect("stdin pipe")
                .write_all(data)
                .expect("write stdin");
            let output = child.wait_with_output().expect("wait");
            (
                String::from_utf8_lossy(&output.stdout).into_owned(),
                output.status.code().unwrap_or(-1),
            )
        };
        // Normal text (byte length: café is 5 bytes) + EOF "".
        let (stdout, code) = run_with("café\nline2\n".as_bytes());
        assert_eq!(code, 0);
        assert_eq!(stdout, "12\ncafé\nline2\n\n0\n");
        // Empty stdin is ok with empty content.
        let (stdout, code) = run_with(b"");
        assert_eq!((stdout.as_str(), code), ("0\n\n0\n", 0));
        // Invalid UTF-8 and NUL are error values; the second
        // call in the program then reads EOF "" (len 0 line
        // still printed after the error line).
        for data in [&[0xff, b'x'][..], b"a\0b"] {
            let (stdout, code) = run_with(data);
            assert_eq!(code, 0);
            assert_eq!(
                stdout,
                "read_stdin failed: input is not valid UTF-8 text\n0\n"
            );
        }
        // Exactly 4 MiB is ok; 4 MiB + 1 is an error value.
        let (stdout, code) = run_with(&vec![b'a'; 4 * 1024 * 1024]);
        assert_eq!(code, 0);
        assert!(
            stdout.starts_with("4194304\n"),
            "exact cap: {}",
            &stdout[..stdout.len().min(32)]
        );
        let (stdout, code) = run_with(&vec![b'a'; 4 * 1024 * 1024 + 1]);
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "read_stdin failed: input too large (limit 4 MiB)\n0\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_ms_run() {
        // v3.5 format_ms: ISO-8601 UTC, proleptic Gregorian,
        // year 0000..=9999; outside is a clean fatal naming
        // format_ms. Boundary values checked against known
        // epoch conversions.
        let (stdout, code) = compile_and_run(
            "format-ms",
            "fn main() {\n \
             print(format_ms(0))\n \
             print(format_ms(1700000000123))\n \
             print(format_ms(-1))\n \
             print(format_ms(-86400000))\n \
             print(format_ms(951825600000))\n \
             print(format_ms(-62167219200000))\n \
             print(format_ms(253402300799999))\n \
             print(len(format_ms(now_ms())))\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "1970-01-01T00:00:00.000Z\n\
             2023-11-14T22:13:20.123Z\n\
             1969-12-31T23:59:59.999Z\n\
             1969-12-31T00:00:00.000Z\n\
             2000-02-29T12:00:00.000Z\n\
             0000-01-01T00:00:00.000Z\n\
             9999-12-31T23:59:59.999Z\n24\n"
        );
        for (name, src) in [
            (
                "format-ms-over",
                "fn main() { print(\"before\") print(format_ms(253402300800000)) }\n",
            ),
            (
                "format-ms-under",
                "fn main() { print(format_ms(-62167219200001)) }\n",
            ),
            (
                "format-ms-max",
                "fn main() { print(format_ms(9223372036854775807)) }\n",
            ),
            (
                "format-ms-min",
                "fn main() { print(format_ms(-9223372036854775807 - 1)) }\n",
            ),
        ] {
            let (stdout, stderr, code) = compile_and_run_capture(name, src);
            assert_eq!(code, 1, "{name}");
            assert_eq!(
                stderr, "grass: format_ms out of range (year 0000-9999)\n",
                "{name}"
            );
            assert!(
                stdout.is_empty() || stdout == "before\n",
                "{name} stdout: {stdout:?}"
            );
        }
    }

    #[test]
    fn error_ergonomics_run() {
        // CP1 (v3.6): is_error / error_message / with_context /
        // expect_ok over the existing {"error": "msg"} values.
        // An error value is an object whose "error" entry is a
        // string; anything else (non-object, missing key,
        // non-string error entry) is not an error and passes
        // through with_context/expect_ok unchanged.
        let (stdout, code) = compile_and_run(
            "error-ergonomics",
            r#"fn load() => with_context(to_int("nope"), "parse count")
fn main() {
    e := json_parse("{\"error\":\"boom\"}")
    ok := json_parse("{\"ok\":true,\"value\":7}")
    print(is_error(e))
    print(is_error(ok))
    print(error_message(e))
    print(len(error_message(ok)))
    print(with_context(e, "loading config"))
    print(with_context(with_context(e, "inner"), "outer"))
    print(with_context(e, ""))
    print(with_context(ok, "loading"))
    print(expect_ok(ok, "loading"))
    print(e)
    print(is_error(json_parse("{\"error\":1}")))
    print(is_error(json_parse("{\"error\":null}")))
    print(is_error(json_parse("{\"error\":true}")))
    print(is_error(json_parse("{\"error\":[]}")))
    print(is_error(json_parse("{\"error\":{}}")))
    print(len(error_message(json_parse("{\"error\":1}"))))
    print(with_context(json_parse("{\"error\":1}"), "ctx"))
    print(expect_ok(json_parse("{\"error\":1}"), "ctx"))
    print(is_error(json_parse("[{\"error\":\"x\"}]")))
    print(is_error(json_parse("\"error\"")))
    print(is_error(json_parse("42")))
    print(is_error(json_parse("null")))
    print(is_error(json_parse("true")))
    print(is_error(json_parse("{\"error\":\"\",\"extra\":1}")))
    print(with_context(json_parse("{\"error\":\"\",\"extra\":1}"), "ctx"))
    print(with_context(json_parse("{\"error\":\"boom\",\"extra\":1}"), "ctx"))
    print(load())
    a := json_parse("{\"ok\":true}")
    b := with_context(a, "ctx")
    a = json_parse("{\"ok\":false}")
    print(b)
    c := expect_ok(b, "ctx")
    b = json_parse("{\"error\":\"later\"}")
    print(c)
    print(with_context(json_parse("{\"error\":\"temp\"}"), "ctx"))
    print(expect_ok(json_parse("[1,2]"), "ctx"))
    print(is_error([e, ok][0]))
}
"#,
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "true\nfalse\nboom\n0\n\
             {\"error\":\"loading config: boom\"}\n\
             {\"error\":\"outer: inner: boom\"}\n\
             {\"error\":\"boom\"}\n\
             {\"ok\":true,\"value\":7}\n\
             {\"ok\":true,\"value\":7}\n\
             {\"error\":\"boom\"}\n\
             false\nfalse\nfalse\nfalse\nfalse\n0\n\
             {\"error\":1}\n{\"error\":1}\n\
             false\nfalse\nfalse\nfalse\nfalse\n\
             true\n{\"error\":\"ctx: \"}\n\
             {\"error\":\"ctx: boom\"}\n\
             {\"error\":\"parse count: to_int failed: not an integer\"}\n\
             {\"ok\":true}\n{\"ok\":true}\n\
             {\"error\":\"ctx: temp\"}\n[1,2]\ntrue\n"
        );
    }

    #[test]
    fn expect_ok_fatal() {
        // CP1: expect_ok on an error value flushes stdout,
        // prints exactly "grass: <ctx>: <msg>" (no ctx segment
        // for an empty context) to stderr, and exits 1. The
        // merged-pipe run proves earlier stdout stays ahead
        // of the fatal in a 2>&1 pipe (v3.4 ordering rule).
        for (name, src, stderr) in [
            (
                "expect-ok-ctx",
                "fn main() { print(\"before\") print(expect_ok(json_parse(\"{\\\"error\\\":\\\"boom\\\"}\"), \"loading config\")) }\n",
                "grass: loading config: boom\n",
            ),
            (
                "expect-ok-empty-ctx",
                "fn main() { print(expect_ok(json_parse(\"{\\\"error\\\":\\\"boom\\\"}\"), \"\")) }\n",
                "grass: boom\n",
            ),
            (
                "expect-ok-chained",
                "fn main() { print(expect_ok(with_context(json_parse(\"{\\\"error\\\":\\\"boom\\\"}\"), \"inner\"), \"outer\")) }\n",
                "grass: outer: inner: boom\n",
            ),
        ] {
            let (stdout, err, code) = compile_and_run_capture(name, src);
            assert_eq!(code, 1, "{name}");
            assert_eq!(err, stderr, "{name}");
            assert!(
                stdout.is_empty() || stdout == "before\n",
                "{name} stdout: {stdout:?}"
            );
        }
        // Merged pipe: one stream, order is the assertion.
        let dir = test_dir("expect-ok-merged");
        let input = write_source(
            &dir,
            "prog.grass",
            "fn main() { print(\"before\") print(expect_ok(json_parse(\"{\\\"error\\\":\\\"boom\\\"}\"), \"loading\")) }\n",
        );
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(format!("{} 2>&1", out.display()));
        let (merged, stderr, code) = run_capture(cmd, &dir, 15);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 1);
        assert_eq!(merged, "before\ngrass: loading: boom\n");
        assert_eq!(stderr, "");
    }

    #[test]
    fn with_context_cap() {
        // CP1: the constructed "ctx: msg" message is capped
        // at 16 MiB like other string results; exactly the
        // cap succeeds, one byte over is a clean fatal naming
        // with_context. Passthrough branches construct
        // nothing, so they are not capped. The big string is
        // built by doubling (concat cap is exactly 16 MiB),
        // not a giant literal.
        let (stdout, code) = compile_and_run(
            "with-context-cap-exact",
            r#"fn main() {
    s := "a"
    i := 0
    while i < 24 {
        s = concat(s, s)
        i = i + 1
    }
    print(len(s))
    e := json_parse("{\"error\":\"abc\"}")
    print(len(error_message(with_context(e, substring(s, 0, 16777211)))))
    print(with_context(json_parse("{\"ok\":true}"), s))
    print(with_context(e, ""))
}
"#,
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "16777216\n16777216\n{\"ok\":true}\n{\"error\":\"abc\"}\n"
        );
        let (stdout, stderr, code) = compile_and_run_capture(
            "with-context-cap-over",
            r#"fn main() {
    s := "a"
    i := 0
    while i < 24 {
        s = concat(s, s)
        i = i + 1
    }
    print("before")
    print(with_context(json_parse("{\"error\":\"abc\"}"), substring(s, 0, 16777212)))
}
"#,
        );
        assert_eq!(code, 1);
        assert_eq!(stdout, "before\n");
        assert_eq!(
            stderr,
            "grass: with_context result too large (limit 16 MiB)\n"
        );
    }

    #[test]
    fn error_ergonomics_type_errors_name_the_fix() {
        // CP1: each argument's type error names that
        // argument; wrong counts use the same parser
        // diagnostics as the existing JSON builtins.
        for (name, src, needle) in [
            (
                "e-is-error-type",
                "fn main() { print(is_error(1)) }\n",
                "is_error(...) needs a JSON value",
            ),
            (
                "e-error-message-type",
                "fn main() { print(error_message(\"x\")) }\n",
                "error_message(...) needs a JSON value",
            ),
            (
                "e-with-context-first",
                "fn main() { print(with_context(1, \"x\")) }\n",
                "with_context(...) needs a JSON value first",
            ),
            (
                "e-with-context-second",
                "fn main() { print(with_context(json_parse(\"{}\"), 1)) }\n",
                "with_context(...) second argument (context) must be a string",
            ),
            (
                "e-expect-ok-first",
                "fn main() { print(expect_ok(\"x\", \"ctx\")) }\n",
                "expect_ok(...) needs a JSON value first",
            ),
            (
                "e-expect-ok-second",
                "fn main() { print(expect_ok(json_parse(\"{}\"), true)) }\n",
                "expect_ok(...) second argument (context) must be a string",
            ),
            (
                "e-is-error-none",
                "fn main() { print(is_error()) }\n",
                "expected a value but found ')'",
            ),
            (
                "e-is-error-two",
                "fn main() { print(is_error(json_parse(\"{}\"), \"x\")) }\n",
                "expected ')' after the argument in is_error(...)",
            ),
            (
                "e-error-message-two",
                "fn main() { print(error_message(json_parse(\"{}\"), \"x\")) }\n",
                "expected ')' after the argument in error_message(...)",
            ),
            (
                "e-with-context-one",
                "fn main() { print(with_context(json_parse(\"{}\"))) }\n",
                "expected ',' between the two arguments in with_context(...)",
            ),
            (
                "e-with-context-three",
                "fn main() { print(with_context(json_parse(\"{}\"), \"x\", \"y\")) }\n",
                "expected ')' after the argument in with_context(...)",
            ),
            (
                "e-expect-ok-one",
                "fn main() { print(expect_ok(json_parse(\"{}\"))) }\n",
                "expected ',' between the two arguments in expect_ok(...)",
            ),
            (
                "e-expect-ok-three",
                "fn main() { print(expect_ok(json_parse(\"{}\"), \"x\", \"y\")) }\n",
                "expected ')' after the argument in expect_ok(...)",
            ),
        ] {
            let diags = compile_error(name, src);
            assert!(
                diags.iter().any(|d| d.message.contains(needle)),
                "{name}: {diags:?}"
            );
        }
        // Keywords: the names cannot be shadowed.
        let diags = compile_error(
            "e-is-error-shadow",
            "fn main() { is_error := 1 print(is_error) }\n",
        );
        assert!(!diags.is_empty());
    }

    #[test]
    fn error_ergonomics_rc_loop_does_not_leak() {
        // CP1 RC: the new-object branch (with_context on an
        // error), both passthrough branches (expect_ok on a
        // non-error, with_context with empty context), and
        // error_message interning, looped under an RSS cap.
        // A missing retain double-frees; an extra retain leaks.
        let src = r#"fn main() {
    i := 0
    s := 0
    while i < 20000 {
        e := with_context(json_parse("{\"error\":\"boom\"}"), "ctx")
        o := expect_ok(json_parse("{\"ok\":true}"), "ctx")
        p := with_context(o, "ctx")
        q := with_context(e, "")
        s = s + len(error_message(e)) + len(error_message(o)) + json_len(p) + json_len(q)
        if is_error(e) {
            s = s + 1
        }
        i = i + 1
    }
    print(s)
}
"#;
        let (stdout, code) =
            compile_and_run_capped_mode("error-ergonomics-leak", src, 32768, Some(CapMode::Rss));
        assert_eq!((stdout.as_str(), code), ("240000\n", 0));
    }

    #[test]
    fn json_constructors_run() {
        // CP2 (v3.7): json_obj/json_arr/json_null and
        // json_from_string/int/bool build leaf/empty values;
        // json_set/json_push are functional: each returns a
        // shallow copy, so aliases of the original never see
        // the change and no cycle can form (setting a value
        // into itself copies the old value in as a child).
        let (stdout, code) = compile_and_run(
            "json-constructors",
            r#"fn wrap(v) => json_push(json_arr(), v)
fn main() {
    print(json_obj())
    print(json_arr())
    print(json_null())
    print(json_from_string("a\"b\nc"))
    print(json_from_int(-5))
    print(json_from_bool(true))
    print(json_from_bool(false))
    print(json_kind(json_obj()))
    print(json_kind(json_arr()))
    print(json_kind(json_null()))
    o := json_set(json_obj(), "name", json_from_string("zyel"))
    o = json_set(o, "age", json_from_int(30))
    o = json_set(o, "tags", json_push(json_push(json_arr(), json_from_string("grass")), json_null()))
    print(o)
    a := json_set(json_obj(), "x", json_from_int(1))
    b := a
    c := json_set(b, "x", json_from_int(2))
    c = json_set(c, "y", json_from_int(3))
    print(a)
    print(b)
    print(c)
    arr := json_push(json_arr(), json_from_int(1))
    alias := arr
    arr2 := json_push(alias, json_from_int(2))
    print(arr)
    print(alias)
    print(arr2)
    nested := json_set(json_obj(), "inner", json_set(json_obj(), "n", json_from_int(1)))
    nested2 := json_set(nested, "inner", json_set(json_get(nested, "inner"), "n", json_from_int(2)))
    print(nested)
    print(nested2)
    s := json_set(json_obj(), "v", json_from_int(7))
    s2 := json_set(s, "self", s)
    print(s)
    print(s2)
    child := json_push(json_arr(), json_from_int(9))
    parent := json_set(json_obj(), "child", child)
    child = json_arr()
    print(parent)
    got := json_get(parent, "child")
    parent = json_obj()
    print(got)
    print(wrap(json_from_int(3)))
    box := [o, json_arr()]
    print(box)
    print(is_error(json_set(json_obj(), "error", json_from_string("boom"))))
    state := json_set(json_set(json_obj(), "checked_ms", json_from_int(123)), "response", json_parse("{\"status\": 200}"))
    print(state)
    print(json_set(json_obj(), "", json_from_int(1)))
    print(json_set(json_obj(), "a\"b", json_from_bool(true)))
    big := json_obj()
    i := 0
    while i < 20 {
        big = json_set(big, concat("k", to_string(i)), json_from_int(i))
        i = i + 1
    }
    print(json_len(big))
    print(json_as_int(json_get(big, "k19")))
    big2 := json_set(big, "k0", json_from_int(99))
    print(json_as_int(json_get(big, "k0")))
    print(json_as_int(json_get(big2, "k0")))
    print(json_len(big2))
}
"#,
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "{}\n[]\nnull\n\"a\\\"b\\nc\"\n-5\ntrue\nfalse\nobject\narray\nnull\n\
             {\"name\":\"zyel\",\"age\":30,\"tags\":[\"grass\",null]}\n\
             {\"x\":1}\n{\"x\":1}\n{\"x\":2,\"y\":3}\n[1]\n[1]\n[1,2]\n\
             {\"inner\":{\"n\":1}}\n{\"inner\":{\"n\":2}}\n\
             {\"v\":7}\n{\"v\":7,\"self\":{\"v\":7}}\n\
             {\"child\":[9]}\n[9]\n[3]\n\
             [{\"name\":\"zyel\",\"age\":30,\"tags\":[\"grass\",null]}, []]\n\
             true\n{\"checked_ms\":123,\"response\":{\"status\":200}}\n\
             {\"\":1}\n{\"a\\\"b\":true}\n20\n19\n0\n99\n20\n"
        );
    }

    #[test]
    fn json_construction_runtime_errors_are_clean() {
        // CP2: wrong-kind json_set/json_push bases are clean
        // fatals naming the op and the found kind, earlier
        // stdout kept. Depth is edges to the deepest leaf
        // (leaf/empty = 0), capped at 128 like json_parse:
        // exactly 128 wrappers succeed, 129 is a clean fatal,
        // and replacing a deep child recomputes the depth
        // exactly (the shallow result can be wrapped again).
        for (name, src, want) in [
            (
                "json-set-array",
                "fn main() { print(\"before\") print(json_set(json_arr(), \"k\", json_null())) }\n",
                "grass: json_set needs an object (found array)\n",
            ),
            (
                "json-set-int",
                "fn main() { print(json_set(json_from_int(1), \"k\", json_null())) }\n",
                "grass: json_set needs an object (found int)\n",
            ),
            (
                "json-push-object",
                "fn main() { print(\"before\") print(json_push(json_obj(), json_null())) }\n",
                "grass: json_push needs an array (found object)\n",
            ),
            (
                "json-push-string",
                "fn main() { print(json_push(json_from_string(\"x\"), json_null())) }\n",
                "grass: json_push needs an array (found string)\n",
            ),
        ] {
            let (stdout, stderr, code) = compile_and_run_capture(name, src);
            assert_eq!(code, 1, "{name}");
            assert_eq!(stderr, want, "{name}");
            assert!(
                stdout.is_empty() || stdout == "before\n",
                "{name} stdout: {stdout:?}"
            );
        }
        let (stdout, code) = compile_and_run(
            "json-construct-depth-exact",
            r#"fn main() {
    v := json_from_int(1)
    i := 0
    while i < 128 {
        v = json_push(json_arr(), v)
        i = i + 1
    }
    print(len(json_stringify(v)))
    o := json_from_int(1)
    i = 0
    while i < 128 {
        o = json_set(json_obj(), "a", o)
        i = i + 1
    }
    print(len(json_stringify(o)))
    shallow := json_set(o, "a", json_from_int(2))
    print(shallow)
    i = 0
    while i < 127 {
        shallow = json_push(json_arr(), shallow)
        i = i + 1
    }
    print(len(json_stringify(shallow)))
}
"#,
        );
        assert_eq!(code, 0);
        assert_eq!(stdout, "257\n769\n{\"a\":2}\n261\n");
        for (name, src, want) in [
            (
                "json-push-depth-over",
                r#"fn main() {
    v := json_from_int(1)
    i := 0
    while i < 129 {
        v = json_push(json_arr(), v)
        i = i + 1
    }
    print(v)
}
"#,
                "grass: json_push result too deep (limit 128)\n",
            ),
            (
                "json-set-depth-over",
                r#"fn main() {
    v := json_from_int(1)
    i := 0
    while i < 129 {
        v = json_set(json_obj(), "a", v)
        i = i + 1
    }
    print(v)
}
"#,
                "grass: json_set result too deep (limit 128)\n",
            ),
        ] {
            let (stdout, stderr, code) = compile_and_run_capture(name, src);
            assert_eq!(
                (stdout.as_str(), stderr.as_str(), code),
                ("", want, 1),
                "{name}"
            );
        }
        // A parsed value at the parse depth limit (128 arrays
        // around a leaf) cannot be wrapped once more, but a
        // leaf can still be pushed onto it (depth unchanged).
        let deep = "[".repeat(128) + "1" + &"]".repeat(128);
        let src = format!(
            "fn main() {{ v := json_parse(\"{deep}\") print(json_len(json_push(v, json_null()))) }}\n"
        );
        let (stdout, code) = compile_and_run("json-push-parsed-deep", &src);
        assert_eq!((stdout.as_str(), code), ("2\n", 0));
        let src = format!("fn main() {{ print(json_push(json_arr(), json_parse(\"{deep}\"))) }}\n");
        let (stdout, stderr, code) = compile_and_run_capture("json-wrap-parsed-deep", &src);
        assert_eq!(
            (stdout.as_str(), stderr.as_str(), code),
            ("", "grass: json_push result too deep (limit 128)\n", 1)
        );
    }

    #[test]
    fn json_construction_string_caps() {
        // CP2: a constructed string leaf and a json_set key
        // are capped at 16 MiB like other string results:
        // exactly the cap succeeds; over it is a clean fatal
        // naming the op. The over-cap string is json_stringify
        // of an exact-cap leaf (the quotes push it past the
        // cap), since the string builtins themselves cap at
        // 16 MiB. The big string is built by doubling.
        let build = r#"    s := "a"
    i := 0
    while i < 24 {
        s = concat(s, s)
        i = i + 1
    }
"#;
        let src = format!(
            "fn main() {{\n{build}    print(len(json_as_string(json_from_string(s))))\n    k := json_set(json_obj(), s, json_null())\n    print(json_len(k))\n    print(json_has(k, s))\n}}\n"
        );
        let (stdout, code) = compile_and_run("json-construct-cap-exact", &src);
        assert_eq!(code, 0);
        assert_eq!(stdout, "16777216\n1\ntrue\n");
        for (name, tail, want) in [
            (
                "json-from-string-cap-over",
                "    print(json_from_string(json_stringify(json_from_string(s))))\n",
                "grass: json_from_string result too large (limit 16 MiB)\n",
            ),
            (
                "json-set-key-cap-over",
                "    print(json_set(json_obj(), json_stringify(json_from_string(s)), json_null()))\n",
                "grass: json_set key too large (limit 16 MiB)\n",
            ),
        ] {
            let src = format!("fn main() {{\n{build}    print(\"before\")\n{tail}}}\n");
            let (stdout, stderr, code) = compile_and_run_capture(name, &src);
            assert_eq!(
                (stdout.as_str(), stderr.as_str(), code),
                ("before\n", want, 1),
                "{name}"
            );
        }
    }

    #[test]
    fn json_construction_type_errors_name_the_fix() {
        // CP2: each argument's type error names that argument
        // and the fix (wrap scalars with json_from_*); wrong
        // counts use the same parser diagnostics as the
        // existing JSON builtins; the names are keywords.
        for (name, src, needle) in [
            (
                "c-obj-arg",
                "fn main() { print(json_obj(1)) }\n",
                "expected ')' after the arguments in json_obj(...)",
            ),
            (
                "c-arr-arg",
                "fn main() { print(json_arr(1)) }\n",
                "expected ')' after the arguments in json_arr(...)",
            ),
            (
                "c-null-arg",
                "fn main() { print(json_null(1)) }\n",
                "expected ')' after the arguments in json_null(...)",
            ),
            (
                "c-from-string-type",
                "fn main() { print(json_from_string(1)) }\n",
                "json_from_string(...) argument must be a string (found an integer",
            ),
            (
                "c-from-int-type",
                "fn main() { print(json_from_int(\"x\")) }\n",
                "json_from_int(...) argument must be an integer (found a string",
            ),
            (
                "c-from-bool-type",
                "fn main() { print(json_from_bool(1)) }\n",
                "json_from_bool(...) argument must be a bool (found an integer",
            ),
            (
                "c-from-string-none",
                "fn main() { print(json_from_string()) }\n",
                "expected a value but found ')'",
            ),
            (
                "c-set-first",
                "fn main() { print(json_set(1, \"k\", json_null())) }\n",
                "json_set(...) first argument (object) must be a JSON value (found an integer",
            ),
            (
                "c-set-second",
                "fn main() { print(json_set(json_obj(), 1, json_null())) }\n",
                "json_set(...) second argument (key) must be a string (found an integer",
            ),
            (
                "c-set-third",
                "fn main() { print(json_set(json_obj(), \"k\", 1)) }\n",
                "json_set(...) third argument (value) must be a JSON value (found an integer; wrap",
            ),
            (
                "c-set-two",
                "fn main() { print(json_set(json_obj(), \"k\")) }\n",
                "expected ',' between the arguments in json_set(...)",
            ),
            (
                "c-set-four",
                "fn main() { print(json_set(json_obj(), \"k\", json_null(), json_null())) }\n",
                "expected ')' after the argument in json_set(...)",
            ),
            (
                "c-push-first",
                "fn main() { print(json_push(1, json_null())) }\n",
                "json_push(...) first argument (array) must be a JSON value (found an integer",
            ),
            (
                "c-push-second",
                "fn main() { print(json_push(json_arr(), \"x\")) }\n",
                "json_push(...) second argument (value) must be a JSON value (found a string; wrap",
            ),
            (
                "c-push-one",
                "fn main() { print(json_push(json_arr())) }\n",
                "expected ',' between the two arguments in json_push(...)",
            ),
            (
                "c-push-pin",
                "fn f(v) => json_push(v, json_null())\nfn main() { print(f(1)) }\n",
                "expects a JSON value",
            ),
        ] {
            let diags = compile_error(name, src);
            assert!(
                diags.iter().any(|d| d.message.contains(needle)),
                "{name}: {diags:?}"
            );
        }
        for (name, src) in [
            (
                "c-obj-shadow",
                "fn main() { json_obj := 1 print(json_obj) }\n",
            ),
            (
                "c-set-shadow",
                "fn main() { json_set := 1 print(json_set) }\n",
            ),
        ] {
            let diags = compile_error(name, src);
            assert!(!diags.is_empty(), "{name}");
        }
    }

    #[test]
    fn json_construction_rc_loop_does_not_leak() {
        // CP2 RC, both json_set branches (new key and replace
        // existing) plus json_push and every constructor,
        // looped under an RSS cap. A missing retain on a
        // copied child or the stored value double-frees; an
        // extra retain leaks. The alias kept across a
        // reassignment must stay valid.
        let src = r#"fn main() {
    i := 0
    s := 0
    while i < 20000 {
        o := json_set(json_obj(), "a", json_from_int(i))
        o2 := json_set(o, "a", json_from_string("x"))
        o3 := json_set(o2, "b", json_push(json_push(json_arr(), json_null()), json_from_bool(true)))
        a := json_push(json_arr(), o3)
        a2 := json_push(a, json_from_int(1))
        keep := o3
        o3 = json_obj()
        s = s + json_len(keep) + json_len(a2) + len(json_as_string(json_get(o2, "a"))) + json_len(o)
        i = i + 1
    }
    print(s)
}
"#;
        let (stdout, code) =
            compile_and_run_capped_mode("json-construct-leak", src, 32768, Some(CapMode::Rss));
        assert_eq!((stdout.as_str(), code), ("120000\n", 0));
    }

    #[test]
    fn clone_and_json_del_run() {
        // v3.16: clone(x) deep-copies arrays, maps and JSON
        // values — no part of the copy aliases the original,
        // but sharing inside the value is preserved (a shared
        // child stays shared in the copy). json_del is
        // functional like json_set: a shallow copy without
        // the entry, missing key still a copy, order kept.
        let (stdout, code) = compile_and_run(
            "clone-json-del",
            r#"fn idclone(x) => clone(x)
fn main() {
    a := [[1, 2], [3]]
    b := clone(a)
    inner := b[0]
    inner[0] = 9
    print(a[0][0])
    print(b[0][0])
    shared := [7]
    pair := [shared, shared]
    c := clone(pair)
    cinner := c[0]
    cinner[0] = 8
    print(c[1][0])
    print(shared[0])
    m := {"x": [1], "y": [2]}
    n := clone(m)
    nx := n["x"]
    nx[0] = 5
    print(m["x"][0])
    print(n["x"][0])
    print(clone([1.5, 2.5]))
    print(clone(["a", "b"]))
    print(clone([true, false]))
    empty := []
    print(len(clone(empty)))
    em := {}
    print(len(clone(em)))
    j := json_parse("{\"a\": [1, {\"b\": \"s\"}], \"c\": 2}")
    print(clone(j))
    print(json_del(j, "c"))
    print(j)
    print(json_del(j, "missing"))
    print(json_del(json_obj(), "x"))
    arr := [json_parse("{\"x\": 1}"), json_parse("[2]")]
    print(clone(arr))
    mj := {"j": json_parse("{\"y\": 3}")}
    print(clone(mj))
    print(idclone([4, 5]))
    print(idclone(42))
    print(idclone("hi"))
    print(idclone(1.5))
    big := {}
    i := 0
    while i < 20 {
        big[concat("k", to_string(i))] = [i]
        i = i + 1
    }
    cm := clone(big)
    print(cm["k19"][0])
    cinner2 := cm["k19"]
    cinner2[0] = 99
    print(big["k19"][0])
    print(len(cm))
    removed := del(cm, "k0")
    print(removed)
    print(len(cm))
    print(len(big))
    bigj := json_obj()
    i = 0
    while i < 20 {
        bigj = json_set(bigj, concat("k", to_string(i)), json_from_int(i))
        i = i + 1
    }
    d := json_del(bigj, "k0")
    print(json_len(d))
    print(json_as_int(json_get(d, "k19")))
    print(json_has(d, "k0"))
    print(json_len(bigj))
    i = 1
    while i < 6 {
        d = json_del(d, concat("k", to_string(i)))
        i = i + 1
    }
    print(json_len(d))
    print(json_as_int(json_get(d, "k19")))
    print(json_len(clone(bigj)))
    s := json_set(json_obj(), "v", json_from_int(7))
    s = json_set(s, "self", s)
    s = json_set(s, "self2", s)
    print(clone(s))
    deep := json_from_int(1)
    i = 0
    while i < 128 {
        deep = json_set(json_obj(), "a", deep)
        i = i + 1
    }
    print(len(json_stringify(clone(deep))))
    shallow := json_del(deep, "a")
    print(shallow)
    i = 0
    while i < 128 {
        shallow = json_push(json_arr(), shallow)
        i = i + 1
    }
    print(len(json_stringify(shallow)))
}
"#,
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "1\n9\n8\n7\n1\n5\n[1.5, 2.5]\n[a, b]\n[true, false]\n0\n0\n\
             {\"a\":[1,{\"b\":\"s\"}],\"c\":2}\n{\"a\":[1,{\"b\":\"s\"}]}\n\
             {\"a\":[1,{\"b\":\"s\"}],\"c\":2}\n{\"a\":[1,{\"b\":\"s\"}],\"c\":2}\n{}\n\
             [{\"x\":1}, [2]]\n{\"j\": {\"y\":3}}\n[4, 5]\n42\nhi\n1.5\n\
             19\n19\n20\ntrue\n19\n20\n19\n19\nfalse\n20\n14\n19\n20\n\
             {\"v\":7,\"self\":{\"v\":7},\"self2\":{\"v\":7,\"self\":{\"v\":7}}}\n\
             769\n{}\n258\n"
        );
    }

    #[test]
    fn clone_and_json_del_errors_are_clean() {
        // v3.16: a statically known scalar/string clone is a
        // compile error naming the fix; json_del argument
        // errors name the argument; wrong-kind json_del is a
        // clean runtime fatal like json_set's. Both names are
        // keywords and cannot be shadowed.
        for (name, src, needle) in [
            (
                "clone-int",
                "fn main() { print(clone(1)) }\n",
                "clone(...) needs an array, a map or a JSON value (found an integer",
            ),
            (
                "clone-string",
                "fn main() { print(clone(\"x\")) }\n",
                "clone(...) needs an array, a map or a JSON value (found a string",
            ),
            (
                "clone-bool",
                "fn main() { print(clone(true)) }\n",
                "clone(...) needs an array, a map or a JSON value (found true/false",
            ),
            (
                "clone-float",
                "fn main() { print(clone(1.5)) }\n",
                "clone(...) needs an array, a map or a JSON value (found a float",
            ),
            (
                "clone-two",
                "fn main() { print(clone([1], [2])) }\n",
                "expected ')' after the value in clone(...)",
            ),
            (
                "clone-none",
                "fn main() { print(clone()) }\n",
                "expected a value but found ')'",
            ),
            (
                "json-del-first",
                "fn main() { print(json_del(1, \"k\")) }\n",
                "json_del(...) first argument (object) must be a JSON value (found an integer",
            ),
            (
                "json-del-second",
                "fn main() { print(json_del(json_obj(), 1)) }\n",
                "json_del(...) second argument (key) must be a string (found an integer",
            ),
            (
                "json-del-one",
                "fn main() { print(json_del(json_obj())) }\n",
                "expected ',' between the two arguments in json_del(...)",
            ),
        ] {
            let diags = compile_error(name, src);
            assert!(
                diags.iter().any(|d| d.message.contains(needle)),
                "{name}: {diags:?}"
            );
        }
        for (name, src) in [
            ("clone-shadow", "fn main() { clone := 1 print(clone) }\n"),
            (
                "json-del-shadow",
                "fn main() { json_del := 1 print(json_del) }\n",
            ),
        ] {
            let diags = compile_error(name, src);
            assert!(!diags.is_empty(), "{name}");
        }
        for (name, src, want) in [
            (
                "json-del-array",
                "fn main() { print(\"before\") print(json_del(json_arr(), \"k\")) }\n",
                "grass: json_del needs an object (found array)\n",
            ),
            (
                "json-del-string",
                "fn main() { print(json_del(json_from_string(\"x\"), \"k\")) }\n",
                "grass: json_del needs an object (found string)\n",
            ),
        ] {
            let (stdout, stderr, code) = compile_and_run_capture(name, src);
            assert_eq!(code, 1, "{name}");
            assert_eq!(stderr, want, "{name}");
            assert!(
                stdout.is_empty() || stdout == "before\n",
                "{name} stdout: {stdout:?}"
            );
        }
    }

    #[test]
    fn clone_rc_loop_does_not_leak() {
        // v3.16 RC: deep copies of nested arrays, maps with
        // counted values, JSON trees and a shared-child DAG,
        // plus json_del copies, looped under an RSS cap. A
        // missing retain in the memo/copy double-frees; an
        // extra retain leaks; expanding the DAG instead of
        // memoising it would blow the cap on size alone.
        let src = r#"fn main() {
    i := 0
    s := 0
    while i < 20000 {
        shared := [i]
        pair := [shared, shared]
        c := clone(pair)
        m := {"a": [1, 2], "b": [3]}
        cm := clone(m)
        j := json_parse("{\"a\": [1, {\"b\": \"s\"}], \"c\": 2}")
        cj := clone(j)
        d := json_del(cj, "c")
        keep := c
        c = [[0]]
        s = s + keep[0][0] + keep[1][0] + cm["a"][1] + json_len(d) + len(cm)
        i = i + 1
    }
    print(s)
}
"#;
        let (stdout, code) =
            compile_and_run_capped_mode("clone-leak", src, 32768, Some(CapMode::Rss));
        // Per iteration: i + i + 2 + 1 + 2 = 2i + 5.
        assert_eq!((stdout.as_str(), code), ("400080000\n", 0));
    }

    #[test]
    fn usable_type_errors_name_the_fix() {
        for (name, src, needle) in [
            (
                "u-args",
                "fn main() { print(args(1)) }\n",
                "expected ')' after the arguments in args(...)",
            ),
            (
                "u-env",
                "fn main() { print(env(1)) }\n",
                "env(...) needs a string",
            ),
            (
                "u-read",
                "fn main() { print(read_file(1)) }\n",
                "read_file(...) needs a string",
            ),
            (
                "u-write",
                "fn main() { print(write_file(\"x\", 1)) }\n",
                "write_file(...) needs a string",
            ),
            (
                "u-sleep",
                "fn main() { print(sleep_ms(\"x\")) }\n",
                "sleep_ms(...) needs an integer",
            ),
            (
                "u-concat",
                "fn main() { print(concat(\"a\", 1)) }\n",
                "concat(...) needs a string",
            ),
            (
                "u-contains",
                "fn main() { print(contains(1, \"a\")) }\n",
                "contains(...) needs a string",
            ),
            (
                "u-starts",
                "fn main() { print(starts_with(\"a\", 1)) }\n",
                "starts_with(...) needs a string",
            ),
            (
                "u-trim",
                "fn main() { print(trim(1)) }\n",
                "trim(...) needs a string",
            ),
            (
                "u-toint",
                "fn main() { print(to_int(1)) }\n",
                "to_int(...) needs a string",
            ),
            (
                "u-exit",
                "fn main() { print(exit_code(\"x\")) }\n",
                "exit_code(...) needs an integer",
            ),
            (
                "u-eprint",
                "fn main() { print(eprint(1)) }\n",
                "eprint(...) needs a string",
            ),
            (
                "u-tostring",
                "fn main() { print(to_string(\"x\")) }\n",
                "to_string(...) needs an integer",
            ),
            (
                "u-split",
                "fn main() { print(split(1, \",\")) }\n",
                "split(...) needs a string",
            ),
            (
                "u-join",
                "fn main() { print(join(\"x\", \",\")) }\n",
                "join(...) needs an array of strings",
            ),
            (
                "u-join-elem",
                "fn main() { print(join([1], \",\")) }\n",
                "join(...) needs an array of strings",
            ),
            (
                "u-listdir",
                "fn main() { print(list_dir(1)) }\n",
                "list_dir(...) needs a string",
            ),
            (
                "u-substring-s",
                "fn main() { print(substring(1, 0, 1)) }\n",
                "substring(...) needs a string",
            ),
            (
                "u-substring-start",
                "fn main() { print(substring(\"abc\", \"0\", 1)) }\n",
                "substring(...) needs an integer",
            ),
            (
                "u-substring-end",
                "fn main() { print(substring(\"abc\", 0, true)) }\n",
                "substring(...) needs an integer",
            ),
            (
                "u-replace",
                "fn main() { print(replace(\"abc\", 1, \"x\")) }\n",
                "replace(...) needs a string",
            ),
            (
                "u-path-join",
                "fn main() { print(path_join(\"a\", 1)) }\n",
                "path_join(...) needs a string",
            ),
            (
                "u-file-exists",
                "fn main() { print(file_exists(1)) }\n",
                "file_exists(...) needs a string",
            ),
            (
                "u-mkdir",
                "fn main() { print(mkdir(1)) }\n",
                "mkdir(...) needs a string",
            ),
            (
                "u-remove-file",
                "fn main() { print(remove_file(1)) }\n",
                "remove_file(...) needs a string",
            ),
            (
                "u-append-path",
                "fn main() { print(append_file(1, \"x\")) }\n",
                "append_file(...) needs a string",
            ),
            (
                "u-append-content",
                "fn main() { print(append_file(\"x\", 1)) }\n",
                "append_file(...) needs a string",
            ),
            (
                "u-read-stdin",
                "fn main() { print(read_stdin(1)) }\n",
                "expected ')' after the arguments in read_stdin(...)",
            ),
            (
                "u-format-ms",
                "fn main() { print(format_ms(\"x\")) }\n",
                "format_ms(...) needs an integer",
            ),
            (
                "u-geth",
                "fn main() { print(http_get_h(\"https://x\", 1)) }\n",
                "http_get_h(...) needs a map of strings",
            ),
            (
                "u-geth-val",
                "fn main() { print(http_get_h(\"https://x\", {\"A\": 1})) }\n",
                "http_get_h(...) needs a map of strings",
            ),
            (
                "u-posth",
                "fn main() { print(http_post_json_h(\"https://x\", \"{}\", \"no\")) }\n",
                "http_post_json_h(...) needs a map of strings",
            ),
        ] {
            let diags = compile_error(name, src);
            assert!(
                diags.iter().any(|d| d.message.contains(needle)),
                "{name}: {diags:?}"
            );
        }
    }

    #[test]
    fn no_process_global_env_mutation_in_compiler_sources() {
        // CI 52441542558 (v3.29.0): the runtime-cache header
        // test recompiled on its second build (count 2, want
        // 1). The cache key hashes the driver environment,
        // GRASS_* included, and a parallel test toggled a
        // GRASS_* variable on this process between the two
        // builds, so the key legitimately changed. Process
        // env is shared by every parallel test; a child that
        // needs a variable gets it child-only (Command::env /
        // compile_and_run_capped_env), never through this
        // process. This gate keeps the class out.
        //
        // v3.29.2 (audit MEDIUM): the first gate banned one
        // spelling (a qualified path), so a glob or aliased
        // import reintroduced the race past it. The ban is
        // now on the mutation names themselves, however
        // they are reached: exact identifier tokens catch
        // qualified, glob, aliased, renamed and spaced
        // paths plus the C library spellings an extern
        // block would declare, and a punctuation-stripped
        // scan catches a name assembled from string pieces
        // for a dynamic lookup. The stripped scan is
        // deliberately strict (a longer identifier merely
        // containing a banned name also fails); renaming
        // such an identifier is cheaper than a hole here.
        //
        // v3.29.3 (residual MEDIUM): deliberate
        // obfuscation still slipped past — a symbol name
        // spelled with string escapes in the renaming
        // attribute, and code pulled in from a non-Rust
        // file by the inclusion macro, which the old
        // .rs-only scan never read. The gate now decodes
        // string escapes before scanning, scans every
        // file under compiler/ (any extension, build
        // script included), and bans the obfuscation
        // primitives themselves however the name is
        // encoded: the inclusion macro (one exact
        // allowlisted blob), module-path and symbol
        // renaming attributes, dynamic symbol lookup,
        // function-pointer reinterpretation and inline
        // assembly. None has a legitimate use in this
        // compiler, so banning the primitive closes the
        // encoded-name class instead of chasing spellings.
        //
        // v3.29.4 (four MEDIUM siblings): the scan
        // skipped any directory named target, so a
        // module under src/target/ was never read; a
        // comment wedged between a macro name and its
        // bang (or an attribute name and its value),
        // and the brace/bracket macro delimiters,
        // slipped the compact patterns; sibling
        // primitives (versioned/namespace dynamic
        // lookup, the Windows loader, copy
        // reinterpretation, the raw environment
        // pointer, changing the process directory)
        // were not banned; and C sources were exempt
        // from the stripped scan, so a token-pasting
        // macro could assemble a banned name there.
        // The scan now skips only the top-level build
        // directory, strips comments (string-aware)
        // before scanning so prose cannot trip the
        // stripped scan in any language, accepts every
        // macro delimiter, bans the sibling primitives,
        // and stripped-scans C like everything else.
        //
        // v3.29.5 (five MEDIUM siblings): enumeration
        // was not converging — an underscore inside a
        // unicode escape, a byte/C raw string whose
        // contents opened a comment that swallowed the
        // mutation, a macro alias and the naked-asm
        // macro, more sibling primitives, and code
        // pulled in by manifest location (a path
        // dependency, a build script, a relocated bin)
        // all slipped a name list. The gate is now a
        // class property: macro invocations and
        // attributes are allowlisted to what this
        // compiler actually uses, the unsafe and
        // foreign-function keywords are banned outright
        // (no legitimate use here, so every FFI
        // primitive is unreachable whatever it is
        // called), primitives get the stripped scan
        // like the mutation names, escapes decode
        // underscores, every raw-string prefix is
        // recognised, and the manifest is validated
        // against an allowlist with no build script or
        // cargo config beside it. Needles are reversed
        // so this test's own source stays clean under
        // its own gate.
        fn decode_escapes(text: &str) -> String {
            let chars: Vec<char> = text.chars().collect();
            let mut out = String::with_capacity(text.len());
            let mut i = 0;
            while i < chars.len() {
                if chars[i] != '\\' || i + 1 >= chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    continue;
                }
                let next = chars[i + 1];
                let hex = |from: usize, count: usize| -> Option<u32> {
                    let mut value = 0u32;
                    for k in 0..count {
                        value = value * 16 + chars.get(from + k)?.to_digit(16)?;
                    }
                    Some(value)
                };
                match next {
                    'x' => match hex(i + 2, 2) {
                        Some(v) => {
                            out.push(char::from_u32(v).unwrap_or(' '));
                            i += 4;
                        }
                        None => {
                            out.push(' ');
                            i += 2;
                        }
                    },
                    'u' if chars.get(i + 2) == Some(&'{') => {
                        let mut j = i + 3;
                        let mut value = 0u32;
                        let mut digits = 0;
                        // Underscore separators are legal
                        // inside the braces (v3.29.5): a
                        // name spelled with them decoded
                        // to a space before and slipped.
                        while let Some(&c) = chars.get(j) {
                            if c == '_' {
                                j += 1;
                            } else if let Some(d) = c.to_digit(16) {
                                value = value.saturating_mul(16).saturating_add(d);
                                digits += 1;
                                j += 1;
                            } else {
                                break;
                            }
                        }
                        if digits > 0 && chars.get(j) == Some(&'}') {
                            out.push(char::from_u32(value).unwrap_or(' '));
                            i = j + 1;
                        } else {
                            out.push(' ');
                            i += 2;
                        }
                    }
                    'u' => match hex(i + 2, 4) {
                        Some(v) => {
                            out.push(char::from_u32(v).unwrap_or(' '));
                            i += 6;
                        }
                        None => {
                            out.push(' ');
                            i += 2;
                        }
                    },
                    'U' => match hex(i + 2, 8) {
                        Some(v) => {
                            out.push(char::from_u32(v).unwrap_or(' '));
                            i += 10;
                        }
                        None => {
                            out.push(' ');
                            i += 2;
                        }
                    },
                    '0'..='7' => {
                        let mut value = 0u32;
                        let mut j = i + 1;
                        while j < chars.len() && j < i + 4 {
                            match chars[j].to_digit(8) {
                                Some(d) => {
                                    value = value * 8 + d;
                                    j += 1;
                                }
                                None => break,
                            }
                        }
                        out.push(char::from_u32(value).unwrap_or(' '));
                        i = j;
                    }
                    '\n' => {
                        // Rust string line continuation: the
                        // newline and leading whitespace vanish.
                        i += 2;
                        while i < chars.len() && chars[i].is_whitespace() {
                            i += 1;
                        }
                    }
                    other => {
                        out.push(other);
                        i += 2;
                    }
                }
            }
            out
        }
        // Remove line/block comments, string-aware, so
        // prose mentioning the environment cannot trip
        // the stripped scan (the old reason C sources
        // were exempt) and a comment wedged inside a
        // macro or attribute spelling cannot hide it.
        // A comment becomes one space: token separation
        // is preserved, and the compact/stripped scans
        // remove that space again. Rust block comments
        // nest; C block comments do not.
        fn strip_comments(text: &str, rust: bool) -> String {
            let chars: Vec<char> = text.chars().collect();
            let mut out = String::with_capacity(text.len());
            let mut i = 0;
            while i < chars.len() {
                let c = chars[i];
                let next = chars.get(i + 1).copied();
                if c == '/' && next == Some('/') {
                    out.push(' ');
                    while i < chars.len() && chars[i] != '\n' {
                        i += 1;
                    }
                    continue;
                }
                if c == '/' && next == Some('*') {
                    out.push(' ');
                    let mut depth = 1usize;
                    i += 2;
                    while i < chars.len() && depth > 0 {
                        if chars[i] == '/' && chars.get(i + 1) == Some(&'*') && rust {
                            depth += 1;
                            i += 2;
                        } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                            depth -= 1;
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    continue;
                }
                // Raw string: r, r#", r##" ... matching
                // hashes, with the byte and C prefixes
                // too (v3.29.5: an unrecognised prefix
                // let a quote inside the contents end a
                // fake string, after which a comment
                // opener in the contents swallowed the
                // mutation that followed). Only when
                // the prefix starts a token (not the
                // tail of an identifier).
                let raw_prefix = if rust
                    && (i == 0 || !(chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_'))
                {
                    if c == 'r' {
                        Some(1)
                    } else if (c == 'b' || c == 'c') && next == Some('r') {
                        Some(2)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(prefix) = raw_prefix {
                    let mut j = i + prefix;
                    while chars.get(j) == Some(&'#') {
                        j += 1;
                    }
                    if chars.get(j) == Some(&'"') {
                        let hashes = j - i - prefix;
                        let start = i;
                        i = j + 1;
                        while i < chars.len() {
                            if chars[i] == '"'
                                && (0..hashes).all(|k| chars.get(i + 1 + k) == Some(&'#'))
                            {
                                i += 1 + hashes;
                                break;
                            }
                            i += 1;
                        }
                        out.extend(&chars[start..i]);
                        continue;
                    }
                }
                if c == '"' {
                    out.push(c);
                    i += 1;
                    while i < chars.len() {
                        out.push(chars[i]);
                        if chars[i] == '\\' && i + 1 < chars.len() {
                            out.push(chars[i + 1]);
                            i += 2;
                            continue;
                        }
                        i += 1;
                        if chars[i - 1] == '"' {
                            break;
                        }
                    }
                    continue;
                }
                // Char literal (not a lifetime): 'x', '\n',
                // '\''. A lifetime has no closing quote
                // in that window and falls through. C has
                // no lifetimes, and its '"' char literal
                // must not open string mode.
                if c == '\'' {
                    let is_char = match next {
                        Some('\\') => chars.get(i + 3) == Some(&'\''),
                        Some(_) => chars.get(i + 2) == Some(&'\''),
                        None => false,
                    };
                    if is_char {
                        let end = if next == Some('\\') { i + 4 } else { i + 3 };
                        out.extend(&chars[i..end.min(chars.len())]);
                        i = end;
                        continue;
                    }
                }
                out.push(c);
                i += 1;
            }
            out
        }
        // The code with string/char contents blanked:
        // macro, attribute and keyword checks run on
        // this view so a sample inside a string literal
        // (this gate's own included) cannot trip them,
        // while the name scans above keep the contents
        // because an assembled name hides there.
        fn code_only(text: &str) -> String {
            let chars: Vec<char> = text.chars().collect();
            let mut out: Vec<char> = chars.clone();
            let mut i = 0;
            while i < chars.len() {
                let c = chars[i];
                let token_start =
                    i == 0 || !(chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_');
                let prefix = if token_start && c == 'r' {
                    Some(1)
                } else if token_start && (c == 'b' || c == 'c') && chars.get(i + 1) == Some(&'r') {
                    Some(2)
                } else {
                    None
                };
                if let Some(prefix) = prefix {
                    let mut j = i + prefix;
                    while chars.get(j) == Some(&'#') {
                        j += 1;
                    }
                    if chars.get(j) == Some(&'"') {
                        let hashes = j - i - prefix;
                        let mut k = j + 1;
                        while k < chars.len() {
                            if chars[k] == '"'
                                && (0..hashes).all(|h| chars.get(k + 1 + h) == Some(&'#'))
                            {
                                k += 1 + hashes;
                                break;
                            }
                            k += 1;
                        }
                        for slot in out.iter_mut().take(k).skip(i) {
                            if *slot != '\n' {
                                *slot = ' ';
                            }
                        }
                        i = k;
                        continue;
                    }
                }
                if c == '"' {
                    let mut k = i + 1;
                    while k < chars.len() {
                        if chars[k] == '\\' {
                            k += 2;
                            continue;
                        }
                        k += 1;
                        if chars[k - 1] == '"' {
                            break;
                        }
                    }
                    for slot in out.iter_mut().take(k.min(chars.len())).skip(i) {
                        if *slot != '\n' {
                            *slot = ' ';
                        }
                    }
                    i = k;
                    continue;
                }
                if c == '\'' {
                    let next = chars.get(i + 1).copied();
                    let is_char = match next {
                        Some('\\') => {
                            // Escaped char, possibly a
                            // unicode escape with braces.
                            let mut k = i + 2;
                            while k < chars.len() && chars[k] != '\'' && k < i + 16 {
                                k += 1;
                            }
                            chars.get(k) == Some(&'\'')
                        }
                        Some(_) => chars.get(i + 2) == Some(&'\''),
                        None => false,
                    };
                    if is_char {
                        let mut k = i + 1;
                        while k < chars.len() && chars[k] != '\'' {
                            k += 1;
                        }
                        let end = (k + 1).min(chars.len());
                        for slot in out.iter_mut().take(end).skip(i) {
                            *slot = ' ';
                        }
                        i = end;
                        continue;
                    }
                }
                i += 1;
            }
            out.into_iter().collect()
        }
        fn offenders_in(text: &str, rust: bool) -> Vec<String> {
            // Reversed at runtime: written forwards, the
            // needles would trip this gate on its own file.
            let unrev = |s: &str| -> String { s.chars().rev().collect() };
            let banned: Vec<String> = [
                "rav_tes",
                "rav_evomer",
                "vnetes",
                "vnetesnu",
                "vnetup",
                "vneraelc",
                // Changing the process directory races
                // parallel tests the same way (the cache
                // key covers the working directory).
                "rid_tnerruc_tes",
                "vnetup_",
                "s_vnetup_",
            ]
            .iter()
            .map(|s| unrev(s))
            .collect();
            // Obfuscation primitives, banned as exact
            // identifier tokens however the target name is
            // encoded (see the v3.29.3 note above).
            let primitives: Vec<String> = [
                "eman_knil",
                "mysld",
                "nepold",
                "sserddAcorPteG",
                "etumsnart",
                // Siblings (v3.29.4): versioned and
                // namespace dynamic lookup, the Windows
                // loader spellings, copy reinterpretation
                // and the raw environment pointer.
                "mysvld",
                "nepomld",
                "AyrarbiLdaoL",
                "WyrarbiLdaoL",
                "AxEyrarbiLdaoL",
                "WxEyrarbiLdaoL",
                "ypoc_etumsnart",
                "norivne",
                "norivne__",
            ]
            .iter()
            .map(|s| unrev(s))
            .collect();
            let decoded = decode_escapes(&strip_comments(text, rust));
            let stripped: String = decoded
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            let tokens: Vec<&str> = decoded
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .collect();
            let mut offenders: Vec<String> = banned
                .iter()
                .filter(|name| {
                    tokens.iter().any(|token| token == name) || stripped.contains(name.as_str())
                })
                .cloned()
                .collect();
            for primitive in &primitives {
                // Stripped too (audit LOW): a primitive
                // assembled from string pieces for a
                // dynamic lookup was token-only before.
                // Deliberately strict, like the mutation
                // names: a longer identifier containing
                // one also fails, renaming is cheaper.
                if tokens.iter().any(|token| token == primitive)
                    || stripped.contains(primitive.as_str())
                {
                    offenders.push(primitive.clone());
                }
            }
            if rust {
                // Class property (v3.29.5): instead of
                // enumerating sibling primitives, ban
                // the reachability itself. This compiler
                // has no unsafe code and no foreign
                // declarations, so both keywords are
                // banned outright and every FFI/dynamic
                // primitive is unreachable whatever it
                // is called. Macro invocations and
                // attributes are allowlisted to what is
                // actually used, so an aliased asm, a
                // naked-asm macro, an inclusion alias or
                // a conditional attribute wrapper is an
                // unknown name and fails by construction.
                //
                // v1.3.2 (audit MEDIUM residual): the
                // attribute check read one segment, so a
                // leading-`::` path had an empty first
                // segment and passed; the alias check
                // read a 16-token window after `use`, so
                // a long use tree, a glob import, an
                // import binding an allowlisted name, or
                // a rename *to* an allowlisted name all
                // slipped; and raw identifiers spelled
                // the same names past every check. The
                // gate now normalises raw identifiers,
                // parses the whole attribute path (and
                // the derive list, which is a proc-macro
                // invocation), and parses each whole
                // `use` statement: any segment or bound
                // name that is an allowlisted macro or
                // attribute, an asm/inclusion name, or a
                // glob other than `super::*` fails at the declaration.
                let code = {
                    // Raw identifiers are spelling, not
                    // a different name: normalise them
                    // so every check below sees the
                    // name the compiler sees. String
                    // contents are already blanked, so
                    // a remaining `r#` before an
                    // identifier start is a raw ident.
                    let raw: Vec<char> = code_only(&strip_comments(text, true)).chars().collect();
                    let mut out = String::with_capacity(raw.len());
                    let mut at = 0;
                    while at < raw.len() {
                        let raw_ident = raw[at] == 'r'
                            && raw.get(at + 1) == Some(&'#')
                            && raw
                                .get(at + 2)
                                .is_some_and(|c| c.is_alphabetic() || *c == '_')
                            && (at == 0
                                || !(raw[at - 1].is_ascii_alphanumeric() || raw[at - 1] == '_'));
                        if raw_ident {
                            at += 2;
                        } else {
                            out.push(raw[at]);
                            at += 1;
                        }
                    }
                    out
                };
                let code_tokens: Vec<&str> = code
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .collect();
                for keyword in ["efasnu", "nretxe"] {
                    let keyword = unrev(keyword);
                    if code_tokens.iter().any(|token| *token == keyword) {
                        offenders.push(keyword);
                    }
                }
                let allowed_macros = [
                    "assert",
                    "assert_eq",
                    "assert_ne",
                    "vec",
                    "format",
                    "matches",
                    "panic",
                    "unreachable",
                    "eprintln",
                    "println",
                    "eprint",
                    "print",
                    "env",
                    "include_str",
                    "concat",
                    "include",
                    "advance",
                    "macro_rules",
                ];
                let allowed_attrs = ["test", "derive", "cfg", "allow", "should_panic"];
                // Use declarations (audit MEDIUM): an
                // import can shadow every allowlist below
                // — bind a foreign macro/attribute under
                // an allowlisted name, rename anything
                // to one, glob-import a module that
                // exports one, or hide the binding deep
                // in a long use tree. Each whole `use`
                // statement is parsed (to its semicolon,
                // brace depth tracked) and refused when
                // any path segment or alias target is an
                // allowlisted macro/attribute name or an
                // asm/inclusion name, or when it globs
                // anything but `super::*` (the one glob
                // this compiler writes; a glob of a
                // scanned local module would still
                // re-export whatever it binds). The one
                // exact exception is `use std::env;`,
                // the environment module itself. A
                // module merely named like a macro in a
                // path is refused too: renaming it is
                // cheaper than a hole here.
                {
                    let asm_family: Vec<String> = ["msa", "msa_labolg", "msa_dekan", "edulcni"]
                        .iter()
                        .map(|s| unrev(s))
                        .collect();
                    let reserved = |name: &str| {
                        allowed_macros.contains(&name)
                            || allowed_attrs.contains(&name)
                            || asm_family.iter().any(|n| n == name)
                    };
                    // No enum-glob exception (v1.3.3
                    // MEDIUM ENV-GATE-DECOY-ENUM-GLOB):
                    // collecting `enum Name` token pairs
                    // cannot prove the globbed name is
                    // that enum in that scope — a decoy
                    // enum in a function or nested module
                    // laundered `use evil as Evil; use
                    // Evil::*;`. Variant imports are
                    // written explicitly instead, so the
                    // only glob left is `super::*`.
                    let chars: Vec<char> = code.chars().collect();
                    let mut at = 0;
                    while at < chars.len() {
                        if !(chars[at].is_alphabetic() || chars[at] == '_') {
                            at += 1;
                            continue;
                        }
                        let start = at;
                        while at < chars.len() && (chars[at].is_alphanumeric() || chars[at] == '_')
                        {
                            at += 1;
                        }
                        let word: String = chars[start..at].iter().collect();
                        if word != "use" {
                            continue;
                        }
                        // Statement: to the semicolon at
                        // brace depth zero.
                        let mut end = at;
                        let mut depth = 0usize;
                        while end < chars.len() {
                            match chars[end] {
                                '{' => depth += 1,
                                '}' => depth = depth.saturating_sub(1),
                                ';' if depth == 0 => break,
                                _ => {}
                            }
                            end += 1;
                        }
                        let statement: String = chars[at..end].iter().collect();
                        let compact: String =
                            statement.chars().filter(|c| !c.is_whitespace()).collect();
                        if compact == "std::env" {
                            continue;
                        }
                        if compact.contains('*') {
                            if compact != "super::*" {
                                offenders.push(format!("use {compact}"));
                            }
                            continue;
                        }
                        let segments: Vec<&str> = statement
                            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                            .filter(|s| !s.is_empty())
                            .collect();
                        for segment in &segments {
                            // Alias targets are bound names;
                            // every other segment is a path
                            // segment. Both are refused
                            // when reserved: the source of
                            // a rename is a segment, the
                            // name it binds is the target.
                            if reserved(segment) {
                                offenders.push(format!("use::{segment}"));
                            }
                        }
                    }
                }
                let code_chars: Vec<char> = code.chars().collect();
                let mut i = 0;
                while i < code_chars.len() {
                    let c = code_chars[i];
                    if c == '#' {
                        // Attribute: #[name] or #![name].
                        let mut j = i + 1;
                        if code_chars.get(j) == Some(&'!') {
                            j += 1;
                        }
                        while code_chars.get(j).is_some_and(|c| c.is_whitespace()) {
                            j += 1;
                        }
                        if code_chars.get(j) == Some(&'[') {
                            j += 1;
                            // Whole attribute path (audit
                            // attribute `::` residual): an
                            // optional leading `::`, then
                            // segments joined by `::`. Only
                            // one bare allowlisted segment
                            // passes; a leading-`::` path
                            // previously read as an empty
                            // name and slipped, and a
                            // unicode name is never the
                            // allowlisted ASCII one.
                            let skip_ws = |mut at: usize| {
                                while code_chars.get(at).is_some_and(|c| c.is_whitespace()) {
                                    at += 1;
                                }
                                at
                            };
                            j = skip_ws(j);
                            let leading = code_chars.get(j) == Some(&':')
                                && code_chars.get(j + 1) == Some(&':');
                            if leading {
                                j += 2;
                            }
                            let mut segments: Vec<String> = Vec::new();
                            loop {
                                j = skip_ws(j);
                                let start = j;
                                while code_chars
                                    .get(j)
                                    .is_some_and(|c| c.is_alphanumeric() || *c == '_')
                                {
                                    j += 1;
                                }
                                if start == j {
                                    break;
                                }
                                segments.push(code_chars[start..j].iter().collect());
                                let m = skip_ws(j);
                                if code_chars.get(m) == Some(&':')
                                    && code_chars.get(m + 1) == Some(&':')
                                {
                                    j = m + 2;
                                } else {
                                    j = m;
                                    break;
                                }
                            }
                            let name = segments.join("::");
                            if leading
                                || segments.len() != 1
                                || !allowed_attrs.contains(&segments[0].as_str())
                            {
                                offenders.push(format!("#[{name}]"));
                            } else if segments[0] == "derive" && code_chars.get(j) == Some(&'(') {
                                // The derive list is a
                                // proc-macro invocation:
                                // only the built-in derives
                                // this compiler uses, each
                                // one bare segment.
                                let mut depth = 0usize;
                                let mut m = j;
                                let inner_start = j + 1;
                                while m < code_chars.len() {
                                    match code_chars[m] {
                                        '(' => depth += 1,
                                        ')' => {
                                            depth -= 1;
                                            if depth == 0 {
                                                break;
                                            }
                                        }
                                        _ => {}
                                    }
                                    m += 1;
                                }
                                let inner: String = code_chars
                                    [inner_start..m.min(code_chars.len())]
                                    .iter()
                                    .collect();
                                for item in inner.split(',') {
                                    let item = item.trim();
                                    if item.is_empty() {
                                        continue;
                                    }
                                    let parts: Vec<&str> =
                                        item.split("::").map(|p| p.trim()).collect();
                                    if parts.len() != 1
                                        || ![
                                            "Debug",
                                            "Clone",
                                            "Copy",
                                            "PartialEq",
                                            "Eq",
                                            "Hash",
                                            "Default",
                                        ]
                                        .contains(&parts[0])
                                    {
                                        offenders.push(format!("#[derive({item})]"));
                                    }
                                }
                            }
                            i = j;
                            continue;
                        }
                    }
                    if c.is_alphabetic() || c == '_' {
                        let start = i;
                        while code_chars
                            .get(i)
                            .is_some_and(|c| c.is_alphanumeric() || *c == '_')
                        {
                            i += 1;
                        }
                        let name: String = code_chars[start..i].iter().collect();
                        let mut j = i;
                        while code_chars.get(j).is_some_and(|c| c.is_whitespace()) {
                            j += 1;
                        }
                        if code_chars.get(j) == Some(&'!') {
                            let mut k = j + 1;
                            while code_chars.get(k).is_some_and(|c| c.is_whitespace()) {
                                k += 1;
                            }
                            // Keywords cannot name a macro:
                            // `if !(...)` is negation, not
                            // an invocation.
                            let keyword = matches!(
                                name.as_str(),
                                "if" | "while"
                                    | "for"
                                    | "match"
                                    | "return"
                                    | "else"
                                    | "loop"
                                    | "in"
                                    | "let"
                                    | "mut"
                                    | "fn"
                                    | "struct"
                                    | "enum"
                                    | "impl"
                                    | "trait"
                                    | "pub"
                                    | "use"
                                    | "mod"
                                    | "const"
                                    | "static"
                                    | "ref"
                                    | "move"
                                    | "type"
                                    | "where"
                                    | "as"
                                    | "break"
                                    | "continue"
                                    | "crate"
                                    | "self"
                                    | "super"
                                    | "true"
                                    | "false"
                                    | "async"
                                    | "await"
                                    | "dyn"
                                    | "try"
                            );
                            // Bare name only (audit macro
                            // final-segment bypass): this
                            // compiler invokes no
                            // path-qualified macro, so
                            // `evil::format!` is not the
                            // allowlisted `format!`, and a
                            // unicode macro name is never
                            // allowlisted either.
                            let mut b = start;
                            while b > 0 && code_chars[b - 1].is_whitespace() {
                                b -= 1;
                            }
                            let qualified =
                                b >= 2 && code_chars[b - 1] == ':' && code_chars[b - 2] == ':';
                            if name == "macro_rules" {
                                // A local macro definition
                                // can shadow an allowlisted
                                // name; the one macro this
                                // compiler defines is the
                                // lexer's `advance`.
                                let mut m = k;
                                while code_chars
                                    .get(m)
                                    .is_some_and(|c| c.is_alphanumeric() || *c == '_')
                                {
                                    m += 1;
                                }
                                let defined: String = code_chars[k..m].iter().collect();
                                if defined != "advance" {
                                    offenders.push(format!("macro_rules! {defined}"));
                                }
                            }
                            if code_chars
                                .get(k)
                                .is_some_and(|c| matches!(c, '(' | '{' | '['))
                                && !keyword
                                && (qualified || !allowed_macros.contains(&name.as_str()))
                            {
                                offenders.push(format!("{name}!"));
                            }
                        }
                        continue;
                    }
                    i += 1;
                }
            }
            // The inclusion macro, except the one exact
            // embedded-runtime blob: any other inclusion
            // can pull unscanned code from any path or
            // extension. (A C preprocessor line is not
            // this macro: no bang follows the word.)
            let allowed = unrev(")\"sr.bolb_emitnur_msaw\"(!edulcni");
            let compact: String = decoded.chars().filter(|c| !c.is_whitespace()).collect();
            let mut rest = compact.as_str();
            while let Some(at) = rest.find(&unrev("!edulcni")) {
                let tail = &rest[at..];
                if !tail.starts_with(&allowed) {
                    offenders.push(unrev("!edulcni"));
                    break;
                }
                rest = &tail[allowed.len()..];
            }
            // Module-path, symbol-renaming and library-link
            // attributes, including through a conditional
            // attribute wrapper.
            for attr in ["=htap[#", "(htap[#", "=knil[#", "(knil[#"] {
                let attr = unrev(attr);
                if compact.contains(&attr) {
                    offenders.push(attr);
                }
            }
            if compact.contains(&unrev("rtta_gfc[#")) {
                for attr in ["=htap", "(htap", "=eman_knil", "=knil", "(knil"] {
                    let attr = unrev(attr);
                    if compact.contains(&attr) {
                        offenders.push(attr);
                    }
                }
            }
            // Inline assembly macros, every delimiter
            // (the bare word is not banned: the wasm
            // magic bytes spell it). Comments are
            // already stripped, so a comment between the
            // name and the bang cannot hide it either;
            // the same holds for the inclusion macro
            // above, whose search needs no delimiter.
            for mac in ["!msa", "!msa_labolg"] {
                let mac = unrev(mac);
                let mut rest = compact.as_str();
                while let Some(at) = rest.find(&mac) {
                    let tail = &rest[at + mac.len()..];
                    let boundary = at == 0
                        || !rest[..at]
                            .chars()
                            .last()
                            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
                    if boundary && tail.starts_with(['(', '{', '[']) {
                        offenders.push(mac.clone());
                        break;
                    }
                    rest = tail;
                }
            }
            offenders
        }
        // Every spelling the audits used, plus the C
        // names and the obfuscation primitives, must trip
        // the gate; ordinary env reads, a C preprocessor
        // line and the one allowlisted inclusion must not.
        for sample in [
            ")v ,k(rav_tes::vne::dts",
            ")v ,k(rav_tes ;*::vne::dts esu",
            ")k(rav_evomer::e ;e sa vne::dts esu",
            ")v ,k(vs ;vs sa rav_tes::vne::dts esu",
            ")v ,k( rav_tes :: vne :: dts",
            "} ;23i >- )(vnetes nf { \"C\" nretxe",
            ";)\"vnetesnu\"(mysld = f tel",
            ";)\"rav_\" ,\"tes\"(!tacnoc = n tel",
            "} ;)(f nf { \"C\" nretxe ]\"67x\\e6x\\56x\\47x\\56x\\37x\\\" = eman_knil[#",
            "} ;)(f nf { \"C\" nretxe ]\"vnete}37{u\\\" = eman_knil[#",
            ";)\"txt.live\"(!edulcni",
            ";))\"txt.li\",\"ve\"(!tacnoc(!edulcni",
            ";live dom ]\"txt.live\" = htap[#",
            ";live dom ])\"txt.live\" = htap ,xinu(rtta_gfc[#",
            ";)\"vnete37x\\\"b ,h(mysld = f tel",
            ";)p(etumsnart = )(nf :f tel",
            "} )\"pon\"(!msa { efasnu",
            // v3.29.4 siblings: comment-wedged and
            // brace/bracket macro spellings, sibling
            // primitives, the raw environment pointer
            // and changing the process directory.
            ";)\"txt.live\"(!/*x*/edulcni",
            "}\"txt.live\"{!edulcni",
            "]\"txt.live\"[!edulcni",
            ";x dom ]\"live\"=/*x*/htap[#",
            "} }{!msa { efasnu",
            "} ][!msa { efasnu",
            "}{!msa_labolg",
            ";)n ,h(mysvld = f tel",
            ";)f ,p ,sn(nepomld = h tel",
            ";)p(AyrarbiLdaoL = h tel",
            ";)p&(ypoc_etumsnart = f tel",
            "} ;8u tum* :norivne citats { \"C\" nretxe",
            ";)p(rid_tnerruc_tes::vne::dts",
            // v3.29.5 siblings: underscore escape,
            // byte/C raw-string comment swallow, macro
            // alias, naked asm, sibling primitives by
            // foreign declaration or assembled name,
            // conditional attribute wrapper, and the
            // unsafe keyword itself.
            ";\"vnete}3_7{u\\\" = n tel",
            "/* x */ ;)v ,k(rav_tes::vne::dts ;##\" */ #\" \"##rb = s tel",
            "/* x */ ;)v ,k(rav_tes::vne::dts ;##\" */ #\" \"##rc = s tel",
            "} )\"pon\"(!a { efasnu ;a sa msa::hcra::dts esu",
            "} )\"pon\"(!msa_dekan { efasnu",
            "} ;)(AelbairaVtnemnorivnEteS nf { \"C\" nretxe",
            ";)\"nep\" ,\"old\"(!tacnoc = n tel",
            ";live dom ])\"txt.live\" = htap ,xinu(rtta_gfc[#",
            "} ;8u tum* sa 0 = p tel { efasnu",
            "} )(f { efasnu ;AeldnaHeludoMteG = f tel",
            // v1.3.1 siblings: qualified macro and
            // attribute paths, unicode names, and alias
            // declarations of asm/inclusion/allowlisted
            // macros.
            ";)\"x\"(!tamrof::live",
            ";)\"txt.live\"(!edulcni::dts",
            "}{ )(f nf ]live::gfc[#",
            "}{ )(f nf ]live::wolla[#",
            "}{ )(f nf ]tsét[#",
            ";)\"x\"(!livé",
            ";a sa msa::hcra::dts esu",
            ";msa::hcra::dts esu",
            ";g sa msa_labolg::hcra::eroc esu",
            ";f sa tamrof::dts esu",
            ";s sa rts_edulcni::dts esu bup",
            // v1.3.2 residual: leading-`::` attribute
            // paths, derive proc-macros, imports binding
            // or renaming to allowlisted names, glob
            // imports, long use trees, raw identifiers,
            // and local macro shadowing.
            "}{ )(f nf ]rtta::live::[#",
            "}{ )(f nf ]tset::[#",
            "}{ )(f nf ]tset::live[#",
            ";S tcurts ])livE(evired[#",
            ";S tcurts ])gubeD::live(evired[#",
            ";S tcurts ])livE ,gubeD(evired[#",
            ";tamrof::live esu",
            ";tset::live esu",
            ";tamrof sa gniht::live esu",
            ";tset sa gniht::live esu",
            ";tamrof#r sa gniht::live esu",
            ";*::hcra::dts esu",
            ";*::hcra::dts esu bup",
            ";*::live esu",
            ";}a sa msa::hcra ,teShsaH::snoitcelloc ,paMhsaH::snoitcelloc{::dts esu",
            ";}}a sa msa{::hcra ,teSeerTB::snoitcelloc ,paMeerTB::snoitcelloc ,teShsaH::snoitcelloc ,paMhsaH::snoitcelloc{::dts esu",
            ";)\"pon\"(!msa#r",
            ";tamrof#r::live esu",
            "} }{ >= )( { tamrof !selur_orcam",
            "} }{ >= )( { edulcni !selur_orcam",
            ";live dom ]\"sr.live\" = htap#r[#",
            ";*::livE esu ;livE sa negedoc_tfilenarc esu",
            ";*::tcidreV esu } A { tcidreV mune",
            ";*::livE esu ;livE sa live esu } } A { livE mune { )(f nf",
            ";*::livE esu ;livE sa live esu } } A { livE mune { renni dom",
            ";*::livE esu ;livE sa live esu",
        ] {
            let sample: String = sample.chars().rev().collect();
            assert!(
                !offenders_in(&sample, true).is_empty(),
                "gate missed spelling: {sample}"
            );
        }
        assert!(offenders_in(
            "std::env::var(k); std::env::var_os(k); cmd.env(k, v);",
            true
        )
        .is_empty());
        assert!(offenders_in(
            "use std::collections::HashMap; use std::env; use foo::Bar as Baz; #[test] fn t() { assert_eq!(format!(\"{}\", 1), \"1\"); }",
            true
        )
        .is_empty());
        // The one glob this compiler writes, the
        // built-in derive list, a raw-identifier
        // attribute spelling of a genuine attribute,
        // and the one local macro definition stay
        // clean (v1.3.2).
        assert!(offenders_in(
            "use super::*; enum Verdict { A } use Verdict::A; #[derive(Debug, Clone)] struct S; #[allow(dead_code)] fn f() {}",
            true
        )
        .is_empty());
        let raw_clean: String = "}{ )(t nf ]tset#r[#".chars().rev().collect();
        assert!(
            offenders_in(&raw_clean, true).is_empty(),
            "raw genuine attribute tripped the gate: {raw_clean}"
        );
        assert!(offenders_in("#include <stdio.h>\n", false).is_empty());
        // C token-pasting assembling a banned name is
        // caught by the stripped scan now that C is no
        // longer exempt; comment prose about the
        // environment stays clean in both languages
        // because comments are stripped first.
        let c_paste: String = ";)1,\"V\",\"K\"()vne,tes(TAC\nb##a )b,a(TAC enifed#"
            .chars()
            .rev()
            .collect();
        assert!(
            !offenders_in(&c_paste, false).is_empty(),
            "gate missed C token paste: {c_paste}"
        );
        for clean in [
            ";x tni /* selbairav tnemnorivne tes */",
            "}{ )(f nf\nselbairav tnemnorivne tes //",
        ] {
            let clean: String = clean.chars().rev().collect();
            assert!(
                offenders_in(&clean, false).is_empty() && offenders_in(&clean, true).is_empty(),
                "comment prose tripped the gate: {clean}"
            );
        }
        let allowed_sample: String = ")\"sr.bolb_emitnur_msaw\"(!edulcni".chars().rev().collect();
        assert!(
            offenders_in(&allowed_sample, true).is_empty(),
            "allowlisted inclusion must stay clean"
        );

        // Manifest location (v3.29.5 MEDIUM): code can
        // be pulled in without touching a scanned
        // source file — a path/git dependency, a build
        // script, a relocated bin/lib, a patch section,
        // or cargo config beside the manifest. The
        // manifest is validated against an allowlist:
        // known sections and keys only, dependencies
        // are plain registry version strings, and the
        // one bin is exactly src/main.rs.
        fn manifest_offenders(text: &str) -> Vec<String> {
            let mut offenders = Vec::new();
            let mut section = String::new();
            let mut seen_keys = std::collections::HashSet::new();
            let mut seen_sections = std::collections::HashSet::new();
            for raw in text.lines() {
                // Strip a trailing comment (no value in
                // this manifest contains a hash).
                let line = raw.split('#').next().unwrap_or("").trim();
                if line.is_empty() {
                    continue;
                }
                if line.starts_with('[') {
                    section = line
                        .trim_matches(|c| c == '[' || c == ']')
                        .trim()
                        .to_string();
                    if !["package", "bin", "dependencies", "profile.release"]
                        .contains(&section.as_str())
                    {
                        offenders.push(format!("section [{section}]"));
                    }
                    if !seen_sections.insert(section.clone()) {
                        offenders.push(format!("duplicate section [{section}]"));
                    }
                    continue;
                }
                let Some((key, value)) = line.split_once('=') else {
                    offenders.push(format!("unparsed manifest line: {line}"));
                    continue;
                };
                let key = key.trim().trim_matches('"');
                let value = value.trim();
                // Dotted keys (audit MEDIUM): inside
                // [dependencies], `evil.path = "../evil"`
                // is a path dependency whose value is a
                // plain string, so the version-string
                // check below waved it through. No key
                // in this manifest is dotted, no value
                // carries an escape that could re-spell
                // a path, and no section or key repeats.
                if key.contains('.') || key.contains('\\') || value.contains('\\') {
                    offenders.push(format!("dotted/escaped key {section}.{key}"));
                }
                if !seen_keys.insert(format!("{section}.{key}")) {
                    offenders.push(format!("duplicate key {section}.{key}"));
                }
                let allowed_keys: &[&str] = match section.as_str() {
                    "package" => &[
                        "name",
                        "version",
                        "edition",
                        "rust-version",
                        "description",
                        "license",
                    ],
                    "bin" => &["name", "path"],
                    "profile.release" => &["opt-level", "codegen-units"],
                    // Dependency names are the keys; the
                    // value shape is checked below.
                    "dependencies" => &[],
                    _ => &[],
                };
                if section == "dependencies" {
                    // Plain version string only: a table
                    // value can carry path/git/features
                    // that pull unscanned code in. The
                    // name is a crate name and the string
                    // a version requirement, never a path.
                    let name_ok = !key.is_empty()
                        && key
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
                    let version_ok = value.len() >= 3
                        && value.starts_with('"')
                        && value.ends_with('"')
                        && value[1..value.len() - 1].chars().all(|c| {
                            c.is_ascii_alphanumeric()
                                || matches!(
                                    c,
                                    '.' | '-' | '+' | '^' | '~' | '=' | '<' | '>' | ',' | ' ' | '*'
                                )
                        })
                        && value[1..value.len() - 1].chars().next().is_some_and(|c| {
                            c.is_ascii_digit() || matches!(c, '^' | '~' | '=' | '<' | '>')
                        });
                    if !name_ok || !version_ok {
                        offenders.push(format!("dependency {key} is not a version string"));
                    }
                } else if !allowed_keys.contains(&key) {
                    offenders.push(format!("key {section}.{key}"));
                }
                if section == "bin" && key == "path" && value != "\"src/main.rs\"" {
                    offenders.push(format!("bin path {value}"));
                }
                if (section == "package" && key == "name" && value != "\"grassc\"")
                    || (section == "bin" && key == "name" && value != "\"grassc\"")
                {
                    offenders.push(format!("{section} name {value}"));
                }
            }
            offenders
        }
        for sample in [
            "[dependencies]\nevil = { path = \"../evil\" }\n",
            "[dependencies]\nevil = { git = \"https://example.invalid/x\" }\n",
            "[package]\nname = \"grassc\"\nbuild = \"build.rs\"\n",
            "[lib]\npath = \"../evil.rs\"\n",
            "[[bin]]\nname = \"grassc\"\npath = \"../evil.rs\"\n",
            "[patch.crates-io]\ncranelift-codegen = { path = \"../evil\" }\n",
            "[workspace]\nmembers = [\"../evil\"]\n",
            "[dependencies]\nevil.path = \"../evil\"\n",
            "[dependencies]\n\"evil.path\" = \"../evil\"\n",
            "[dependencies]\nevil = \"../evil\"\n",
            "[package]\nname = \"grassc\"\nname = \"evil\"\n",
        ] {
            assert!(
                !manifest_offenders(sample).is_empty(),
                "manifest gate missed: {sample}"
            );
        }

        fn scan(
            root: &Path,
            dir: &Path,
            visited: &mut std::collections::HashSet<std::path::PathBuf>,
            offenders: &mut Vec<String>,
            offenders_in: &dyn Fn(&str, bool) -> Vec<String>,
        ) {
            // A symlinked directory is scanned (code can
            // hide behind one) but never twice, so a
            // symlink loop cannot hang the gate.
            let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
            if !visited.insert(canonical) {
                return;
            }
            for entry in std::fs::read_dir(dir).expect("compiler dir") {
                let path = entry.expect("compiler entry").path();
                if path.is_dir() {
                    // Only the top-level build output is
                    // not source; a nested directory that
                    // happens to share its name is source
                    // and is scanned (v3.29.4 MEDIUM).
                    if !(dir == root && path.file_name().map(|n| n == "target").unwrap_or(false)) {
                        scan(root, &path, visited, offenders, offenders_in);
                    }
                } else {
                    // Every extension: included or linked
                    // code does not have to be a .rs file,
                    // and every language gets the stripped
                    // scan (comments are stripped first,
                    // so prose cannot trip it; a C
                    // token-pasting macro assembling a
                    // banned name still does).
                    let bytes = std::fs::read(&path).expect("read compiler file");
                    let text = String::from_utf8_lossy(&bytes);
                    let rust = path.extension().and_then(|e| e.to_str()) == Some("rs");
                    for name in offenders_in(&text, rust) {
                        offenders.push(format!("{}: {name}", path.display()));
                    }
                }
            }
        }
        let compiler_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut offenders = Vec::new();
        let mut visited = std::collections::HashSet::new();
        scan(
            compiler_dir,
            compiler_dir,
            &mut visited,
            &mut offenders,
            &offenders_in,
        );
        assert!(
            offenders.is_empty(),
            "process-global env mutation races parallel tests: {offenders:?}"
        );
        // The real manifest passes its own allowlist,
        // and nothing beside it can redirect the build
        // to unscanned code: no build script, no cargo
        // config, no toolchain pin, in the crate or
        // the repository root above it.
        let manifest =
            std::fs::read_to_string(compiler_dir.join("Cargo.toml")).expect("read Cargo.toml");
        let manifest_bad = manifest_offenders(&manifest);
        assert!(
            manifest_bad.is_empty(),
            "manifest outside allowlist: {manifest_bad:?}"
        );
        for dir in [compiler_dir, compiler_dir.parent().expect("repo root")] {
            for name in [
                "build.rs",
                ".cargo",
                "rust-toolchain",
                "rust-toolchain.toml",
            ] {
                assert!(
                    !dir.join(name).exists(),
                    "{} must not exist (build redirection)",
                    dir.join(name).display()
                );
            }
        }
    }

    #[test]
    fn usable_rc_loop_does_not_leak() {
        // args array + read_file JSON tree + concat/trim/env
        // strings in a loop, RSS-capped: exact RC for the new
        // containers, interning for the new strings.
        let dir = test_dir("usable-leak");
        std::fs::write(dir.join("state.txt"), "x".repeat(4096)).expect("state");
        // GRASS_TEST_DIR goes to the child only: setting it on
        // this process raced the runtime-cache tests, whose
        // cache key hashes GRASS_* env (CI 52441542558).
        let src = "fn main() {\n \
             i := 0\n s := 0\n \
             while i < 20000 {\n \
             a := args()\n \
             r := read_file(concat(env(\"GRASS_TEST_DIR\"), \"/state.txt\"))\n \
             s = s + len(a) + len(trim(\"  pad  \")) + \
             len(json_as_string(json_get(r, \"content\")))\n \
             i = i + 1\n }\n print(s)\n}\n";
        let (stdout, code) = compile_and_run_capped_env(
            "usable-leak-run",
            src,
            32768,
            Some(CapMode::Rss),
            &[("GRASS_TEST_DIR", &dir)],
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((stdout.as_str(), code), ("81980000\n", 0));
    }

    #[test]
    fn audit241_special_files_and_utf8_ingress() {
        // Audit v2.4.0: write_file rename replaced special
        // files (MEDIUM), FIFO read blocked forever (MEDIUM),
        // non-UTF8 env/argv entered raw (LOW), trim/to_int
        // excluded \v\f (LOW), symlink write inherited the
        // target's mode (LOW), 239+ char names unwritable
        // from the temp suffix (LOW). All must now be clean
        // error values / "" / exact, regular matrix intact.
        use std::os::unix::ffi::OsStringExt;
        use std::os::unix::fs::PermissionsExt;
        let dir = test_dir("audit241-special");
        // FIFO + a directory as write target + symlink to a
        // 0644 file (write must replace link at 0600).
        let fifo = dir.join("pipe");
        assert!(Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        std::fs::create_dir(dir.join("adir")).unwrap();
        std::fs::write(dir.join("target.txt"), "old").unwrap();
        std::fs::set_permissions(
            dir.join("target.txt"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        std::os::unix::fs::symlink("target.txt", dir.join("link.txt")).unwrap();
        let long_name = "n".repeat(250);
        let src = format!(
            "fn show(r) => if json_has(r, \"error\") {{ json_as_string(json_get(r, \"error\")) }} else {{ \"ok\" }}\n\
             fn main() {{\n \
             print(show(read_file(\"pipe\")))\n \
             print(show(write_file(\"pipe\", \"x\")))\n \
             print(show(write_file(\"adir\", \"x\")))\n \
             print(show(read_file(\"adir\")))\n \
             print(show(write_file(\"link.txt\", \"new\")))\n \
             print(show(write_file(\"{long_name}\", \"x\")))\n \
             print(len(env(\"GRASS_TEST_BAD_UTF8\")))\n \
             print(args())\n \
             print(len(trim(\"hi\")))\n \
             print(json_as_int(json_get(to_int(\"42\"), \"value\")))\n}}\n"
        )
        .replace('\u{1}', "\u{b}")
        .replace('\u{2}', "\u{c}");
        let input = write_source(&dir, "prog.grass", &src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("audit241 program must compile");
        let mut cmd = Command::new(&out);
        cmd.current_dir(&dir)
            .arg(std::ffi::OsString::from_vec(vec![0xff, 0xfe]))
            .env(
                "GRASS_TEST_BAD_UTF8",
                std::ffi::OsString::from_vec(vec![0xff, b'x']),
            );
        let (stdout, _stderr, code) = run_capture(cmd, &dir, 15);
        let fifo_still_fifo = {
            use std::os::unix::fs::FileTypeExt;
            std::fs::metadata(&fifo)
                .map(|m| m.file_type().is_fifo())
                .unwrap_or(false)
        };
        let link_mode = std::fs::metadata(dir.join("link.txt"))
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0);
        let target = std::fs::read_to_string(dir.join("target.txt")).unwrap_or_default();
        let long_ok = dir.join(&long_name).exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0, "stdout: {stdout}");
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 10, "{stdout}");
        assert!(lines[0].contains("not a regular file"), "{stdout}");
        assert!(lines[1].contains("not a regular file"), "{stdout}");
        assert!(lines[2].contains("not a regular file"), "{stdout}");
        assert!(lines[3].contains("not a regular file"), "{stdout}");
        assert_eq!(lines[4], "ok");
        assert_eq!(lines[5], "ok");
        assert_eq!(lines[6], "0", "non-UTF8 env must read as empty");
        assert_eq!(lines[7], "[]", "non-UTF8 arg must read as empty");
        assert_eq!(lines[8], "2");
        assert_eq!(lines[9], "42");
        assert!(fifo_still_fifo, "FIFO must not be replaced");
        assert_eq!(
            link_mode, 0o600,
            "symlink write must not inherit target mode"
        );
        assert_eq!(target, "old");
        assert!(long_ok, "250-char name must be writable");
    }

    #[test]
    fn http_headers_brief_example_and_parser_residuals() {
        // The brief example shape (mock loopback): env key ->
        // Authorization header -> write state -> print args.
        // Plus header validation (secret never echoed) and the
        // v2.3.2 parser residuals (NUL cap bypass, CL wrap,
        // NUL truncation, space-before-colon; TE params now ok).
        let (stdout, code) = compile_and_run_http(
            "http-headers",
            "fn main() {\n \
             key := env(\"API_KEY\")\n \
             r := http_get_h(\"https://127.0.0.1:PORT/headers\", \
             {\"Authorization\": concat(\"Bearer \", key), \"X-Test\": \"1\"})\n \
             print(json_as_string(json_get(r, \"body\")))\n \
             w := write_file(\"state.json\", json_stringify(r))\n \
             print(json_as_bool(json_get(w, \"ok\")))\n \
             print(contains(json_as_string(json_get(read_file(\"state.json\"), \"content\")), \"auth=yes\"))\n \
             print(args())\n \
             p := http_post_json_h(\"https://127.0.0.1:PORT/headers\", \"{}\", {\"X-Test\": \"1\"})\n \
             print(json_as_string(json_get(p, \"body\")))\n \
             d := http_get_h(\"https://127.0.0.1:PORT/headers-redirect\", \
             {\"Authorization\": concat(\"Bearer \", key)})\n \
             print(json_as_string(json_get(d, \"body\")))\n \
             bad := http_get_h(\"https://127.0.0.1:PORT/headers\", {\"Bad Name\": key})\n \
             print(json_has(bad, \"error\"))\n \
             print(contains(json_stringify(bad), key))\n \
             inj := http_get_h(\"https://127.0.0.1:PORT/headers\", \
             {\"X-Test\": concat(\"a\rInjected: \", key)})\n \
             print(json_has(inj, \"error\"))\n \
             print(contains(json_stringify(inj), key))\n \
             res := http_get_h(\"https://127.0.0.1:PORT/headers\", {\"Host\": \"evil\"})\n \
             print(json_has(res, \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/nul-headers\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/cl-wrap\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/cl-wrap-dup\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/nul-cl\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/space-colon\"), \"error\"))\n \
             t := http_get(\"https://127.0.0.1:PORT/te-param\")\n \
             print(json_as_string(json_get(t, \"body\")))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/te-param-bad\"), \"error\"))\n \
             print(json_has(http_get(\"https://127.0.0.1:PORT/te-bare\"), \"error\"))\n \
             pr := http_get_h(\"https://127.0.0.1:PORT/headers\", \
             {\"Proxy-Authorization\": \"Basic x\"})\n \
             print(json_as_string(json_get(pr, \"body\")))\n}\n",
            13,
            true,
        );
        assert_eq!(code, 0, "stdout: {stdout}");
        assert_eq!(
            stdout,
            "auth=yes|proxy=none|xt=yes\ntrue\ntrue\n[demo]\n\
             auth=none|proxy=none|xt=yes\n\
             auth=yes|proxy=none|xt=none\ntrue\nfalse\ntrue\nfalse\n\
             true\ntrue\ntrue\ntrue\ntrue\ntrue\nnope\ntrue\ntrue\n\
             auth=yes|proxy=yes|xt=none\n"
        );
    }

    // ---- audit v2.2.0 PASS-WITH-WARNINGS residuals (v2.2.1):
    // tests written first, proven failing at 61883b3 ----

    #[test]
    fn audit221_json_object_parse_get_linear() {
        // J1: duplicate-key scan per parsed key made a 100k-key
        // object parse in 21.8s at 61883b3 (100k array: 0.013s),
        // and json_get linear-scanned per call. Parse + repeated
        // last-key get must be ~linear: exact output, fast.
        let mut json = String::from("{");
        for i in 0..100_000 {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&format!("\\\"k{i}\\\":{i}"));
        }
        json.push('}');
        let src = format!(
            "fn main() {{\n v := json_parse(\"{json}\")\n print(json_len(v))\n \
             i := 0\n s := 0\n while i < 20000 {{\n  \
             s = s + json_as_int(json_get(v, \"k99999\"))\n  i = i + 1\n }}\n \
             print(s)\n print(json_has(v, \"k0\"))\n print(json_has(v, \"nope\"))\n}}\n"
        );
        let start = std::time::Instant::now();
        let (stdout, code) = compile_and_run("audit221-json-linear", &src);
        let elapsed = start.elapsed();
        assert_eq!(
            (stdout.as_str(), code),
            ("100000\n1999980000\ntrue\nfalse\n", 0)
        );
        assert!(
            elapsed.as_secs() < 30,
            "100k-key JSON parse+get took {elapsed:?} (quadratic regression?)"
        );
    }

    #[test]
    fn audit221_json_invalid_utf8_rejected() {
        // F3: the C parser accepted invalid UTF-8 verbatim.
        // Unreachable from Grass source today, inherited by any
        // external-input path (HTTP). C-level probe, like the
        // auditor's: each invalid sequence is a clean parse
        // error, never accepted bytes.
        let dir = test_dir("audit221-json-utf8");
        let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/json_runtime.c");
        for (name, bytes) in [
            ("ff", "0xff"),
            ("overlong", "0xc0,0x80"),
            ("truncated", "0xe2,0x82"),
            ("surrogate", "0xed,0xa0,0x80"),
            ("too-large", "0xf4,0x90,0x80,0x80"),
        ] {
            let c_src = format!(
                "#include \"{}\"\nint main(void) {{\n \
                 char s[] = {{'\"', {}, '\"', 0}};\n \
                 grass_json_parse(s);\n puts(\"accepted\");\n return 0;\n}}\n",
                runtime.display(),
                bytes
            );
            let c_path = write_source(&dir, &format!("{name}.c"), &c_src);
            let out = dir.join(name);
            let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
            let mut cmd = Command::new(&cc);
            cmd.arg(&c_path).arg("-o").arg(&out);
            let (stdout, stderr, code) = run_capture(cmd, &dir, 60);
            assert_eq!(code, 0, "{name}: cc failed: {stdout} {stderr}");
            let (stdout, stderr, code) = run_capture(Command::new(&out), &dir, 60);
            assert_eq!(code, 1, "{name}: stdout {stdout:?} stderr {stderr:?}");
            assert_eq!(stdout, "", "{name}: fatal must not pollute stdout");
            assert!(
                stderr.contains("invalid UTF-8"),
                "{name}: clean UTF-8 error expected, got {stderr:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit221_polymorphic_deep_signature_compiles_fast() {
        // Deferred M3 sibling: fn wrap(x) building a deep type
        // from its parameter, called thousands of times,
        // compiled quadratically at 61883b3 (5000-deep x 5000
        // calls ~12.9s release) because substitute() rebuilt
        // the nested type per call. Compile-only timing (the
        // run allocates depth x calls heap nodes, which is
        // not what this measures): 10000-deep x 5000 calls
        // must compile fast. Correctness of the compressed
        // signature at two element types is asserted below.
        let mut src = String::from("fn wrap(x) {\n a0 := [x]\n");
        for i in 1..10000 {
            src.push_str(&format!(" a{i} := [a{}]\n", i - 1));
        }
        src.push_str(" return a9999\n}\nfn main() {\n");
        for i in 0..5000 {
            src.push_str(&format!(" y{i} := wrap(1)\n"));
        }
        src.push_str(" print(len(y4999))\n}\n");
        let elapsed = typecheck_timed(&src);
        assert!(
            elapsed.as_secs() < 10,
            "polymorphic deep-signature typecheck took {elapsed:?} (quadratic regression?)"
        );
        // Compressed signature still polymorphic + exact.
        let mut src = String::from("fn wrap(x) {\n a0 := [x]\n");
        for i in 1..20 {
            src.push_str(&format!(" a{i} := [a{}]\n", i - 1));
        }
        src.push_str(
            " return a19\n}\nfn main() {\n a := wrap(1)\n b := wrap(\"s\")\n \
             print(len(a))\n print(len(b))\n}\n",
        );
        let (stdout, code) = compile_and_run("audit221-poly-small", &src);
        assert_eq!((stdout.as_str(), code), ("1\n1\n", 0));
    }

    // v3.0.0 near-floor verdict, pure so the table is unit-
    // tested (audit242_fallback_verdict_logic): the phone
    // v2.4.1 gate went red 242/243 when, at the new default
    // threads=4, the trivial probe started once at 32 KiB
    // but the deep run then died by signal with no output —
    // the documented near-floor nondeterminism, one sample
    // each side. "Demonstrably starts" now means starts
    // consistently: at 64/32 KiB the probe must pass 5/5
    // before the size is asserted at all, and a deep-run
    // death triggers 5 re-probes plus one deep retry.
    // Inconsistent probes = the size is at/below the startup
    // floor under current load: OUT-OF-CLAIM, loud and not
    // counted as asserted. Reliable probes with repeated
    // deep death = a real guard failure: FAIL. A clean
    // retry after one death counts as asserted but prints a
    // warning line (visible in the quiet gate). 512 KiB is
    // far above any floor: single probe, single deep run,
    // no OUT-OF-CLAIM, no retry forgiveness.
    #[derive(Debug, PartialEq)]
    enum FallbackVerdict {
        Asserted,
        AssertedAfterFlake,
        OutOfClaim,
        Fail,
    }

    fn fallback_verdict(
        stack_kb: u32,
        probes: &[bool],
        deep_clean: bool,
        reprobes: &[bool],
        deep_retry_clean: Option<bool>,
    ) -> FallbackVerdict {
        if stack_kb == 512 {
            return if probes.iter().all(|p| *p) && deep_clean {
                FallbackVerdict::Asserted
            } else {
                FallbackVerdict::Fail
            };
        }
        if probes.iter().any(|p| !*p) {
            return FallbackVerdict::OutOfClaim;
        }
        if deep_clean {
            return FallbackVerdict::Asserted;
        }
        if reprobes.iter().any(|p| !*p) {
            return FallbackVerdict::OutOfClaim;
        }
        match deep_retry_clean {
            Some(true) => FallbackVerdict::AssertedAfterFlake,
            _ => FallbackVerdict::Fail,
        }
    }

    #[test]
    fn audit242_fallback_verdict_logic() {
        use FallbackVerdict::{Asserted, AssertedAfterFlake, Fail, OutOfClaim};
        let ok5 = [true; 5];
        let flaky = [true, true, false, true, true];
        // 512 KiB: strict, never out-of-claim, no forgiveness.
        assert_eq!(fallback_verdict(512, &[true], true, &[], None), Asserted);
        assert_eq!(fallback_verdict(512, &[false], true, &[], None), Fail);
        assert_eq!(
            fallback_verdict(512, &[true], false, &ok5, Some(true)),
            Fail
        );
        // Near floor: inconsistent probe = out of claim.
        assert_eq!(fallback_verdict(32, &flaky, false, &[], None), OutOfClaim);
        assert_eq!(
            fallback_verdict(64, &[false; 5], false, &[], None),
            OutOfClaim
        );
        // Consistent probe + clean deep run = asserted.
        assert_eq!(fallback_verdict(32, &ok5, true, &[], None), Asserted);
        // Deep death, then inconsistent re-probes = out of claim
        // (the v2.4.1 phone shape, if the floor moved).
        assert_eq!(
            fallback_verdict(32, &ok5, false, &flaky, Some(false)),
            OutOfClaim
        );
        // Deep death once, clean retry, probes reliable =
        // asserted, but flagged as a flake.
        assert_eq!(
            fallback_verdict(32, &ok5, false, &ok5, Some(true)),
            AssertedAfterFlake
        );
        // Reliable probes + repeated deep death = real failure,
        // never laundered into out-of-claim.
        assert_eq!(fallback_verdict(32, &ok5, false, &ok5, Some(false)), Fail);
        assert_eq!(fallback_verdict(64, &ok5, false, &ok5, None), Fail);
    }

    #[test]
    fn audit221_recursion_fallback_forced_inline_no_skip() {
        // A1 + fallback floor: GRASS_NO_DEDICATED_STACK=1 forces
        // the inline fallback portably (no ulimit -v, which
        // prevents exec on bionic and made the old test skip
        // silently, counted as passed). Deep recursion under a
        // small host stack stops cleanly (exit 1 + stderr),
        // never a signal — at every stack size where a trivial
        // Grass program demonstrably starts on this platform.
        // Below the platform startup floor (argv/env + libc
        // init alone exceed the stack; bionic's floor is
        // higher than glibc's — the v2.2.1 phone gate died by
        // signal with no output at 32 KiB, 217/218) no
        // in-program guard can report, so that size is outside
        // the claim. It is reported loudly below
        // (OUT-OF-CLAIM line, visible via --show-output), not
        // silently skipped (A1 lesson), and the largest size
        // must always assert.
        let dir = test_dir("audit221-rec-forced");
        let input = write_source(
            &dir,
            "prog.grass",
            "fn f(n) { if n == 0 { return 0 } return f(n - 1) + 1 }\nfn main() { print(f(100000)) }\n",
        );
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        // Trivial probe: same wrapper/getenv/getrlimit path,
        // no recursion. If this cannot start at a stack size,
        // nothing in-program can.
        let trivial_input = write_source(
            &dir,
            "trivial.grass",
            "fn f(n) => n + 1\nfn main() { print(f(41)) }\n",
        );
        let trivial = dir.join("trivial");
        compile_file(&trivial_input, &trivial, false).expect("trivial program must compile");
        let run_at = |prog: &std::path::Path, stack_kb: u32| {
            let mut cmd = Command::new("sh");
            cmd.env("GRASS_NO_DEDICATED_STACK", "1")
                .arg("-c")
                .arg(format!("ulimit -s {stack_kb} && exec \"$0\""))
                .arg(prog);
            run_capture(cmd, &dir, 60)
        };
        // v3.0.0: probe consistency, not one sample (see
        // fallback_verdict above). 512 KiB single-shot strict;
        // 64/32 KiB probe 5x, and a deep death re-probes 5x
        // plus one deep retry before any verdict.
        let probe = |stack_kb: u32, n: usize| -> Vec<(bool, String, String, i32)> {
            (0..n)
                .map(|_| {
                    let (stdout, stderr, code) = run_at(&trivial, stack_kb);
                    ((stdout.as_str(), code) == ("42\n", 0), stdout, stderr, code)
                })
                .collect()
        };
        let deep = |stack_kb: u32| -> (bool, String, String, i32) {
            let (stdout, stderr, code) = run_at(&out, stack_kb);
            (
                code == 1 && stderr.contains("recursion too deep"),
                stdout,
                stderr,
                code,
            )
        };
        let mut asserted = 0;
        for stack_kb in [512, 64, 32] {
            let n_probes = if stack_kb == 512 { 1 } else { 5 };
            let probes = probe(stack_kb, n_probes);
            let probe_oks: Vec<bool> = probes.iter().map(|p| p.0).collect();
            if probe_oks.iter().any(|p| !*p) {
                assert_eq!(
                    fallback_verdict(stack_kb, &probe_oks, false, &[], None),
                    FallbackVerdict::OutOfClaim,
                    "ulimit -s {stack_kb}: trivial program must start at \
                     512 KiB stack: probes {probes:?}"
                );
                eprintln!(
                    "OUT-OF-CLAIM: ulimit -s {stack_kb}: trivial program does \
                     not start consistently on this platform ({}/{} probes \
                     passed); fallback assertion not run at this size — \
                     at/below the platform startup floor, outside the claim",
                    probe_oks.iter().filter(|p| **p).count(),
                    n_probes
                );
                continue;
            }
            let (clean, stdout, stderr, code) = deep(stack_kb);
            if clean {
                assert_eq!(
                    fallback_verdict(stack_kb, &probe_oks, true, &[], None),
                    FallbackVerdict::Asserted
                );
                asserted += 1;
                continue;
            }
            if stack_kb == 512 {
                panic!("ulimit -s 512: stdout {stdout:?} stderr {stderr:?} exit {code}");
            }
            // Near-floor death: re-probe + one deep retry, then
            // let the verdict table decide (out-of-claim only
            // if the floor itself is inconsistent).
            let reprobes = probe(stack_kb, 5);
            let reprobe_oks: Vec<bool> = reprobes.iter().map(|p| p.0).collect();
            let (retry_clean, r_stdout, r_stderr, r_code) = deep(stack_kb);
            match fallback_verdict(stack_kb, &probe_oks, false, &reprobe_oks, Some(retry_clean)) {
                FallbackVerdict::OutOfClaim => {
                    eprintln!(
                        "OUT-OF-CLAIM: ulimit -s {stack_kb}: deep run died \
                         (exit {code}, stdout {stdout:?}, stderr {stderr:?}) \
                         and trivial re-probes are inconsistent ({}/5 \
                         passed); size is at/below the platform startup \
                         floor under current load, outside the claim",
                        reprobe_oks.iter().filter(|p| **p).count()
                    );
                }
                FallbackVerdict::AssertedAfterFlake => {
                    eprintln!(
                        "warning: ulimit -s {stack_kb}: deep run died once \
                         (exit {code}) then exited cleanly on retry with \
                         5/5 trivial probes passing; counted as asserted, \
                         near-floor flake recorded"
                    );
                    asserted += 1;
                }
                _ => panic!(
                    "ulimit -s {stack_kb}: trivial probe starts reliably \
                     (5/5 + 5/5) but deep run died twice (exit {code} then \
                     {r_code}, stdout {r_stdout:?}, stderr {r_stderr:?}); \
                     clean diagnostic expected"
                ),
            }
        }
        assert!(asserted >= 1, "fallback assertion ran at no stack size");
        eprintln!(
            "fallback clean-exit asserted at {asserted}/3 stack sizes \
             (512/64/32 KiB; any OUT-OF-CLAIM line above is a size where \
             the trivial probe does not start consistently)"
        );
        let input = write_source(
            &dir,
            "shallow.grass",
            "fn f(n) { if n == 0 { return 0 } return f(n - 1) + 1 }\nfn main() { print(f(100)) }\n",
        );
        let out = dir.join("shallow");
        compile_file(&input, &out, false).expect("shallow program must compile");
        let (stdout, stderr, code) = run_at(&out, 512);
        assert_eq!((stdout.as_str(), code), ("100\n", 0), "stderr: {stderr:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit221_big_frame_guard_before_zeroing() {
        // Deferred big-frame: slot zeroing preceded the stack
        // guard, so a big-local callee under the inline
        // fallback segfaulted before the guard could trip.
        // Guard first: clean exit 1 + stderr. A big-local
        // main is guarded too. Normal dedicated-stack runs of
        // the same programs still work exactly. 20,000 locals
        // since v2.4.1 (was 40k/60k): frame 160 KiB is still
        // 2.5x the 64 KiB fallback budget at ulimit -s 512,
        // same assertion, compile scaling is superlinear.
        let dir = test_dir("audit221-big-frame");
        let mut src = String::from("fn big(n) {\n");
        for i in 0..20_000 {
            src.push_str(&format!(" x{i} := n\n"));
        }
        src.push_str(" return x19999\n}\nfn main() { print(big(7)) }\n");
        let input = write_source(&dir, "big.grass", &src);
        let out = dir.join("big");
        compile_file(&input, &out, false).expect("big program must compile");
        let (stdout, code) = run_binary(&out);
        assert_eq!((stdout.as_str(), code), ("7\n", 0));
        let mut cmd = Command::new("sh");
        cmd.env("GRASS_NO_DEDICATED_STACK", "1")
            .arg("-c")
            .arg("ulimit -s 512 && exec \"$0\"")
            .arg(&out);
        let (stdout, stderr, code) = run_capture(cmd, &dir, 60);
        assert_eq!(code, 1, "stdout {stdout:?} stderr {stderr:?}");
        assert!(
            stderr.contains("recursion too deep"),
            "clean diagnostic expected, got {stderr:?}"
        );
        let mut src = String::from("fn f(n) => n + 1\nfn main() {\n");
        for i in 0..20_000 {
            src.push_str(&format!(" x{i} := f({i})\n"));
        }
        src.push_str(" print(x19999)\n}\n");
        let input = write_source(&dir, "bigmain.grass", &src);
        let out = dir.join("bigmain");
        compile_file(&input, &out, false).expect("big main must compile");
        let mut cmd = Command::new("sh");
        cmd.env("GRASS_NO_DEDICATED_STACK", "1")
            .arg("-c")
            .arg("ulimit -s 512 && exec \"$0\"")
            .arg(&out);
        let (stdout, stderr, code) = run_capture(cmd, &dir, 60);
        assert_eq!(code, 1, "stdout {stdout:?} stderr {stderr:?}");
        assert!(
            stderr.contains("recursion too deep"),
            "clean diagnostic expected, got {stderr:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit221_test_sh_env_and_gate_parity() {
        // Deferred test.sh MEDIUMs + A1 gate side, with stub
        // cargo/go/python3: (a) GRASS_TEST_HEARTBEAT=00 and a
        // huge stage timeout are rejected BEFORE any stage runs
        // (at 61883b3, 00 divided by zero mid-stage, removed
        // the lock and orphaned the stage); (b) verbose mode
        // fails on ignored Rust tests like quiet does (at
        // 61883b3 verbose exited 0); (c) a SKIP line from a
        // passing Rust test fails the quiet gate visibly (at
        // 61883b3 it was captured and hidden, counted passed).
        use std::os::unix::fs::PermissionsExt;
        let dir = test_dir("audit221-test-sh");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).expect("create stub bin");
        let write_stub = |name: &str, body: &str| {
            let p = bin.join(name);
            std::fs::write(&p, body).expect("write stub");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))
                .expect("chmod stub");
            p
        };
        write_stub(
            "cargo",
            "#!/bin/sh\n\
             echo \"$@\" >> \"$STUB_MARKER\"\n\
             if [ \"$1\" = test ]; then\n\
             echo \"test result: ok. 1 passed; 0 failed; ${STUB_IGNORED:-0} ignored; 0 measured; 0 filtered out\"\n\
             if [ -n \"${STUB_SKIP:-}\" ]; then echo \"SKIP fake_skip: reason\"; fi\n\
             fi\n\
             exit 0\n",
        );
        write_stub("go", "#!/bin/sh\necho '--- PASS: TestStub'\nexit 0\n");
        write_stub(
            "python3",
            "#!/bin/sh\necho 'programs: 1  pass: 1'\nexit 0\n",
        );
        let grassc = write_stub(
            "grassc",
            &format!("#!/bin/sh\necho 'grassc {VERSION}'\nexit 0\n"),
        );
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("repo root")
            .to_path_buf();
        let marker = dir.join("marker");
        let run = |extra_env: &[(&str, &str)], args: &[&str]| {
            let _ = std::fs::remove_file(&marker);
            let path = format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let mut cmd = Command::new("sh");
            cmd.arg("scripts/test.sh")
                .args(args)
                .current_dir(&repo)
                .env("PATH", path)
                .env("STUB_MARKER", &marker)
                .env("GRASS_TEST_NO_LOCK", "1")
                .env("GRASS_GRASSC", &grassc);
            for (k, v) in extra_env {
                cmd.env(k, v);
            }
            run_capture(cmd, &dir, 60)
        };
        // (a) invalid env: rejected before any stage runs.
        for (k, v) in [
            ("GRASS_TEST_HEARTBEAT", "00"),
            ("GRASS_TEST_STAGE_TIMEOUT", "00"),
            ("GRASS_TEST_STAGE_TIMEOUT", "999999999999999999999"),
            ("GRASS_TEST_THREADS", "000"),
        ] {
            let (stdout, stderr, code) = run(&[(k, v)], &[]);
            assert_eq!(code, 2, "{k}={v}: stdout {stdout:?} stderr {stderr:?}");
            assert!(
                stderr.contains(k),
                "{k}={v}: error must name the variable, got {stderr:?}"
            );
            assert!(!marker.exists(), "{k}={v}: no stage may run on invalid env");
        }
        // (b) verbose ignored-tests gate parity.
        let (stdout, stderr, code) = run(&[("STUB_IGNORED", "3")], &["--verbose"]);
        assert_ne!(
            code, 0,
            "verbose ignored tests must fail: stdout {stdout:?} stderr {stderr:?}"
        );
        assert!(
            stdout.contains("3 ignored") || stderr.contains("ignored"),
            "verbose failure must show the ignored count: {stdout:?} {stderr:?}"
        );
        // (c) quiet SKIP visibility.
        let (stdout, stderr, code) = run(&[("STUB_SKIP", "1")], &[]);
        assert_ne!(
            code, 0,
            "quiet SKIP must fail the gate: stdout {stdout:?} stderr {stderr:?}"
        );
        assert!(
            stdout.contains("SKIP fake_skip") || stderr.contains("SKIP fake_skip"),
            "SKIP line must be visible: {stdout:?} {stderr:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit223_json_big_object_index_no_leak() {
        // J1 sibling (audit v2.2.2): the >=16-key hash index was
        // two allocations; release freed only the payload pointer,
        // leaking the slots array on every drop (50-key parse/drop
        // x40k: 82,236 KB maxrss vs 8,616 KB 10-key control).
        // Under the leak cap the loop must stay flat, flat and
        // nested >=16-key objects alike.
        let obj = |n: usize| {
            let pairs: Vec<String> = (0..n).map(|i| format!("\\\"k{i}\\\": {i}")).collect();
            format!("{{{}}}", pairs.join(","))
        };
        for (name, doc) in [
            ("audit223-json-idx-flat", obj(50)),
            (
                "audit223-json-idx-nested",
                format!("{{\\\"outer\\\": {}, \\\"n\\\": 1}}", obj(20)),
            ),
        ] {
            let src = format!(
                "fn main() {{\n i := 0\n s := 0\n while i < 40000 {{\n \
                 r := json_parse(\"{doc}\")\n s = s + json_len(r)\n i = i + 1\n }}\n \
                 print(s)\n}}\n"
            );
            let (stdout, code) = compile_and_run_capped(name, &src, 16_384);
            assert_eq!(code, 0, "{name}: stdout {stdout:?}");
            assert!(
                stdout.trim().parse::<i64>().unwrap_or(0) > 0,
                "{name}: unexpected stdout {stdout:?}"
            );
        }
    }

    #[test]
    fn audit223_bare_main_big_frame_guarded() {
        // Big-frame sibling (audit v2.2.2): has_calls gated the
        // wrapper/guard, so a bare main (no helper fn) with many
        // locals segfaulted at -s 512 instead of tripping cleanly.
        // 20k locals since v2.4.1 (was 60k; same margin argument
        // as audit221_big_frame).
        let dir = test_dir("audit223-bare-main");
        let mut src = String::from("fn main() {\n");
        for i in 0..20_000 {
            src.push_str(&format!(" x{i} := {i}\n"));
        }
        src.push_str(" print(x19999)\n}\n");
        let input = write_source(&dir, "prog.grass", &src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("bare big main must compile");
        let (stdout, code) = run_binary(&out);
        assert_eq!((stdout.as_str(), code), ("19999\n", 0));
        let mut cmd = Command::new("sh");
        cmd.env("GRASS_NO_DEDICATED_STACK", "1")
            .arg("-c")
            .arg("ulimit -s 512 && exec \"$0\"")
            .arg(&out);
        let (stdout, stderr, code) = run_capture(cmd, &dir, 60);
        assert_eq!(code, 1, "stdout {stdout:?} stderr {stderr:?}");
        assert!(
            stderr.contains("recursion too deep"),
            "clean diagnostic expected, got {stderr:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audit223_plain_deep_repeated_use_fast() {
        // Polymorphic sibling (audit v2.2.2): a plain deep type
        // built in main, passed to id() thousands of times,
        // compiled O(depth) per call in the occurs check.
        // Compile-only timing, like audit221's wrap test.
        //
        // Gate calibration (v2.2.5, audit v2.2.4 warning 5):
        // the v2.2.4 gate (10000x10000, deep < 4x shallow + 2s)
        // could not separate linear from quadratic — the +2s
        // slack alone was ~6x the entire deep time at that
        // size, so the unfixed quadratic passed. At
        // 20000-deep x 20000 calls the quadratic signal is
        // ~1.4s of extra typecheck over the shallow control
        // (reviewer scaling; re-measured at f34eb5f below in
        // BUILD-REPORT §44), so a 100ms slack is an order of
        // magnitude under the signal while the 3x ratio term
        // absorbs load that slows both sides. Min-of-3 on
        // each side rejects one-sided contention spikes.
        // Fixed deep typechecks in ~shallow time (one O(depth)
        // occurs walk total, then cache hits), so the bound
        // passes with the ratio headroom to spare; the
        // unfixed quadratic fails it by ~10x the slack.
        fn program(arg: &str) -> String {
            let mut src = String::from("fn id(x) => x\nfn main() {\n a0 := [1]\n");
            for i in 1..20000 {
                src.push_str(&format!(" a{i} := [a{}]\n", i - 1));
            }
            for i in 0..20000 {
                src.push_str(&format!(" y{i} := id({arg})\n"));
            }
            src.push_str(" print(len(y19999))\n}\n");
            src
        }
        // Shallow control: same chain, same call count, but
        // id() on the depth-1 value.
        let shallow = program("a0");
        let src = program("a19999");
        let min_of_3 = |s: &str| (0..3).map(|_| typecheck_timed(s)).min().expect("3 runs");
        let shallow_elapsed = min_of_3(&shallow);
        let elapsed = min_of_3(&src);
        assert!(
            elapsed.as_secs() < 10,
            "plain deep-type repeated-use typecheck took {elapsed:?} (quadratic regression?)"
        );
        assert!(
            elapsed < shallow_elapsed * 3 + std::time::Duration::from_millis(100),
            "plain deep typecheck {elapsed:?} vs shallow control {shallow_elapsed:?} (quadratic regression?)"
        );
    }

    #[test]
    fn audit225_var_terminal_chain_repeated_use_fast() {
        // Sibling 1 (audit v2.2.5): a plain deep chain ending in
        // an unbound variable (`a0 := []`) was never cached
        // (concrete-only insert), so repeated id(deep) walked
        // O(depth) per call: reviewer delta +726.7ms at
        // 10000x10000, ratio 9.67x. At 20000x20000 the
        // quadratic signal is ~4x that; bound deep < 3x
        // shallow + 100ms (slack << signal), min-of-3.
        fn program(arg: &str) -> String {
            let mut src = String::from("fn id(x) => x\nfn main() {\n a0 := []\n");
            for i in 1..20000 {
                src.push_str(&format!(" a{i} := [a{}]\n", i - 1));
            }
            for i in 0..20000 {
                src.push_str(&format!(" y{i} := id({arg})\n"));
            }
            src.push_str(" print(len(y19999))\n}\n");
            src
        }
        let shallow = program("a0");
        let src = program("a19999");
        let min_of_3 = |s: &str| (0..3).map(|_| typecheck_timed(s)).min().expect("3 runs");
        let shallow_elapsed = min_of_3(&shallow);
        let elapsed = min_of_3(&src);
        assert!(
            elapsed.as_secs() < 10,
            "var-terminal deep repeated-use typecheck took {elapsed:?} (quadratic regression?)"
        );
        assert!(
            elapsed < shallow_elapsed * 3 + std::time::Duration::from_millis(100),
            "var-terminal deep typecheck {elapsed:?} vs shallow control {shallow_elapsed:?} (quadratic regression?)"
        );
        // Infinite-type rejection must stay exact with the
        // var-terminal cache live (audit v2.2.6 LOW: the
        // shipped test bound the terminal to Int and reused
        // legally, which a missing stale guard would also
        // pass). Prime every suffix with terminal u, bind u
        // to a type containing w, then assign the cached
        // chain to w: occurs(w, chain) must re-walk (the
        // cached terminal is bound now) and reject. Without
        // the per-hit unbound check the stale entry answers
        // "terminal u != w, not found" and wrong-accepts.
        let mut bad = String::from("fn id(x) => x\nfn f(u, w) {\n a0 := [u]\n");
        for i in 1..2000 {
            bad.push_str(&format!(" a{i} := [a{}]\n", i - 1));
        }
        bad.push_str(
            " y := id(a1999)\n u = [w]\n w = a1999\n return len(y)\n}\n\
             fn main() { print(f(1, 2)) }\n",
        );
        let tokens = lexer::lex("bad.grass", &bad).expect("lex");
        let program_ast = ast::parse("bad.grass", &tokens).expect("parse");
        let err = types::typecheck("bad.grass", &program_ast)
            .expect_err("cache-primed stale-terminal infinite type must be rejected");
        assert!(
            err.iter().any(|d| d.message.contains("infinite type")),
            "unexpected diagnostics: {err:?}"
        );
        // And the legal neighbour still typechecks: same
        // priming, terminal bound to Int, reuse is fine.
        let mut ok = String::from("fn id(x) => x\nfn main() {\n a0 := []\n");
        for i in 1..2000 {
            ok.push_str(&format!(" a{i} := [a{}]\n", i - 1));
        }
        ok.push_str(
            " y := id(a1999)\n z := a0[0] + 1\n q := id(a1999)\n print(len(y) + len(q) + z)\n}\n",
        );
        let tokens = lexer::lex("ok.grass", &ok).expect("lex");
        let program_ast = ast::parse("ok.grass", &tokens).expect("parse");
        types::typecheck("ok.grass", &program_ast).expect("primed legal program typechecks");
    }

    #[test]
    fn audit225_each_level_once_ascending_fast() {
        // Sibling 2 (audit v2.2.5): id(a_i) once per level,
        // ascending, was O(n^2) — each level a distinct cache
        // key never re-hit (reviewer delta +817.8ms at
        // n=20000, 4.0x per doubling). Suffix caching makes
        // each level O(1) amortized. Bound deep < 3x shallow
        // + 100ms, min-of-3; shallow control calls id(a0)
        // the same number of times.
        fn program(ascending: bool) -> String {
            let mut src = String::from("fn id(x) => x\nfn main() {\n a0 := [1]\n");
            for i in 1..20000 {
                src.push_str(&format!(" a{i} := [a{}]\n", i - 1));
            }
            for i in 0..20000 {
                let arg = if ascending { i } else { 0 };
                src.push_str(&format!(" y{i} := id(a{arg})\n"));
            }
            src.push_str(" print(len(y19999))\n}\n");
            src
        }
        let shallow = program(false);
        let src = program(true);
        let min_of_3 = |s: &str| (0..3).map(|_| typecheck_timed(s)).min().expect("3 runs");
        let shallow_elapsed = min_of_3(&shallow);
        let elapsed = min_of_3(&src);
        assert!(
            elapsed.as_secs() < 10,
            "each-level-once ascending typecheck took {elapsed:?} (quadratic regression?)"
        );
        assert!(
            elapsed < shallow_elapsed * 3 + std::time::Duration::from_millis(100),
            "each-level-once typecheck {elapsed:?} vs shallow control {shallow_elapsed:?} (quadratic regression?)"
        );
    }

    #[test]
    fn audit223_out_of_claim_visible_in_quiet_gate() {
        // A1 sibling (audit v2.2.2): OUT-OF-CLAIM lines from a
        // passing Rust test were quiet-silent (libtest capture +
        // test.sh quiet filter), so a 32 KiB sub-skip read as a
        // plain green. Quiet summary must carry the
        // OUT-OF-CLAIM line and the asserted-count line.
        use std::os::unix::fs::PermissionsExt;
        let dir = test_dir("audit223-test-sh");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).expect("create stub bin");
        let write_stub = |name: &str, body: &str| {
            let p = bin.join(name);
            std::fs::write(&p, body).expect("write stub");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))
                .expect("chmod stub");
            p
        };
        write_stub(
            "cargo",
            "#!/bin/sh\n\
             if [ \"$1\" = test ]; then\n\
             echo \"OUT-OF-CLAIM: ulimit -s 32: trivial program cannot start\"\n\
             echo \"fallback clean-exit asserted at 2/3 stack sizes\"\n\
             echo \"test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\"\n\
             fi\n\
             exit 0\n",
        );
        // Go stage too (v3.27.2, MEDIUM C-GO-OOC-INVISIBLE):
        // a passing Go test's t.Logf OUT-OF-CLAIM line
        // carries a file:line prefix in the -v stream and
        // was dropped by the quiet filter.
        write_stub(
            "go",
            "#!/bin/sh\n\
             echo '    doc_test.go:152: OUT-OF-CLAIM: hardlink creation denied on this platform'\n\
             echo '--- PASS: TestStub'\n\
             exit 0\n",
        );
        write_stub(
            "python3",
            "#!/bin/sh\necho 'programs: 1  pass: 1'\nexit 0\n",
        );
        let grassc = write_stub(
            "grassc",
            &format!("#!/bin/sh\necho 'grassc {VERSION}'\nexit 0\n"),
        );
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("repo root")
            .to_path_buf();
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = Command::new("sh");
        cmd.arg("scripts/test.sh")
            .current_dir(&repo)
            .env("PATH", path)
            .env("GRASS_TEST_NO_LOCK", "1")
            .env("GRASS_GRASSC", &grassc);
        let (stdout, stderr, code) = run_capture(cmd, &dir, 60);
        assert_eq!(code, 0, "stdout {stdout:?} stderr {stderr:?}");
        assert!(
            stdout.contains("OUT-OF-CLAIM"),
            "quiet gate must show OUT-OF-CLAIM: {stdout:?}"
        );
        assert!(
            stdout.contains("asserted at 2/3"),
            "quiet gate must show asserted count: {stdout:?}"
        );
        assert!(
            stdout.contains("OUT-OF-CLAIM: hardlink creation denied"),
            "quiet gate must show Go OUT-OF-CLAIM: {stdout:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cp8_deps_lists_entry_and_transitive_imports_once() {
        // grassc deps (v3.13, CP8): the lockfile file
        // list is the loader's own merged set — entry
        // first, diamond imports once, canonical paths.
        let dir = test_dir("cp8-deps");
        write_source(&dir, "base.grass", "fn base() => 10\n");
        write_source(
            &dir,
            "a.grass",
            "import \"base.grass\"\nfn a() => base() + 1\n",
        );
        write_source(
            &dir,
            "b.grass",
            "import \"base.grass\"\nfn b() => base() + 2\n",
        );
        let input = write_source(
            &dir,
            "main.grass",
            "import \"a.grass\"\nimport \"b.grass\"\nfn main() { print(a() + b()) }\n",
        );
        let (_, files, _) =
            load_program_with_files(&input, &input.display().to_string()).expect("load");
        let names: Vec<String> = files
            .iter()
            .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 4, "entry + a + b + base once: {names:?}");
        assert_eq!(names[0], "main.grass");
        assert_eq!(names.iter().filter(|n| *n == "base.grass").count(), 1);
        // deps takes only an input file.
        assert!(matches!(
            parse_args(&["deps".into(), "main.grass".into()]),
            Ok(Action::Deps { .. })
        ));
        assert!(parse_args(&["deps".into()]).is_err());
        assert!(
            parse_args(&["deps".into(), "main.grass".into(), "-o".into(), "x".into()]).is_err()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Platforms where a hardlink alias cannot be created
    /// (Termux/Android SELinux EPERM, filesystems without
    /// hardlinks, cross-device): the hardlink sub-cases are
    /// out of claim there, not silently skipped. Any other
    /// error is a real failure.
    fn hardlink_unavailable(e: &std::io::Error) -> bool {
        matches!(
            e.kind(),
            std::io::ErrorKind::PermissionDenied
                | std::io::ErrorKind::Unsupported
                | std::io::ErrorKind::CrossesDevices
        )
    }

    #[test]
    fn v3271_hardlink_unavailable_classification() {
        use std::io::{Error, ErrorKind};
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::Unsupported,
            ErrorKind::CrossesDevices,
        ] {
            assert!(hardlink_unavailable(&Error::from(kind)), "{kind:?}");
        }
        for kind in [
            ErrorKind::NotFound,
            ErrorKind::AlreadyExists,
            ErrorKind::Other,
        ] {
            assert!(!hardlink_unavailable(&Error::from(kind)), "{kind:?}");
        }
        // The raw errno the phone reported (EPERM = 1).
        assert!(hardlink_unavailable(&Error::from_raw_os_error(1)));
    }

    #[test]
    fn v3251_watch_list_unresolved_and_output_refuses_source() {
        // v3.25.1 MEDIUMs: deps' watch list carries the
        // unresolved import spelling (a symlink name, not
        // only its canonical target) so watch sees a
        // repoint; and compiling onto a source in the
        // input closure — entry, import, or hardlink —
        // is refused with the source byte-identical.
        let dir = test_dir("v3251-watch-output");
        write_source(&dir, "real.grass", "fn value() => 1\n");
        #[cfg(unix)]
        std::os::unix::fs::symlink("real.grass", dir.join("lib.grass")).expect("symlink");
        let input = write_source(
            &dir,
            "main.grass",
            "import \"lib.grass\"\nfn main() { print(value()) }\n",
        );
        let (_, files, watch) =
            load_program_with_files(&input, &input.display().to_string()).expect("load");
        assert!(
            watch.iter().any(|p| p.ends_with("lib.grass")),
            "watch list must name the symlink spelling: {watch:?}"
        );
        assert!(
            files.iter().any(|p| p.ends_with("real.grass")),
            "canonical list names the target: {files:?}"
        );
        let before = std::fs::read(&input).expect("read entry");
        for out in [input.clone(), dir.join("real.grass"), dir.join("lib.grass")] {
            let err =
                compile_file(&input, &out, false).expect_err("output over source must refuse");
            assert!(err[0].message.contains("refusing"), "out {out:?}: {err:?}");
        }
        #[cfg(unix)]
        {
            let hard = dir.join("hard.out");
            match std::fs::hard_link(&input, &hard) {
                Ok(()) => assert!(compile_file(&input, &hard, false).is_err()),
                // Termux/Android app storage denies link()
                // (SELinux, EPERM — v3.27 phone RED): a
                // hardlink alias cannot be created there at
                // all, so this sub-case is out of claim on
                // that platform, loud and not a skip. The
                // entry/import/symlink refusals above still
                // assert, and the same-inode check itself is
                // platform-independent.
                Err(e) if hardlink_unavailable(&e) => {
                    println!(
                        "OUT-OF-CLAIM: hardlink creation denied \
                         on this platform ({e}); hardlink-output \
                         refusal not asserted here"
                    );
                }
                Err(e) => panic!("hardlink: {e}"),
            }
        }
        assert_eq!(std::fs::read(&input).expect("re-read"), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v319_sha256_known_answers() {
        // FIPS 180-4 vectors: empty, "abc", and the
        // 56-byte message whose padding spills into a
        // second block.
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    fn write_package_lock(dir: &Path, entry: &str, pkg_rel: &str, pkg_src: &str) {
        let lock = format!(
            "{{\"version\":2,\"entry\":{entry:?},\"files\":[],\"packages\":[{{\"name\":\"math\",\"version\":\"1.0.0\",\"path\":{pkg_rel:?},\"sha256\":\"{}\",\"bytes\":{}}}]}}",
            sha256_hex(pkg_src.as_bytes()),
            pkg_src.len()
        );
        std::fs::write(dir.join("grass.lock"), lock).unwrap();
    }

    #[test]
    fn v319_package_import_resolves_through_lock_pin() {
        // import "math" and import "math@1.0.0" merge
        // the pinned local file; deps lists it, so the
        // lockfile/test-cache closure covers it.
        let dir = test_dir("v319-pkg");
        let reg = dir.join("registry/math-1.0.0");
        std::fs::create_dir_all(&reg).unwrap();
        let pkg_src = "# math package\nfn double(x) => x * 2\n";
        write_source(&reg, "math.grass", pkg_src);
        let app = dir.join("app");
        std::fs::create_dir_all(&app).unwrap();
        write_package_lock(
            &app,
            "main.grass",
            "../registry/math-1.0.0/math.grass",
            pkg_src,
        );
        let input = write_source(
            &app,
            "main.grass",
            "import \"math@1.0.0\"\nfn main() { print(double(21)) }\n",
        );
        let (_, files, _) =
            load_program_with_files(&input, &input.display().to_string()).expect("load");
        assert_eq!(files.len(), 2, "entry + pinned package: {files:?}");
        let output = dir.join("prog");
        compile_file(&input, &output, false).expect("compile package import");
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("42\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v319_package_import_rejects_unpinned_mismatch_and_tamper() {
        let dir = test_dir("v319-pkg-reject");
        let pkg_src = "fn double(x) => x * 2\n";
        write_source(&dir, "math.grass", pkg_src);
        // No grass.lock: unpinned, never fetched.
        let input = write_source(
            &dir,
            "main.grass",
            "import \"math\"\nfn main() { print(double(21)) }\n",
        );
        let diags = compile_file(&input, &dir.join("p1"), false).expect_err("unpinned");
        assert!(
            diags[0].message.contains("not pinned") && diags[0].message.contains("grass add"),
            "{}",
            diags[0].message
        );
        // Malformed lock: error there, no upward search.
        std::fs::write(dir.join("grass.lock"), "{nope\n").unwrap();
        let diags = compile_file(&input, &dir.join("p2"), false).expect_err("malformed lock");
        assert!(
            diags[0].message.contains("not a valid lockfile"),
            "{}",
            diags[0].message
        );
        // Version named in source must equal the pin.
        write_package_lock(&dir, "main.grass", "math.grass", pkg_src);
        let input = write_source(
            &dir,
            "main2.grass",
            "import \"math@2.0.0\"\nfn main() { print(double(21)) }\n",
        );
        let diags = compile_file(&input, &dir.join("p3"), false).expect_err("version mismatch");
        assert!(
            diags[0].message.contains("pins math@1.0.0"),
            "{}",
            diags[0].message
        );
        // Tampered package bytes fail against the pin.
        write_source(&dir, "math.grass", "fn double(x) => x * 3\n");
        let input = write_source(
            &dir,
            "main3.grass",
            "import \"math\"\nfn main() { print(double(21)) }\n",
        );
        let diags = compile_file(&input, &dir.join("p5"), false).expect_err("tamper bare");
        assert!(
            diags[0]
                .message
                .contains("does not match its grass.lock pin"),
            "{}",
            diags[0].message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cp3_import_basic_relative_to_importing_file() {
        let dir = test_dir("cp3-basic");
        let sub = dir.join("lib");
        std::fs::create_dir_all(&sub).unwrap();
        write_source(&sub, "math.grass", "fn double(x) => x * 2\n");
        let input = write_source(
            &dir,
            "main.grass",
            "import \"lib/math.grass\"\nfn main() { print(double(21)) }\n",
        );
        let output = dir.join("prog");
        compile_file(&input, &output, false).expect("compile with import");
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("42\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cp3_import_transitive_and_diamond_dedupes() {
        let dir = test_dir("cp3-diamond");
        write_source(&dir, "base.grass", "fn base() => 10\n");
        write_source(
            &dir,
            "a.grass",
            "import \"base.grass\"\nfn a() => base() + 1\n",
        );
        write_source(
            &dir,
            "b.grass",
            "import \"base.grass\"\nfn b() => base() + 2\n",
        );
        let input = write_source(
            &dir,
            "main.grass",
            "import \"a.grass\"\nimport \"b.grass\"\nfn main() { print(a() + b()) }\n",
        );
        let output = dir.join("prog");
        compile_file(&input, &output, false).expect("diamond compile");
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("23\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cp3_import_cycle_is_clean_error() {
        let dir = test_dir("cp3-cycle");
        write_source(&dir, "a.grass", "import \"b.grass\"\nfn a() => 1\n");
        write_source(&dir, "b.grass", "import \"a.grass\"\nfn b() => 2\n");
        let input = write_source(
            &dir,
            "main.grass",
            "import \"a.grass\"\nfn main() { print(a()) }\n",
        );
        let diags = compile_file(&input, &dir.join("prog"), false).expect_err("cycle must fail");
        assert!(
            diags[0].message.contains("import cycle"),
            "got: {}",
            diags[0].message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cp3_import_missing_duplicate_and_main_in_module() {
        let dir = test_dir("cp3-errors");
        let input = write_source(
            &dir,
            "main.grass",
            "import \"nope.grass\"\nfn main() { print(1) }\n",
        );
        let diags = compile_file(&input, &dir.join("p1"), false).expect_err("missing");
        assert!(
            diags[0].message.contains("nope.grass"),
            "{}",
            diags[0].message
        );
        write_source(&dir, "dup.grass", "fn f() => 1\n");
        let input = write_source(
            &dir,
            "main2.grass",
            "import \"dup.grass\"\nfn f() => 2\nfn main() { print(f()) }\n",
        );
        let diags = compile_file(&input, &dir.join("p2"), false).expect_err("dup fn");
        assert!(
            diags[0].message.contains("'f'") && diags[0].message.contains("dup.grass"),
            "{}",
            diags[0].message
        );
        write_source(&dir, "withmain.grass", "fn main() { print(9) }\n");
        let input = write_source(
            &dir,
            "main3.grass",
            "import \"withmain.grass\"\nfn main() { print(1) }\n",
        );
        let diags = compile_file(&input, &dir.join("p3"), false).expect_err("module main");
        assert!(diags[0].message.contains("main"), "{}", diags[0].message);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cp3_import_diagnostic_names_imported_file() {
        let dir = test_dir("cp3-diag");
        write_source(&dir, "bad.grass", "fn f() => 1 + \"x\"\n");
        let input = write_source(
            &dir,
            "main.grass",
            "import \"bad.grass\"\nfn main() { print(f()) }\n",
        );
        let diags = compile_file(&input, &dir.join("prog"), false).expect_err("type error");
        assert!(
            diags[0].file.ends_with("bad.grass"),
            "diagnostic file: {}",
            diags[0].file
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cp3_import_bounds_and_no_network() {
        let dir = test_dir("cp3-bounds");
        let input = write_source(
            &dir,
            "main.grass",
            "import \"https://example.com/x.grass\"\nfn main() { print(1) }\n",
        );
        let diags = compile_file(&input, &dir.join("p1"), false).expect_err("network");
        assert!(diags[0].message.contains("local"), "{}", diags[0].message);
        // Depth: chain of 40 modules exceeds the import depth cap.
        for i in 0..40 {
            let src = if i == 39 {
                "fn leaf() => 1\n".to_string()
            } else {
                format!("import \"m{}.grass\"\nfn f{}() => 1\n", i + 1, i)
            };
            write_source(&dir, &format!("m{}.grass", i), &src);
        }
        let input = write_source(
            &dir,
            "main2.grass",
            "import \"m0.grass\"\nfn main() { print(f0()) }\n",
        );
        let diags = compile_file(&input, &dir.join("p2"), false).expect_err("depth");
        assert!(diags[0].message.contains("depth"), "{}", diags[0].message);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- Namespace modules (v3.24) ----

    #[test]
    fn v324_namespace_coexistence_and_internal_calls() {
        // The same function name in two namespaced modules
        // and the entry file coexists; internal calls in a
        // namespaced module resolve to its own functions;
        // flat and aliased imports of one file, and two
        // aliases for one file, reach the same instance.
        let dir = test_dir("v324-coexist");
        write_source(&dir, "a.grass", "fn f(x) => x + 1\nfn g(x) => f(x) * 10\n");
        write_source(&dir, "b.grass", "fn f(x) => x + 100\n");
        write_source(&dir, "c.grass", "fn h(x) => x + 7\n");
        let input = write_source(
            &dir,
            "main.grass",
            "import \"a.grass\" as a\nimport \"b.grass\" as b\nimport \"a.grass\" as a2\nimport \"c.grass\"\nimport \"c.grass\" as c\nfn f(x) => x + 1000\nfn main() {\n    print(a.f(1))\n    print(a.g(1))\n    print(a2.f(1))\n    print(b.f(1))\n    print(f(1))\n    print(h(1))\n    print(c.h(1))\n}\n",
        );
        let output = dir.join("prog");
        compile_file(&input, &output, false).expect("namespaced compile");
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("2\n20\n2\n101\n1001\n8\n8\n", 0));
        // deps lists each file once however it was reached.
        let (_, files, _) =
            load_program_with_files(&input, &input.display().to_string()).expect("load");
        assert_eq!(files.len(), 4, "entry + a + b + c once: {files:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v324_namespace_private_deps_and_own_import_forms() {
        // A namespaced module's own imports resolve per
        // their form inside it: its flat dep and its own
        // alias dep are private to it, so another
        // namespaced module's flat dep with the same
        // function name (a different file) and the entry
        // file's same-named function all coexist.
        let dir = test_dir("v324-private");
        write_source(&dir, "da.grass", "fn f(x) => x + 1\n");
        write_source(&dir, "db.grass", "fn f(x) => x + 100\n");
        write_source(&dir, "inner.grass", "fn k(x) => x * 3\n");
        write_source(
            &dir,
            "a.grass",
            "import \"da.grass\"\nimport \"inner.grass\" as inner\nfn run(x) => f(x) + inner.k(x)\n",
        );
        write_source(&dir, "b.grass", "import \"db.grass\"\nfn run(x) => f(x)\n");
        let input = write_source(
            &dir,
            "main.grass",
            "import \"a.grass\" as a\nimport \"b.grass\" as b\nfn f(x) => x + 1000\nfn main() {\n    print(a.run(10))\n    print(b.run(10))\n    print(f(10))\n}\n",
        );
        let output = dir.join("prog");
        compile_file(&input, &output, false).expect("private deps compile");
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("41\n110\n1010\n", 0));
        // The private dep's function is not in the entry
        // file's flat namespace, and not re-exported
        // through the alias either.
        let input = write_source(
            &dir,
            "main2.grass",
            "import \"a.grass\" as a\nfn main() { print(a.f(1)) }\n",
        );
        let diags = compile_file(&input, &dir.join("p2"), false).expect_err("not re-exported");
        assert!(
            diags[0].message.contains("has no exported function 'f'")
                && diags[0].message.contains("not re-exported"),
            "{}",
            diags[0].message
        );
        // No leak the other way either: a private module
        // cannot call the entry file's function unqualified
        // just because it exists in the program.
        write_source(&dir, "leaky.grass", "fn run(x) => helper(x)\n");
        let input = write_source(
            &dir,
            "main3.grass",
            "import \"leaky.grass\" as leaky\nfn helper(x) => x + 1\nfn main() { print(leaky.run(1)) }\n",
        );
        let diags = compile_file(&input, &dir.join("p3"), false).expect_err("no leak");
        assert!(
            diags[0]
                .message
                .contains("function 'helper' is not in this file's namespace"),
            "{}",
            diags[0].message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v324_namespace_package_import_as() {
        // import "math" as m resolves through the same
        // grass.lock pin as the flat form (hash verified,
        // deps listed once), and the versioned spelling
        // can alias the same pinned file again.
        let dir = test_dir("v324-pkg");
        let pkg_src = "fn double(x) => x * 2\nfn triple(x) => x * 3\n";
        write_source(&dir, "math.grass", pkg_src);
        write_package_lock(&dir, "main.grass", "math.grass", pkg_src);
        let input = write_source(
            &dir,
            "main.grass",
            "import \"math\" as m\nimport \"math@1.0.0\" as m2\nfn double(x) => x + 1000\nfn main() {\n    print(m.double(21))\n    print(m2.triple(14))\n    print(double(21))\n}\n",
        );
        let (_, files, _) =
            load_program_with_files(&input, &input.display().to_string()).expect("load");
        assert_eq!(files.len(), 2, "entry + pinned package once: {files:?}");
        let output = dir.join("prog");
        compile_file(&input, &output, false).expect("package alias compile");
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("42\n42\n1021\n", 0));
        // A tampered pinned file fails through the alias
        // form exactly as through the flat form.
        write_source(&dir, "math.grass", "fn double(x) => x * 3\n");
        let diags = compile_file(&input, &dir.join("p2"), false).expect_err("tamper");
        assert!(
            diags[0]
                .message
                .contains("does not match its grass.lock pin"),
            "{}",
            diags[0].message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v324_namespace_unknown_alias_member_and_flat_hint() {
        let dir = test_dir("v324-unknown");
        write_source(&dir, "lib.grass", "fn double(x) => x * 2\n");
        let cases: &[(&str, &str)] = &[
            // Unknown alias names the import to add.
            (
                "fn main() { print(nope.double(21)) }\n",
                "'nope' is not a module alias",
            ),
            // Unknown member lists what the module defines.
            (
                "import \"lib.grass\" as lib\nfn main() { print(lib.triple(21)) }\n",
                "has no exported function 'triple'",
            ),
            // A member called flat names the qualified form.
            (
                "import \"lib.grass\" as lib\nfn main() { print(double(21)) }\n",
                "call 'lib.double(...)'",
            ),
            // Member access on a variable is not a module.
            (
                "fn main() {\n    m := {\"k\": 1}\n    print(m.k(1))\n}\n",
                "is a variable in this file, not a module",
            ),
            // Arity errors name the qualified spelling.
            (
                "import \"lib.grass\" as lib\nfn main() { print(lib.double(1, 2)) }\n",
                "function 'lib.double' expects 1 argument but got 2",
            ),
        ];
        for (i, (src, want)) in cases.iter().enumerate() {
            let input = write_source(&dir, &format!("main{i}.grass"), src);
            let diags =
                compile_file(&input, &dir.join(format!("p{i}")), false).expect_err("must fail");
            assert!(
                diags[0].message.contains(want),
                "case {i}: {} (want {want:?})",
                diags[0].message
            );
            assert!(
                !diags[0].message.contains("grass.mod."),
                "case {i} leaks mangling: {}",
                diags[0].message
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v324_namespace_alias_collisions() {
        let dir = test_dir("v324-collide");
        write_source(&dir, "lib.grass", "fn double(x) => x * 2\n");
        write_source(&dir, "other.grass", "fn lib(x) => x\n");
        let cases: &[(&str, &str)] = &[
            // Alias vs a function defined in the same file.
            (
                "import \"lib.grass\" as lib\nfn lib(x) => x\nfn main() { print(lib.double(21)) }\n",
                "collides with a function named 'lib'",
            ),
            // Alias vs a flat-imported function.
            (
                "import \"other.grass\"\nimport \"lib.grass\" as lib\nfn main() { print(lib.double(21)) }\n",
                "collides with a function named 'lib'",
            ),
            // Alias vs a variable.
            (
                "import \"lib.grass\" as lib\nfn main() {\n    lib := 1\n    print(lib.double(21))\n}\n",
                "collides with a variable or parameter named 'lib'",
            ),
            // Alias vs a parameter.
            (
                "import \"lib.grass\" as lib\nfn f(lib) => lib.double(21)\nfn main() { print(f(1)) }\n",
                "collides with a variable or parameter named 'lib'",
            ),
            // The same alias bound twice.
            (
                "import \"lib.grass\" as lib\nimport \"other.grass\" as lib\nfn main() { print(lib.double(21)) }\n",
                "module alias 'lib' is already used",
            ),
            // Alias vs the entry point.
            (
                "import \"lib.grass\" as main\nfn main() { print(main.double(21)) }\n",
                "collides with a function named 'main'",
            ),
        ];
        for (i, (src, want)) in cases.iter().enumerate() {
            let input = write_source(&dir, &format!("main{i}.grass"), src);
            let diags =
                compile_file(&input, &dir.join(format!("p{i}")), false).expect_err("must fail");
            assert!(
                diags[0].message.contains(want),
                "case {i}: {} (want {want:?})",
                diags[0].message
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v324_namespace_alias_is_not_a_value() {
        let dir = test_dir("v324-notvalue");
        write_source(&dir, "lib.grass", "fn double(x) => x * 2\n");
        let head = "import \"lib.grass\" as lib\n";
        let cases: &[(&str, &str)] = &[
            // The alias alone.
            ("fn main() { print(lib) }\n", "is not a value"),
            // A member without the call.
            ("fn main() { print(lib.double) }\n", "is not a value"),
            // The alias called as a function.
            (
                "fn main() { print(lib(21)) }\n",
                "is a module alias, not a function",
            ),
            // Assignment to the alias.
            (
                "fn main() {\n    lib = 1\n    print(lib.double(21))\n}\n",
                "cannot assign to module alias 'lib'",
            ),
            // A qualified call as a statement.
            (
                "fn main() {\n    lib.double(21)\n    print(1)\n}\n",
                "cannot start a statement",
            ),
            // Nested qualification.
            ("fn main() { print(lib.double.x(21)) }\n", "only one '.'"),
            // A builtin is not a module member.
            (
                "fn main() { print(lib.len(\"x\")) }\n",
                "builtins are called directly",
            ),
        ];
        for (i, (src, want)) in cases.iter().enumerate() {
            let input = write_source(&dir, &format!("main{i}.grass"), &format!("{head}{src}"));
            let diags =
                compile_file(&input, &dir.join(format!("p{i}")), false).expect_err("must fail");
            assert!(
                diags[0].message.contains(want),
                "case {i}: {} (want {want:?})",
                diags[0].message
            );
        }
        // `as` stays an ordinary identifier outside the
        // import line (contextual, not a keyword).
        let (stdout, code) = compile_and_run(
            "v324-as-ident",
            "fn as(x) => x + 1\nfn main() {\n    y := as(41)\n    print(y)\n}\n",
        );
        assert_eq!((stdout.as_str(), code), ("42\n", 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v324_namespace_cycle_and_bounds_preserved() {
        // Aliased edges cycle and count depth exactly like
        // flat ones.
        let dir = test_dir("v324-cycle");
        write_source(
            &dir,
            "a.grass",
            "import \"b.grass\" as b\nfn a() => b.b()\n",
        );
        write_source(
            &dir,
            "b.grass",
            "import \"a.grass\" as a\nfn b() => a.a()\n",
        );
        let input = write_source(
            &dir,
            "main.grass",
            "import \"a.grass\" as a\nfn main() { print(a.a()) }\n",
        );
        let diags = compile_file(&input, &dir.join("p1"), false).expect_err("cycle");
        assert!(
            diags[0].message.contains("import cycle"),
            "{}",
            diags[0].message
        );
        for i in 0..40 {
            let src = if i == 39 {
                "fn leaf() => 1\n".to_string()
            } else {
                format!(
                    "import \"m{}.grass\" as m\nfn f{}() => m.f{}()\n",
                    i + 1,
                    i,
                    i + 1
                )
            };
            write_source(&dir, &format!("m{i}.grass"), &src);
        }
        let input = write_source(
            &dir,
            "main2.grass",
            "import \"m0.grass\" as m\nfn main() { print(m.f0()) }\n",
        );
        let diags = compile_file(&input, &dir.join("p2"), false).expect_err("depth");
        assert!(diags[0].message.contains("depth"), "{}", diags[0].message);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v324_namespace_diagnose_and_wasm_gate() {
        // diagnose (the LSP path) resolves aliases over an
        // unsaved buffer, and wasm (full parity since v3.29)
        // compiles a qualified call and a container
        // construct inside a namespaced module alike.
        let dir = test_dir("v324-diag-wasm");
        write_source(&dir, "lib.grass", "fn double(x) => x * 2\n");
        let input = write_source(&dir, "main.grass", "fn main() { print(nope) }\n");
        let clean = "import \"lib.grass\" as lib\nfn main() { print(lib.double(21)) }\n";
        let diags = diagnose_source(&input, clean.to_string());
        assert!(diags.is_empty(), "clean aliased buffer: {diags:?}");
        let broken = "import \"lib.grass\" as lib\nfn main() { print(lib.triple(21)) }\n";
        let diags = diagnose_source(&input, broken.to_string());
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(
            diags[0]
                .message
                .contains("has no exported function 'triple'"),
            "{}",
            diags[0].message
        );
        // Wasm: qualified call compiles.
        let input = write_source(&dir, "wasm.grass", clean);
        let output = dir.join("prog.wasm");
        compile_file_target(
            &input,
            &output,
            false,
            rc::Mode::Auto,
            rc::Policy::default(),
            Target::Wasm32,
        )
        .expect("wasm qualified call");
        let bytes = std::fs::read(&output).unwrap();
        assert_eq!(&bytes[..4], b"\0asm", "wasm magic");
        // Wasm: an array literal inside the namespaced
        // module compiles too (v3.29 full parity).
        write_source(&dir, "lib.grass", "fn double(x) => [x, x]\n");
        compile_file_target(
            &input,
            &dir.join("arr.wasm"),
            false,
            rc::Mode::Auto,
            rc::Policy::default(),
            Target::Wasm32,
        )
        .expect("wasm array in namespaced module");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v327_visibility_pub_exports_and_legacy() {
        // A file with any `pub fn` exports only those, in
        // both import forms; its private helper stays
        // callable inside the file and never collides
        // with the entry file's same-named function. A
        // legacy file with no `pub` exports everything,
        // exactly as before.
        let dir = test_dir("v327-visibility");
        write_source(
            &dir,
            "lib.grass",
            "fn helper(x) => x + 1\npub fn api(x) => helper(x) * 10\n",
        );
        write_source(&dir, "leg.grass", "fn legacy(x) => x + 2\n");
        let input = write_source(
            &dir,
            "main.grass",
            "import \"lib.grass\" as lib\nimport \"lib.grass\"\nimport \"leg.grass\"\nfn helper(x) => x + 1000\nfn main() {\n    print(lib.api(1))\n    print(api(2))\n    print(helper(1))\n    print(legacy(40))\n}\n",
        );
        let output = dir.join("prog");
        compile_file(&input, &output, false).expect("visibility compile");
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("20\n30\n1001\n42\n", 0));
        // Private through the alias, private through the
        // flat import, and private named unqualified
        // behind an alias: all say private, with the fix.
        for (name, src) in [
            (
                "m2.grass",
                "import \"lib.grass\" as lib\nfn main() { print(lib.helper(1)) }\n",
            ),
            (
                "m3.grass",
                "import \"lib.grass\"\nfn main() { print(helper(1)) }\n",
            ),
            (
                "m4.grass",
                "import \"lib.grass\" as lib\nfn main() { print(helper(1)) }\n",
            ),
        ] {
            let input = write_source(&dir, name, src);
            let diags =
                compile_file(&input, &dir.join("px"), false).expect_err("private must fail");
            assert!(
                diags[0].message.contains("is private")
                    && diags[0].message.contains("pub fn helper"),
                "{name}: {}",
                diags[0].message
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v327_visibility_shadow_duplicate_and_entry() {
        // Own private shadows a same-named exported flat
        // import inside its own file only; exported vs
        // exported is still a duplicate error; the entry
        // file's private function is not callable from a
        // flat-imported module, its pub one is.
        let dir = test_dir("v327-shadow");
        write_source(&dir, "dep.grass", "pub fn f(x) => x + 100\n");
        write_source(
            &dir,
            "mod.grass",
            "import \"dep.grass\"\nfn f(x) => x + 1\npub fn run(x) => f(x)\n",
        );
        let input = write_source(
            &dir,
            "main.grass",
            "import \"mod.grass\" as m\nimport \"dep.grass\"\nfn main() {\n    print(m.run(1))\n    print(f(1))\n}\n",
        );
        let output = dir.join("prog");
        compile_file(&input, &output, false).expect("shadow compile");
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("2\n101\n", 0));
        // Exported vs exported across flat imports: the
        // pre-v3.27 duplicate error, unchanged.
        write_source(&dir, "dep2.grass", "pub fn f(x) => x + 200\n");
        let input = write_source(
            &dir,
            "dup.grass",
            "import \"dep.grass\"\nimport \"dep2.grass\"\nfn main() { print(f(1)) }\n",
        );
        let diags = compile_file(&input, &dir.join("pd"), false).expect_err("duplicate exported");
        assert!(
            diags[0].message.contains("already defined"),
            "{}",
            diags[0].message
        );
        // Entry visibility: a flat module can call the
        // entry's pub function, not its private one.
        write_source(&dir, "caller.grass", "fn go(x) => open(x)\n");
        let input = write_source(
            &dir,
            "entry.grass",
            "import \"caller.grass\"\nfn secret(x) => x + 1\npub fn open(x) => secret(x) * 2\nfn main() { print(go(1)) }\n",
        );
        let output = dir.join("prog2");
        compile_file(&input, &output, false).expect("entry pub compile");
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("4\n", 0));
        write_source(&dir, "caller.grass", "fn go(x) => secret(x)\n");
        let diags =
            compile_file(&input, &dir.join("pe"), false).expect_err("entry private must fail");
        assert!(
            diags[0].message.contains("is private"),
            "{}",
            diags[0].message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v3272_flat_import_followed_by_pub_fn() {
        // Audit MEDIUM C-VIS-FLAT-IMPORT-PUB: a flat import
        // directly followed by `pub fn` was rejected by
        // parse_import's trailing-identifier check with a
        // misleading alias suggestion, in entry and module
        // files alike. `pub` there starts the next
        // top-level item; a stray `pub` keeps its own
        // diagnostic.
        let dir = test_dir("v3272-flat-pub");
        write_source(&dir, "base.grass", "fn base() => 40\n");
        write_source(
            &dir,
            "lib.grass",
            "import \"base.grass\"\npub fn api() => base() + 2\n",
        );
        let input = write_source(
            &dir,
            "main.grass",
            "import \"lib.grass\"\npub fn mine() => api()\nfn main() { print(mine()) }\n",
        );
        let output = dir.join("prog");
        compile_file(&input, &output, false).expect("flat import + pub fn compile");
        let (stdout, code) = run_binary(&output);
        assert_eq!((stdout.as_str(), code), ("42\n", 0));
        // Stray `pub` after an import: the pub diagnostic,
        // not the alias suggestion.
        let input = write_source(
            &dir,
            "stray.grass",
            "import \"lib.grass\"\npub helper() => 1\nfn main() { print(api()) }\n",
        );
        let diags = compile_file(&input, &dir.join("ps"), false).expect_err("stray pub");
        assert!(
            diags[0].message.contains("'pub' only marks"),
            "{}",
            diags[0].message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn audit381_nonregular_source_is_clean_diagnostic() {
        // MEDIUM CP3-NONREGULAR-UNBOUNDED-READ: a FIFO import
        // hung the compiler, a /dev/zero symlink OOMed it, for
        // imports and the entry file alike. Every source read
        // must reject non-regular files before reading.
        let dir = test_dir("audit381-nonregular");
        let fifo = dir.join("pipe.grass");
        assert!(Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        let input = write_source(
            &dir,
            "main.grass",
            "import \"pipe.grass\"\nfn main() { print(1) }\n",
        );
        let diags = compile_file(&input, &dir.join("p1"), false).expect_err("fifo import");
        assert!(
            diags[0].message.contains("not a regular file"),
            "{}",
            diags[0].message
        );
        std::os::unix::fs::symlink("/dev/zero", dir.join("zero.grass")).unwrap();
        let input = write_source(
            &dir,
            "main2.grass",
            "import \"zero.grass\"\nfn main() { print(1) }\n",
        );
        let diags = compile_file(&input, &dir.join("p2"), false).expect_err("dev-zero import");
        assert!(
            diags[0].message.contains("not a regular file"),
            "{}",
            diags[0].message
        );
        let diags = compile_file(&dir.join("zero.grass"), &dir.join("p3"), false)
            .expect_err("dev-zero entry");
        assert!(
            diags[0].message.contains("not a regular file"),
            "{}",
            diags[0].message
        );
        // Policy file is the same read class.
        let policy_fifo = dir.join("grass.policy");
        assert!(Command::new("mkfifo")
            .arg(&policy_fifo)
            .status()
            .unwrap()
            .success());
        let diags = parse_policy(&policy_fifo).expect_err("fifo policy");
        assert!(
            diags[0].message.contains("not a regular file"),
            "{}",
            diags[0].message
        );
        // Cycle chain displays canonical paths, no ./ spellings.
        write_source(&dir, "a.grass", "import \"./b.grass\"\nfn a() => 1\n");
        write_source(&dir, "b.grass", "import \"./a.grass\"\nfn b() => 2\n");
        let input = write_source(
            &dir,
            "main3.grass",
            "import \"./a.grass\"\nfn main() { print(a()) }\n",
        );
        let diags = compile_file(&input, &dir.join("p4"), false).expect_err("cycle");
        assert!(
            diags[0].message.contains("import cycle"),
            "{}",
            diags[0].message
        );
        assert!(!diags[0].message.contains("/./"), "{}", diags[0].message);
        let _ = std::fs::remove_dir_all(&dir);
    }
    // ---- CP4 data-structure cost (v3.9.0) ----

    #[test]
    fn cp4_map_index_order_delete_reinsert() {
        // Past the 16-entry index threshold: insertion order,
        // update keeps position, delete-then-reinsert appends,
        // alias insert/delete visible, and lookups stay correct
        // after deleting back below the threshold.
        let (stdout, code) = compile_and_run(
            "cp4-map-index",
            "fn main() {\n    m := {}\n    i := 0\n    while i < 100 {\n        m[concat(\"k\", to_string(i))] = i * 2\n        i = i + 1\n    }\n    print(len(m))\n    print(m[\"k0\"])\n    print(m[\"k99\"])\n    print(has(m, \"k50\"))\n    print(has(m, \"nope\"))\n    m[\"k50\"] = 999\n    print(m[\"k50\"])\n    print(len(m))\n    pos := 0\n    at := 0 - 1\n    for k in m {\n        if k == \"k50\" { at = pos }\n        pos = pos + 1\n    }\n    print(at)\n    print(del(m, \"k50\"))\n    print(has(m, \"k50\"))\n    print(del(m, \"k50\"))\n    m[\"k50\"] = 5\n    last := \"\"\n    for k in m { last = k }\n    print(last)\n    print(len(m))\n    alias := m\n    alias[\"new\"] = 7\n    print(m[\"new\"])\n    print(del(alias, \"new\"))\n    print(has(m, \"new\"))\n    i = 0\n    while i < 90 {\n        gone := del(m, concat(\"k\", to_string(i)))\n        i = i + 1\n    }\n    print(len(m))\n    print(m[\"k99\"])\n    print(has(m, \"k50\"))\n    for k in m { print(k) }\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "100\n0\n198\ntrue\nfalse\n999\n100\n50\ntrue\nfalse\nfalse\nk50\n100\n7\ntrue\nfalse\n10\n198\nfalse\nk90\nk91\nk92\nk93\nk94\nk95\nk96\nk97\nk98\nk99\n"
        );
    }

    #[test]
    fn cp4_map_index_growth_boundaries() {
        // Sizes straddling the index threshold (16), the first
        // load-factor rebuild (23 entries at capacity 32), and
        // the next (45 at capacity 64): every key resolves,
        // missing keys miss, duplicate literal keys update in
        // place past the threshold.
        let mut src = String::from("fn check(n) {\n    m := {}\n    i := 0\n    while i < n {\n        m[concat(\"k\", to_string(i))] = i\n        i = i + 1\n    }\n    total := 0\n    i = 0\n    while i < n {\n        total = total + m[concat(\"k\", to_string(i))]\n        i = i + 1\n    }\n    print(len(m))\n    print(total)\n    print(has(m, \"missing\"))\n    return total\n}\nfn main() {\n    t := 0\n");
        for n in [0, 1, 15, 16, 17, 22, 23, 24, 44, 45, 46, 100, 1000] {
            src.push_str(&format!("    t = check({n})\n"));
        }
        src.push_str(
            "    lit := {\"a\": 1, \"b\": 2, \"c\": 3, \"d\": 4, \"e\": 5, \"f\": 6, \"g\": 7, \"h\": 8, \"i\": 9, \"j\": 10, \"k\": 11, \"l\": 12, \"m\": 13, \"n\": 14, \"o\": 15, \"p\": 16, \"q\": 17, \"r\": 18, \"a\": 99}\n    print(len(lit))\n    print(lit[\"a\"])\n    first := \"\"\n    for k in lit {\n        if first == \"\" { first = k }\n    }\n    print(first)\n}\n",
        );
        let (stdout, code) = compile_and_run("cp4-map-boundaries", &src);
        assert_eq!(code, 0);
        let mut expected = String::new();
        for n in [0i64, 1, 15, 16, 17, 22, 23, 24, 44, 45, 46, 100, 1000] {
            expected.push_str(&format!("{n}\n{}\nfalse\n", n * (n - 1) / 2));
        }
        expected.push_str("18\n99\na\n");
        assert_eq!(stdout, expected);
    }

    #[test]
    fn cp4_map_index_counted_values() {
        // Counted (array) values past the threshold: update and
        // delete release the old value exactly once, an element
        // borrower stays valid, alias writes are visible.
        let (stdout, code) = compile_and_run(
            "cp4-map-counted",
            "fn main() {\n    m := {}\n    i := 0\n    while i < 50 {\n        m[concat(\"k\", to_string(i))] = [i]\n        i = i + 1\n    }\n    row := m[\"k7\"]\n    m[\"k7\"] = [700]\n    print(row)\n    print(m[\"k7\"])\n    print(del(m, \"k8\"))\n    print(has(m, \"k8\"))\n    alias := m\n    row2 := alias[\"k9\"]\n    row2[0] = 900\n    print(m[\"k9\"])\n    total := 0\n    for k in m { total = total + m[k][0] }\n    print(total)\n    print(len(m))\n}\n",
        );
        assert_eq!(code, 0);
        // sum 0..49 = 1225; k7: 7 -> 700 (+693), k8 removed (-8),
        // k9: 9 -> 900 (+891): 1225 + 693 - 8 + 891 = 2801.
        assert_eq!(stdout, "[7]\n[700]\ntrue\nfalse\n[900]\n2801\n49\n");
    }

    #[test]
    fn cp4_push_reuse_alias_safety() {
        // In-place append must be invisible to every other
        // observer: an alias, a container holding the array, an
        // element borrower, and the pushed value itself.
        let (stdout, code) = compile_and_run(
            "cp4-push-alias",
            "fn fresh() => [1, 2]\nfn main() {\n    a := []\n    i := 0\n    while i < 1000 {\n        a = push(a, i)\n        i = i + 1\n    }\n    print(len(a))\n    print(a[999])\n    b := a\n    a = push(a, 1000)\n    print(len(a))\n    print(len(b))\n    c := push(b, 555)\n    print(len(b))\n    print(len(c))\n    print(c[1000])\n    holder := [a]\n    a = push(a, 2000)\n    print(len(holder[0]))\n    print(len(a))\n    rows := []\n    i = 0\n    while i < 100 {\n        rows = push(rows, [i, i + 1])\n        i = i + 1\n    }\n    r0 := rows[0]\n    rows = push(rows, [1000])\n    print(r0)\n    print(len(rows))\n    print(rows[99])\n    x := [1, 2]\n    x = push(x, x[0])\n    print(x)\n    y := push(fresh(), 3)\n    y[0] = 9\n    print(y)\n    print(fresh())\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "1000\n999\n1001\n1000\n1000\n1001\n555\n1001\n1002\n[0, 1]\n101\n[99, 100]\n[1, 2, 1]\n[9, 2, 3]\n[1, 2]\n"
        );
    }

    #[test]
    fn cp4_push_capacity_boundaries() {
        // Lengths around every early capacity doubling stay
        // exact, interleaved with alias copies.
        let (stdout, code) = compile_and_run(
            "cp4-push-boundaries",
            "fn main() {\n    a := []\n    i := 0\n    while i < 40 {\n        a = push(a, i)\n        if len(a) == 1 || len(a) == 4 || len(a) == 5 || len(a) == 8 || len(a) == 9 || len(a) == 16 || len(a) == 17 || len(a) == 32 || len(a) == 33 {\n            snap := a\n            a = push(a, 1000 + i)\n            print(len(snap))\n            print(len(a))\n            print(a[len(a) - 1])\n        }\n        i = i + 1\n    }\n    total := 0\n    for v in a { total = total + v }\n    print(len(a))\n    print(total)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "1\n2\n1000\n4\n5\n1002\n8\n9\n1005\n16\n17\n1012\n32\n33\n1027\n45\n5826\n"
        );
    }

    #[test]
    fn cp4_concat_adopt_semantics() {
        // intern_adopt paths (concat/join/replace/path_join)
        // return the same strings, including the intern-hit
        // branch when the result already exists.
        let (stdout, code) = compile_and_run(
            "cp4-concat-adopt",
            "fn main() {\n    s := \"\"\n    i := 0\n    while i < 100 {\n        s = concat(s, \"ab\")\n        i = i + 1\n    }\n    print(len(s))\n    print(s == concat(s, \"\"))\n    print(concat(\"foo\", \"bar\"))\n    print(concat(\"foo\", \"bar\") == \"foobar\")\n    print(join(split(\"a,b,c\", \",\"), \"-\"))\n    print(join([\"x\", \"y\"], \"\"))\n    print(replace(\"aaa\", \"a\", \"bb\"))\n    print(replace(\"aaa\", \"a\", \"bb\") == \"bbbbbb\")\n    print(path_join(\"/tmp/\", \"x\"))\n    print(path_join(\"/tmp\", \"x\") == \"/tmp/x\")\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "200\ntrue\nfoobar\ntrue\na-b-c\nxy\nbbbbbb\ntrue\n/tmp/x\ntrue\n"
        );
    }

    #[test]
    fn cp4_map_lookup_perf_gate() {
        // Fail-at-base gate: 100k lookups in a 4000-entry map.
        // The linear scan measured ~29 us/lookup at this size
        // (BUILD-REPORT section 66 bench: 73 us at n=10000),
        // ~2.9 s total; the hash index runs in tens of ms.
        // The 1 s bound sits far above the indexed time and
        // far below the scan time, so load noise cannot flip it.
        let keys: Vec<String> = (0..4000).map(|i| format!("\"k{i}\"")).collect();
        let src = format!(
            "fn main() {{\n    keys := [{}]\n    m := {{}}\n    i := 0\n    while i < 4000 {{\n        m[keys[i]] = i\n        i = i + 1\n    }}\n    total := 0\n    r := 0\n    while r < 25 {{\n        i = 0\n        while i < 4000 {{\n            total = total + m[keys[i]]\n            i = i + 1\n        }}\n        r = r + 1\n    }}\n    print(total)\n}}\n",
            keys.join(", ")
        );
        let dir = test_dir("cp4-map-perf");
        let input = write_source(&dir, "prog.grass", &src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let start = std::time::Instant::now();
        let (stdout, code) = run_binary(&out);
        let elapsed = start.elapsed();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0);
        assert_eq!(stdout, "199950000\n");
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "map lookup perf gate: {elapsed:?} for 100k lookups in a 4000-entry map"
        );
    }

    #[test]
    fn cp4_push_perf_gate() {
        // Fail-at-base gate: building a 20000-element array by
        // repeated self-assignment push, 20 times. Exact-size
        // copying measured ~49 ms per 10000-build (section 66),
        // ~3.9 s at this size; capacity reuse runs in tens of
        // ms. Same 1 s bound logic as the map gate.
        let src = "fn main() {\n    total := 0\n    r := 0\n    while r < 20 {\n        a := []\n        i := 0\n        while i < 20000 {\n            a = push(a, i)\n            i = i + 1\n        }\n        total = total + len(a) + a[19999]\n        r = r + 1\n    }\n    print(total)\n}\n";
        let dir = test_dir("cp4-push-perf");
        let input = write_source(&dir, "prog.grass", src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let start = std::time::Instant::now();
        let (stdout, code) = run_binary(&out);
        let elapsed = start.elapsed();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0);
        assert_eq!(stdout, "799980\n");
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "push perf gate: {elapsed:?} for 20 builds of 20000 by push"
        );
    }

    // ---- CP5 numbers: f64 float scalar (v3.10.0) ----
    // Fail-at-base: every program below uses float literals or
    // the new builtins, which the v3.9.0 lexer/parser reject.

    #[test]
    fn cp5_float_literals_and_arithmetic() {
        let (stdout, code) = compile_and_run(
            "cp5-float-arith",
            "fn main() {\n print(1.5)\n print(1e3)\n print(1.5e-3)\n print(1E+3)\n print(1.5 + 2.25)\n print(5.0 - 8.0)\n print(2.5 * 4.0)\n print(7.0 / 2.0)\n print(-1.5)\n print(-(1.5 + 1.5))\n print(0.1 + 0.2)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "1.5\n1000.0\n0.0015\n1000.0\n3.75\n-3.0\n10.0\n3.5\n-1.5\n-3.0\n0.30000000000000004\n"
        );
    }

    #[test]
    fn cp5_float_ieee_edges() {
        // Division by zero is IEEE inf/nan, NaN comparisons
        // are false except !=, -0.0 == 0.0, % is fmod
        // (sign of the dividend).
        let (stdout, code) = compile_and_run(
            "cp5-float-ieee",
            "fn main() {\n nan := 0.0 / 0.0\n print(1.0 / 0.0)\n print(-1.0 / 0.0)\n print(1.0 / -0.0)\n print(nan)\n print(nan == nan)\n print(nan != nan)\n print(nan < 1.0)\n print(nan >= 1.0)\n print(-0.0 == 0.0)\n print(5.5 % 2.0)\n print(-5.5 % 2.0)\n print(5.5 % -2.0)\n print(5.5 % 0.0)\n print(5.5 % (1.0 / 0.0))\n print((1.0 / 0.0) % 2.0)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "inf\n-inf\n-inf\nnan\nfalse\ntrue\nfalse\nfalse\ntrue\n1.5\n-1.5\n1.5\nnan\n5.5\nnan\n"
        );
    }

    #[test]
    fn cp5_float_print_format() {
        // Deterministic shortest-round-trip printing: fixed
        // notation for ordinary magnitudes, scientific at
        // 1e16 / below 1e-4, fraction always visible.
        let (stdout, code) = compile_and_run(
            "cp5-float-print",
            "fn main() {\n print(2.0)\n print(100.0)\n print(1000000.0)\n print(1234567.0)\n print(0.0001)\n print(0.00001)\n print(1e15)\n print(1e16)\n print(-0.0)\n print(1.7976931348623157e308)\n print(5e-324)\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "2.0\n100.0\n1000000.0\n1234567.0\n0.0001\n1e-05\n1000000000000000.0\n1e+16\n-0.0\n1.7976931348623157e+308\n5e-324\n"
        );
    }

    #[test]
    fn cp5_float_containers_and_functions() {
        let (stdout, code) = compile_and_run(
            "cp5-float-containers",
            "fn double(x) => x * 2.0\nfn id(x) => x\nfn main() {\n a := [1.5, 2.0]\n a = push(a, 0.25)\n a[0] = 9.5\n print(a)\n print(a[1] + a[2])\n m := {\"x\": 0.5, \"y\": 2.0}\n print(m)\n print(m[\"x\"] + m[\"y\"])\n for v in a { print(v) }\n print(double(1.5))\n print(id(2.5))\n print(id(3))\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "[9.5, 2.0, 0.25]\n2.25\n{\"x\": 0.5, \"y\": 2.0}\n2.5\n9.5\n2.0\n0.25\n3.0\n2.5\n3\n"
        );
    }

    #[test]
    fn cp5_float_conversions() {
        // to_float rounds to nearest (2^53+1 loses the 1);
        // float_to_int truncates toward zero and saturates.
        let (stdout, code) = compile_and_run(
            "cp5-float-convert",
            "fn main() {\n print(to_float(3))\n print(to_float(-7))\n print(to_float(9007199254740993))\n print(float_to_int(2.9))\n print(float_to_int(-2.9))\n print(float_to_int(0.0 / 0.0))\n print(float_to_int(1.0 / 0.0))\n print(float_to_int(-1.0 / 0.0))\n print(float_to_int(9223372036854775807.0))\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "3.0\n-7.0\n9007199254740992.0\n2\n-2\n0\n9223372036854775807\n-9223372036854775808\n9223372036854775807\n"
        );
    }

    #[test]
    fn cp5_float_mixing_is_compile_error() {
        for (name, src, needle) in [
            (
                "cp5-mix-add",
                "fn main() { print(1 + 1.5) }\n",
                "cannot mix an integer and a float",
            ),
            (
                "cp5-mix-eq",
                "fn main() { print(1 == 1.0) }\n",
                "to_float(...) or float_to_int(...)",
            ),
            (
                "cp5-mix-array",
                "fn main() { a := [1.5, 2] print(a) }\n",
                "array elements must all have the same type",
            ),
            (
                "cp5-mix-map",
                "fn main() { m := {\"a\": 1.5, \"b\": 2} print(m) }\n",
                "map values must all have the same type",
            ),
            (
                "cp5-mix-assign",
                "fn main() { x := 1.5 x = 2 }\n",
                "to_float(...) or float_to_int(...)",
            ),
            (
                "cp5-mix-index",
                "fn main() { a := [1.5] print(a[0.0]) }\n",
                "an array index must be an integer",
            ),
            (
                "cp5-mix-json-from",
                "fn main() { print(json_from_int(1.5)) }\n",
                "json_from_float(...)",
            ),
            (
                "cp5-mix-to-float",
                "fn main() { print(to_float(1.5)) }\n",
                "to_float(...) needs an integer",
            ),
        ] {
            let dir = test_dir(name);
            let input = write_source(&dir, "bad.grass", src);
            let diags = compile_file(&input, &dir.join("out"), false)
                .expect_err("int/float mixing must fail");
            assert!(
                diags[0].message.contains(needle),
                "{name}: {:?} lacks {needle:?}",
                diags[0].message
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn cp5_float_literal_bounds() {
        // Overflow to infinity is a clean diagnostic;
        // underflow to zero/subnormal is accepted; malformed
        // forms name the fix.
        for (name, src, needle) in [
            (
                "cp5-lit-overflow",
                "fn main() { print(1e999) }\n",
                "float literal '1e999' is out of range",
            ),
            (
                "cp5-lit-dot",
                "fn main() { print(1.) }\n",
                "digit after '.'",
            ),
            (
                "cp5-lit-leading-dot",
                "fn main() { print(.5) }\n",
                "write '0.5', not '.5'",
            ),
            (
                "cp5-lit-exp-sign",
                "fn main() { print(1e+) }\n",
                "digit after the sign",
            ),
        ] {
            let dir = test_dir(name);
            let input = write_source(&dir, "bad.grass", src);
            let diags = compile_file(&input, &dir.join("out"), false)
                .expect_err("bad float literal must fail");
            assert!(
                diags[0].message.contains(needle),
                "{name}: {:?} lacks {needle:?}",
                diags[0].message
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
        let (stdout, code) = compile_and_run(
            "cp5-lit-underflow",
            "fn main() { print(1e-999) print(-1e-999) }\n",
        );
        assert_eq!((stdout.as_str(), code), ("0.0\n-0.0\n", 0));
    }

    #[test]
    fn cp5_json_float_kind_roundtrip() {
        let (stdout, code) = compile_and_run(
            "cp5-json-float",
            "fn main() {\n v := json_parse(\"{\\\"a\\\": 1.5, \\\"b\\\": 2, \\\"c\\\": 2.0, \\\"d\\\": 1e3, \\\"e\\\": -0.0}\")\n print(json_kind(json_get(v, \"a\")))\n print(json_kind(json_get(v, \"b\")))\n print(json_as_float(json_get(v, \"a\")))\n print(json_stringify(v))\n print(json_stringify(json_from_float(2.0)))\n print(json_as_float(json_parse(\"-0.0\")))\n print(json_parse(\"[1.5, 2]\"))\n}\n",
        );
        assert_eq!(code, 0);
        assert_eq!(
            stdout,
            "float\nint\n1.5\n{\"a\":1.5,\"b\":2,\"c\":2.0,\"d\":1000.0,\"e\":-0.0}\n2.0\n-0.0\n[1.5,2]\n"
        );
    }

    #[test]
    fn cp5_json_float_strict_accessors() {
        for (name, src, want) in [
            ("cp5-json-as-int-float",
             "fn main() { print(json_as_int(json_parse(\"1.5\"))) }\n",
             "grass: json_as_int needs an int (found float; use json_as_float(v), then float_to_int(...) if truncation is intended)\n"),
            ("cp5-json-as-float-int",
             "fn main() { print(json_as_float(json_parse(\"2\"))) }\n",
             "grass: json_as_float needs a float (found int; use to_float(json_as_int(v)) if conversion is intended)\n"),
            ("cp5-json-from-inf",
             "fn main() { print(json_from_float(1.0 / 0.0)) }\n",
             "grass: json_from_float needs a finite float (JSON has no inf/nan; check the value before constructing)\n"),
            ("cp5-json-from-nan",
             "fn main() { print(json_from_float(0.0 / 0.0)) }\n",
             "grass: json_from_float needs a finite float (JSON has no inf/nan; check the value before constructing)\n"),
        ] {
            let (stdout, stderr, code) = compile_and_run_capture(name, src);
            assert_eq!(
                (stdout.as_str(), stderr.as_str(), code),
                ("", want, 1),
                "{name}"
            );
        }
    }

    #[test]
    fn cp5_float_inference_defaults() {
        // An unpinned numeric function defaults to integer
        // (pre-float behaviour); pinning with a float literal
        // makes it a float function. Polymorphic equality
        // instantiated at float is refused (word compare is
        // not IEEE equality).
        for (name, src, needle) in [
            (
                "cp5-infer-int-default",
                "fn f(x) => x + x\nfn main() { print(f(1.5)) }\n",
                "argument to 'f' is a float but the function expects an integer",
            ),
            (
                "cp5-infer-poly-eq",
                "fn eq(a, b) => a == b\nfn main() { print(eq(1.5, 1.5)) }\n",
                "cannot compare floats with '==' here",
            ),
        ] {
            let dir = test_dir(name);
            let input = write_source(&dir, "bad.grass", src);
            let diags = compile_file(&input, &dir.join("out"), false)
                .expect_err("inference bound must fail");
            assert!(
                diags[0].message.contains(needle),
                "{name}: {:?} lacks {needle:?}",
                diags[0].message
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
        let (stdout, code) = compile_and_run(
            "cp5-infer-pinned",
            "fn f(x) => x + 0.0\nfn g(x) => x + x\nfn main() { print(f(1.5)) print(g(2)) }\n",
        );
        assert_eq!((stdout.as_str(), code), ("1.5\n4\n", 0));
    }

    #[test]
    fn cp6_assert_and_float_to_string() {
        let (stdout, code) = compile_and_run(
            "cp6-assert-ok",
            "fn main() {\n print(assert(1 + 1 == 2, \"add\"))\n print(float_to_string(0.1 + 0.2))\n print(float_to_string(2.0))\n print(concat(\"x=\", float_to_string(1.0 / 0.0)))\n}\n",
        );
        assert_eq!(
            (stdout.as_str(), code),
            ("true\n0.30000000000000004\n2.0\nx=inf\n", 0)
        );
    }

    #[test]
    fn v12_math_builtins_native() {
        // v1.2 math: exact values incl. NaN/-inf edges and
        // round half away from zero. The wasm twin asserts
        // the identical output (cross-target parity).
        let (stdout, code) = compile_and_run("v12-math", "fn main() { print(pow(2.0, 3.0)) print(sqrt(16.0)) print(log(10.0)) print(exp(2.0)) print(floor(3.8)) print(ceil(3.2)) print(round(-2.5)) print(round(2.5)) print(abs(-10)) print(abs(-1.5)) print(min(10, 20)) print(max(1.5, 2.5)) print(sin(0.0)) print(cos(0.0)) print(tan(0.0)) print(atan2(1.0, 1.0)) print(PI) print(E) print(sqrt(-1.0)) print(log(0.0)) }\n");
        assert_eq!((stdout.as_str(), code), ("8.0\n4.0\n2.302585092994046\n7.38905609893065\n3.0\n4.0\n-3.0\n3.0\n10\n1.5\n10\n2.5\n0.0\n1.0\n0.0\n0.7853981633974483\n3.141592653589793\n2.718281828459045\nnan\n-inf\n", 0));
        // Mixing int/float in min is a compile error.
        let dir = test_dir("v12-math-mix");
        let input = write_source(&dir, "bad.grass", "fn main() { print(min(1, 2.0)) }\n");
        let diags = compile_file(&input, &dir.join("out"), false).expect_err("mix must fail");
        assert!(
            diags[0].message.contains("min(...)"),
            "{:?}",
            diags[0].message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn v14_rng_deterministic_replay_native() {
        // v1.4 RNG: explicit-seed splitmix64 golden values,
        // save/restore via rng_seed's previous-state return,
        // and replay from initial state + action sequence:
        // 10000 economy/combat ticks, twice, identical and
        // golden. The wasm twin asserts the identical
        // output (cross-target golden parity).
        let (stdout, code) = compile_and_run("v14-rng", "fn simulate(seed, ticks, actions) {\n saved := rng_seed(seed)\n gold := 100\n hp := 1000\n kills := 0\n i := 0\n while i < ticks {\n  act := actions[i % len(actions)]\n  if act == 0 { gold = gold + rng_range(10) } else { if act == 1 { hp = hp - rng_range(7) if hp <= 0 { kills = kills + 1 hp = 1000 } } else { gold = gold - 3 hp = hp + rng_range(5) } }\n  i = i + 1\n }\n restored := rng_seed(saved)\n return [gold, hp, kills, restored]\n}\nfn main() {\n print(rng_seed(42))\n print(rng_next()) print(rng_next()) print(rng_next())\n print(rng_seed(42))\n i := 0 while i < 5 { print(rng_range(100)) i = i + 1 }\n print(rng_seed(42)) print(rng_float())\n a := simulate(1234, 10000, [0, 1, 1, 2, 0, 1])\n b := simulate(1234, 10000, [0, 1, 1, 2, 0, 1])\n print(a) print(b)\n print(assert(a[0] == b[0] && a[1] == b[1] && a[2] == b[2], \"replay diverged\"))\n}\n");
        assert_eq!((stdout.as_str(), code), ("0\n-4767286540954276203\n2949826092126892291\n5139283748462763858\n-2691343689449507735\n13\n91\n58\n64\n50\n1663341875487337619\n0.7415648787718233\n[10257, 529, 11, 6269817706955864354]\n[10257, 529, 11, 6269817706955864354]\ntrue\n", 0));
        // Non-positive bound is a clean fatal, not a hang
        // or a modulo-by-zero trap.
        let (stdout, stderr, code) =
            compile_and_run_capture("v14-rng-bound", "fn main() { print(rng_range(0)) }\n");
        assert_eq!(stdout, "");
        assert_eq!(code, 1);
        assert!(
            stderr.contains("rng_range bound must be positive"),
            "stderr: {stderr:?}"
        );
        // Float seed is a compile error naming the type.
        let dir = test_dir("v14-rng-type");
        let input = write_source(&dir, "bad.grass", "fn main() { print(rng_seed(1.5)) }\n");
        let diags =
            compile_file(&input, &dir.join("out"), false).expect_err("float seed must fail");
        assert!(
            diags[0].message.contains("rng_seed(...)"),
            "{:?}",
            diags[0].message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cp6_assert_failure_names_location() {
        let (stdout, stderr, code) = compile_and_run_capture(
            "cp6-assert-fail",
            "fn main() {\n print(\"before\")\n print(assert(2 < 1, \"boom\"))\n print(\"after\")\n}\n",
        );
        assert_eq!(stdout, "before\n");
        assert_eq!(code, 1);
        assert!(
            stderr.contains("assertion failed at ") && stderr.contains(":3: boom\n"),
            "stderr: {stderr:?}"
        );
    }

    #[test]
    fn cp6_assert_type_and_literal_diag() {
        for (name, src, needle) in [
            (
                "cp6-assert-cond",
                "fn main() { print(assert(1, \"x\")) }\n",
                "assert(...) needs true/false",
            ),
            (
                "cp6-assert-msg",
                "fn main() { print(assert(true, 1)) }\n",
                "assert(...) needs a string",
            ),
            (
                "cp6-fts-int",
                "fn main() { print(float_to_string(1)) }\n",
                "float_to_string(...) needs a float",
            ),
            (
                "cp6-lit-huge",
                "fn main() { print(999999999999999999999999999999999999) }\n",
                "not an exact substitute",
            ),
        ] {
            let dir = test_dir(name);
            let input = write_source(&dir, "bad.grass", src);
            let diags = compile_file(&input, &dir.join("out"), false).expect_err("must fail");
            assert!(
                diags[0].message.contains(needle),
                "{name}: {:?} lacks {needle:?}",
                diags[0].message
            );
            assert!(
                diags[0].message.len() < 300,
                "{name}: diagnostic floods: {:?}",
                diags[0].message
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn exec_argv_no_shell_and_errors() {
        // v3.14 exec(cmd, args): argv array only, never a
        // shell — metacharacters arrive as literal bytes
        // (the $(touch pwned) argument creates nothing),
        // nonzero code is data, spawn failure / empty cmd
        // / over-cap output / non-UTF-8 output are error
        // values, and error text never echoes the command.
        use std::os::unix::fs::PermissionsExt;
        let dir = test_dir("exec-argv");
        for (name, body) in [
            (
                "helper.sh",
                "#!/bin/sh\nprintf 'arg1=[%s] arg2=[%s]\\n' \"$1\" \"$2\"\nprintf 'oops\\n' >&2\nexit 3\n",
            ),
            (
                "big.sh",
                "#!/bin/sh\nhead -c 5000000 /dev/zero | tr '\\0' 'a'\n",
            ),
            ("bin.sh", "#!/bin/sh\nprintf 'a\\377b\\n'\n"),
        ] {
            std::fs::write(dir.join(name), body).unwrap();
            std::fs::set_permissions(
                dir.join(name),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        let d = dir.display();
        let src = format!(
            "fn main() {{\n \
             print(exec(\"{d}/helper.sh\", [\"a;b\", \"$(touch pwned)\"]))\n \
             print(exec(\"echo\", [\"hi; there\"]))\n \
             print(exec(\"\", []))\n \
             print(exec(\"/nonexistent-grass-xyz\", []))\n \
             print(exec(\"{d}/big.sh\", []))\n \
             print(exec(\"{d}/bin.sh\", []))\n}}\n"
        );
        let input = write_source(&dir, "prog.grass", &src);
        let out = dir.join("prog");
        compile_file(&input, &out, false).expect("program must compile");
        let mut cmd = Command::new(&out);
        cmd.current_dir(&dir);
        let (stdout, _stderr, code) = run_capture(cmd, &dir, 60);
        let pwned = dir.join("pwned").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0, "stdout: {stdout}");
        assert!(!pwned, "shell metacharacters must stay literal");
        assert_eq!(
            stdout,
            "{\"ok\":true,\"code\":3,\"stdout\":\"arg1=[a;b] arg2=[$(touch pwned)]\\n\",\"stderr\":\"oops\\n\"}\n\
             {\"ok\":true,\"code\":0,\"stdout\":\"hi; there\\n\",\"stderr\":\"\"}\n\
             {\"error\":\"exec failed: empty command\"}\n\
             {\"error\":\"exec failed: No such file or directory\"}\n\
             {\"error\":\"exec failed: stdout too large (limit 4 MiB)\"}\n\
             {\"error\":\"exec failed: output is not valid UTF-8 text\"}\n"
        );
    }

    #[test]
    fn exec_type_rejects_shell_string() {
        // v3.14: there is no shell-string form to fall
        // back to — one argument is a parse error, a
        // string second argument is a type error naming
        // the argv array, and non-string elements fail.
        for (name, src, needle) in [
            (
                "exec-one-arg",
                "fn main() { print(exec(\"ls -la\")) }\n",
                "between the arguments in exec(...)",
            ),
            (
                "exec-string-args",
                "fn main() { print(exec(\"ls\", \"-la\")) }\n",
                "exec(...) needs an array of strings",
            ),
            (
                "exec-int-elem",
                "fn main() { print(exec(\"ls\", [1])) }\n",
                "exec(...) needs an array of strings",
            ),
            (
                "exec-int-cmd",
                "fn main() { print(exec(1, [])) }\n",
                "exec(...) needs a string",
            ),
        ] {
            let dir = test_dir(name);
            let input = write_source(&dir, "bad.grass", src);
            let diags = compile_file(&input, &dir.join("out"), false).expect_err("must fail");
            assert!(
                diags[0].message.contains(needle),
                "{name}: {:?} lacks {needle:?}",
                diags[0].message
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn diagnose_checks_unsaved_buffer_and_relative_imports() {
        // v3.17 LSP-lite: the entry text is the caller's
        // buffer, not the file on disk — a clean buffer
        // over a broken saved file diagnoses clean, a
        // broken buffer over a clean saved file reports
        // the buffer's error at the document path, and
        // imports still resolve relative to the document.
        // Nothing is written: no output binary appears.
        let dir = test_dir("diagnose-buffer");
        write_source(&dir, "lib.grass", "fn double(x) => x * 2\n");
        let input = write_source(&dir, "main.grass", "fn main() { print(nope) }\n");
        let clean = "import \"lib.grass\"\nfn main() { print(double(21)) }\n";
        let diags = diagnose_source(&input, clean.to_string());
        assert!(
            diags.is_empty(),
            "clean buffer must diagnose clean: {diags:?}"
        );
        // The saved file is untouched and still broken:
        // diagnose read the buffer, never the disk entry.
        let saved = std::fs::read_to_string(&input).unwrap();
        assert!(saved.contains("nope"), "saved file changed: {saved:?}");
        let broken = "import \"lib.grass\"\nfn main() { print(double(\"x\")) }\n";
        let diags = diagnose_source(&input, broken.to_string());
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].file, input.display().to_string());
        assert_eq!(diags[0].line, 2);
        // A document that does not exist yet (unsaved new
        // file) still diagnoses, imports relative to its
        // would-be directory.
        let fresh = dir.join("fresh.grass");
        let diags = diagnose_source(&fresh, clean.to_string());
        assert!(diags.is_empty(), "unsaved new doc: {diags:?}");
        // An error inside an imported file names that file.
        write_source(&dir, "lib.grass", "fn double(x) => x + \"s\"\n");
        let diags = diagnose_source(&input, clean.to_string());
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(
            diags[0].file.ends_with("lib.grass"),
            "import error must name the import: {diags:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn diagnose_args_and_column_semantics() {
        // diagnose takes only the document path; output,
        // policy, mode and --diagnostics-json (the output
        // is always JSON) are usage errors, like deps.
        assert!(matches!(
            parse_args(&["diagnose".into(), "main.grass".into()]),
            Ok(Action::Diagnose { .. })
        ));
        for bad in [
            vec!["diagnose"],
            vec!["diagnose", "main.grass", "-o", "x"],
            vec!["diagnose", "main.grass", "--diagnostics-json"],
            vec!["diagnose", "main.grass", "--mode", "auto"],
            vec!["diagnose", "main.grass", "--policy", "grass.policy"],
            vec!["deps", "main.grass", "--mode", "auto"],
        ] {
            let args: Vec<String> = bad.iter().map(|s| s.to_string()).collect();
            assert!(parse_args(&args).is_err(), "{bad:?} must be rejected");
        }
        // Column semantics the LSP shell converts from:
        // 1-based Unicode scalar (char) columns, not
        // bytes and not UTF-16 units. The emoji before
        // the error is one scalar (two UTF-16 units,
        // four bytes): the unknown name starts at
        // scalar column 25 on its line.
        let dir = test_dir("diagnose-column");
        let input = dir.join("main.grass");
        let src = "fn main() { print(\"\u{1f331}\" + nope) }\n";
        let diags = diagnose_source(&input, src.to_string());
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!((diags[0].line, diags[0].column), (1, 25), "{diags:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
