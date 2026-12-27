//! C runtime object cache (v3.26.0).
//!
//! Programs that use json_*/http_*/sys/float/clone builtins link
//! an embedded C runtime. Before v3.26.0 every compile handed the
//! runtime source to `cc` again, so a one-line edit recompiled
//! tens of thousands of lines of C that had not changed. This
//! module caches the compiled runtime *object* and reuses it
//! only when everything that decides the object is unchanged.
//!
//! The cache key is a SHA-256 over, length-prefixed:
//! - the cache format version and the grassc version;
//! - the runtime name and its exact embedded source bytes;
//! - the host OS/architecture grassc was built for;
//! - the logical compile argv (`cc -c <name>.c -o <object>
//!   -MD -MF <depfile>`; no optimisation or std flag is passed,
//!   exactly the defaults the old compile-and-link used);
//! - the C compiler identity: the `CC` variable exactly as set
//!   (absent is not present-empty), the resolved path and its
//!   canonical path, a hash of the resolved file's contents,
//!   and bounded `--version` / `-dumpmachine` /
//!   `-print-search-dirs` probe output, plus the resolved
//!   `cc1`/`as` subtools' contents when `-print-prog-name`
//!   names a file that can be hashed;
//! - the driver environment: the same exact-name list and
//!   machinery-owned prefixes the Go test cache hashes
//!   (cmd/grass/main.go driverEnvNames/driverEnvPrefixes),
//!   present-empty distinct from absent, plus the working
//!   directory when a relevant variable holds a relative path
//!   (so relative include/library search cannot silently
//!   resolve differently under a cached object).
//!
//! Headers are not in the key because they are discovered by
//! compiling: the compile runs with `-MD -MF`, and the manifest
//! stored beside the object records every dependency file the
//! compiler read (the runtime source itself excluded; its hash
//! is in the key) with its byte count and SHA-256. A hit
//! re-hashes every dependency, the object, and the manifest's
//! own consistency (key, counts, bounds, ELF relocatable
//! shape). Any mismatch, truncation, corruption, missing file,
//! or unparsable manifest is a miss and a fresh compile —
//! never a wrong link. The bytes linked are the bytes that
//! were verified: a hit is copied to a unique temp file beside
//! the program object before linking, so eviction or another
//! writer cannot swap the object between check and link.
//!
//! Writes are atomic: object and manifest each go to a unique
//! `create_new` temp file in the cache directory, are fsynced,
//! renamed over the entry, and the directory is fsynced. The
//! object lands before the manifest, so a crash or a racing
//! writer can only produce a pair whose hashes disagree — a
//! miss, not a stale hit. There is deliberately no
//! cross-process compile lock: two cold compiles of the same
//! runtime may both do the work and both store; correctness
//! does not need the lock, only the duplicate work is wasted.
//!
//! The cache is bounded: at most 64 entries and 128 MiB of
//! entry files, enforced by an oldest-first eviction sweep
//! after each store (a hit refreshes the manifest mtime, so
//! eviction is least-recently-used in practice). Objects over
//! 32 MiB, manifests over 1 MiB, more than 512 dependencies,
//! or a dependency over 64 MiB are simply not cached. Foreign
//! files in the directory are never deleted; the bound covers
//! files matching the entry pattern, so a directory someone
//! else fills with other files is outside the claim.
//!
//! Location: `$GRASS_RUNTIME_CACHE_DIR` when set (empty
//! disables), else `$XDG_CACHE_HOME/grass/runtime-objects-v1`
//! (a relative XDG_CACHE_HOME is ignored, per the XDG spec),
//! else `$HOME/.cache/grass/runtime-objects-v1`. No usable
//! home means no cache, not an error.
//! `GRASS_RUNTIME_CACHE=0|off|no|false` disables the cache
//! entirely, as does a set `DEPENDENCIES_OUTPUT` or
//! `SUNPRO_DEPENDENCIES` (our explicit `-MF` would otherwise
//! silently override where gcc writes its dependency file,
//! including its failure on an unwritable path). Every cache failure — unwritable directory,
//! unresolvable compiler, failed probe, failed store —
//! degrades to compiling the runtime fresh, exactly as
//! v3.25.2 did; the cache can make a build faster, never
//! make it fail, and never mask a compiler failure (a fresh
//! compile that fails reports the compiler's own output; if
//! the `-MD` form fails, the plain form is retried so a `cc`
//! without `-MD` support keeps working, uncached).
//!
//! Honest limits, stated: the cache directory is trusted like
//! `$HOME` itself. The leaf directory is made 0700 and a
//! symlinked leaf (or one that cannot be made private) is
//! refused, but a
//! writer who can already write the cache directory can plant
//! a consistent object+manifest pair (the manifest hash is an
//! integrity check, not a MAC), exactly as anyone who can
//! write `.grass-test-cache.json` can forge a pass. Point
//! `GRASS_RUNTIME_CACHE_DIR` only at a private directory, or
//! disable the cache. A compiler wrapper that dispatches to
//! different real compilers based on state outside the hashed
//! environment and probe output (a file it reads, the clock)
//! can also defeat the key; the probes capture what the
//! wrapper reports, not what it secretly does. Subtools other
//! than `cc1`/`as`, and files the compiler reads that its
//! depfile does not list (specs files, config files), are
//! covered only insofar as the compiler identity, search
//! dirs, and environment capture them. Non-ELF objects and
//! non-Unix hosts are not cached.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

/// One embedded C runtime: its base name (`json_runtime`) and
/// the exact source grassc embeds.
pub struct RuntimeSpec {
    pub name: &'static str,
    pub source: &'static str,
}

const CACHE_FORMAT: &str = "grass-runtime-object-cache-v1";
const MAX_ENTRIES: usize = 64;
const MAX_CACHE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_OBJECT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_DEPS: usize = 512;
const MAX_DEP_BYTES: u64 = 64 * 1024 * 1024;
const MAX_COMPILER_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PROBE_BYTES: u64 = 64 * 1024;
const MAX_LOG_BYTES: u64 = 256 * 1024;
const COMPILE_TIMEOUT_SECS: u64 = 120;
const PROBE_TIMEOUT_SECS: u64 = 10;

/// Where the cache lives and its bounds. `dir: None` disables
/// caching; runtimes compile fresh on every build.
pub struct CacheConfig {
    pub dir: Option<PathBuf>,
    max_entries: usize,
    max_bytes: u64,
    max_object_bytes: u64,
}

impl CacheConfig {
    pub fn from_env() -> CacheConfig {
        // DEPENDENCIES_OUTPUT / SUNPRO_DEPENDENCIES steer
        // where gcc writes its dependency file (and fail the
        // compile when that path is unwritable, even empty).
        // Our explicit -MF would silently override them, so
        // their presence disables the cache and the runtime
        // compiles plain, exactly as v3.25.2 behaved.
        let depfile_env = std::env::var_os("DEPENDENCIES_OUTPUT").is_some()
            || std::env::var_os("SUNPRO_DEPENDENCIES").is_some();
        let disabled = depfile_env
            || std::env::var_os("GRASS_RUNTIME_CACHE")
                .map(|v| {
                    let v = v.to_string_lossy().to_ascii_lowercase();
                    matches!(v.as_str(), "0" | "off" | "no" | "false")
                })
                .unwrap_or(false);
        let dir = if disabled {
            None
        } else if let Some(custom) = std::env::var_os("GRASS_RUNTIME_CACHE_DIR") {
            if custom.is_empty() {
                None
            } else {
                Some(PathBuf::from(custom))
            }
        } else if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty() && Path::new(v).is_absolute())
        {
            Some(PathBuf::from(xdg).join("grass").join("runtime-objects-v1"))
        } else {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| {
                    PathBuf::from(home)
                        .join(".cache")
                        .join("grass")
                        .join("runtime-objects-v1")
                })
        };
        CacheConfig {
            dir,
            max_entries: MAX_ENTRIES,
            max_bytes: MAX_CACHE_BYTES,
            max_object_bytes: MAX_OBJECT_BYTES,
        }
    }

    #[cfg(test)]
    fn for_test(dir: Option<PathBuf>) -> CacheConfig {
        CacheConfig {
            dir,
            max_entries: MAX_ENTRIES,
            max_bytes: MAX_CACHE_BYTES,
            max_object_bytes: MAX_OBJECT_BYTES,
        }
    }
}

// SHA-256 (FIPS 180-4), hand-rolled incremental: the compiler
// has no crypto dependency. Pinned by known-answer tests;
// main.rs's package-pin check shares this implementation.
pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total: u64,
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Sha256 {
    pub fn new() -> Sha256 {
        Sha256 {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) = (
            self.h[0], self.h[1], self.h[2], self.h[3], self.h[4], self.h[5], self.h[6], self.h[7],
        );
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, value) in self.h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }

    /// Feed one length-prefixed field, so field boundaries can
    /// never blur ("ab"+"c" hashes differently from "a"+"bc").
    pub fn field(&mut self, data: &[u8]) {
        self.update(&(data.len() as u64).to_be_bytes());
        self.update(data);
    }

    pub fn finish_hex(mut self) -> String {
        let bit_len = self.total.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buf_len != 56 {
            self.update(&[0]);
        }
        // The length block must not count toward `total`; feed
        // it through the buffer directly.
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);
        self.h.iter().map(|word| format!("{word:08x}")).collect()
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finish_hex()
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Hash a regular file's contents, streaming, bounded. Follows
/// symlinks (headers and `cc` are commonly symlinks). Returns
/// (hex, byte count); None on any doubt.
fn hash_file_bounded(path: &Path, cap: u64) -> Option<(String, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > cap {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut h = Sha256::new();
    let mut total: u64 = 0;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > cap {
            return None;
        }
        h.update(&chunk[..n]);
    }
    Some((h.finish_hex(), total))
}

/// Read a cache entry file: a regular file, never a symlink
/// leaf, bounded. None on any doubt.
fn read_entry_file(path: &Path, cap: u64) -> Option<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > cap {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut data = Vec::new();
    file.by_ref().take(cap + 1).read_to_end(&mut data).ok()?;
    if data.len() as u64 > cap {
        return None;
    }
    Some(data)
}

fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{}-{}-{}", std::process::id(), nanos, n)
}

/// Run a command with stdout+stderr to a log file (no pipe to
/// deadlock on) and a hard deadline, the same shape as the
/// link step. Err distinguishes spawn failure (the compiler
/// is not there) from timeout.
enum RunError {
    Spawn(std::io::Error),
    Timeout,
    Wait(std::io::Error),
}

fn run_to_log(
    program: &str,
    args: &[&std::ffi::OsStr],
    log_path: &Path,
    timeout_secs: u64,
) -> Result<ExitStatus, RunError> {
    let log = std::fs::File::create(log_path).map_err(RunError::Spawn)?;
    let log_err = log.try_clone().map_err(RunError::Spawn)?;
    let mut child = Command::new(program)
        .args(args)
        .stdout(log)
        .stderr(log_err)
        .spawn()
        .map_err(RunError::Spawn)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(RunError::Timeout);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => return Err(RunError::Wait(e)),
        }
    }
}

fn read_log_bounded(path: &Path) -> String {
    let mut data = Vec::new();
    if let Ok(mut file) = std::fs::File::open(path) {
        let _ = file.by_ref().take(MAX_LOG_BYTES).read_to_end(&mut data);
    }
    String::from_utf8_lossy(&data).into_owned()
}

/// Resolve a program name the way exec does: a name with a
/// slash is used as given, otherwise PATH entries in order
/// (an empty entry means the working directory). Returns the
/// first candidate that is a regular file; executability is
/// the spawn's business, identity is ours.
fn resolve_program(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let path = PathBuf::from(name);
        return std::fs::metadata(&path)
            .ok()
            .filter(|m| m.is_file())
            .map(|_| path);
    }
    let path_var = std::env::var_os("PATH")?;
    for entry in std::env::split_paths(&path_var) {
        let dir = if entry.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            entry
        };
        let candidate = dir.join(name);
        if std::fs::metadata(&candidate)
            .map(|m| m.is_file())
            .unwrap_or(false)
        {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
fn os_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    s.as_bytes().to_vec()
}
#[cfg(not(unix))]
fn os_bytes(s: &std::ffi::OsStr) -> Vec<u8> {
    s.to_string_lossy().into_owned().into_bytes()
}

/// The C compiler's identity digest, probed once per link and
/// shared by every runtime in it. None means "do not cache
/// this build" (unresolvable or unhashable compiler, a probe
/// that cannot spawn or times out) — never an error by
/// itself; the fresh compile reports the real problem.
pub fn compiler_identity(cc: &str, scratch_dir: &Path) -> Option<String> {
    let resolved = resolve_program(cc)?;
    let (file_hash, file_bytes) = hash_file_bounded(&resolved, MAX_COMPILER_BYTES)?;
    let mut h = Sha256::new();
    h.field(b"compiler-identity-v1");
    // CC exactly as set: absent (defaulted to "cc" by the
    // caller) is not present, present-empty is not absent.
    match std::env::var_os("CC") {
        Some(value) => {
            h.field(b"present");
            h.field(&os_bytes(&value));
        }
        None => h.field(b"absent"),
    }
    h.field(&os_bytes(resolved.as_os_str()));
    if let Ok(canonical) = std::fs::canonicalize(&resolved) {
        h.field(&os_bytes(canonical.as_os_str()));
    } else {
        h.field(b"uncanonicalised");
    }
    h.field(file_hash.as_bytes());
    h.field(&file_bytes.to_be_bytes());
    for probe in [
        &["--version"][..],
        &["-dumpmachine"][..],
        &["-print-search-dirs"][..],
    ] {
        // Probe logs live beside the program object, not in
        // temp_dir: Termux has no /tmp unless TMPDIR is set.
        let log_path = scratch_dir.join(format!(".grass-cc-probe-{}", unique_suffix()));
        let args: Vec<&std::ffi::OsStr> = probe.iter().map(std::ffi::OsStr::new).collect();
        let result = run_to_log(cc, &args, &log_path, PROBE_TIMEOUT_SECS);
        let output = read_entry_file(&log_path, MAX_PROBE_BYTES)
            .unwrap_or_else(|| read_log_bounded(&log_path).into_bytes());
        let _ = std::fs::remove_file(&log_path);
        match result {
            Ok(status) => {
                h.field(probe[0].as_bytes());
                h.field(status.code().unwrap_or(-1).to_string().as_bytes());
                h.field(&output);
            }
            // A compiler that cannot even spawn for a probe
            // gets no cache; the compile step names the error.
            Err(_) => return None,
        }
    }
    // The subtools that actually translate and assemble, when
    // the driver names files for them. A bare name is resolved
    // through PATH; anything unhashable is a marker, not a
    // veto — the driver identity above still stands.
    for tool in ["cc1", "as"] {
        let flag = format!("-print-prog-name={tool}");
        let log_path = scratch_dir.join(format!(".grass-cc-probe-{}", unique_suffix()));
        let args: Vec<&std::ffi::OsStr> = vec![std::ffi::OsStr::new(&flag)];
        let result = run_to_log(cc, &args, &log_path, PROBE_TIMEOUT_SECS);
        let output = read_log_bounded(&log_path);
        let _ = std::fs::remove_file(&log_path);
        h.field(flag.as_bytes());
        match result {
            Ok(status) if status.success() => {
                let named = output.trim();
                h.field(named.as_bytes());
                let hashed =
                    resolve_program(named).and_then(|p| hash_file_bounded(&p, MAX_COMPILER_BYTES));
                match hashed {
                    Some((hash, bytes)) => {
                        h.field(hash.as_bytes());
                        h.field(&bytes.to_be_bytes());
                    }
                    None => h.field(b"unhashed"),
                }
            }
            Ok(status) => {
                h.field(b"probe-failed");
                h.field(status.code().unwrap_or(-1).to_string().as_bytes());
            }
            Err(_) => return None,
        }
    }
    Some(h.finish_hex())
}

// The driver environment, mirroring cmd/grass/main.go's
// driverEnvNames/driverEnvPrefixes (v3.18.1/v3.18.2): the
// variables the C driver, linker, and loader consult. Keep
// the two lists in sync; the test cache and the runtime
// cache must agree on what can change a compile.
const DRIVER_ENV_NAMES: &[&str] = &[
    "PATH",
    "TMPDIR",
    "HOME",
    "CPATH",
    "C_INCLUDE_PATH",
    "CPLUS_INCLUDE_PATH",
    "OBJC_INCLUDE_PATH",
    "OBJCPLUS_INCLUDE_PATH",
    "LIBRARY_PATH",
    "COMPILER_PATH",
    "GCC_EXEC_PREFIX",
    "DEPENDENCIES_OUTPUT",
    "SUNPRO_DEPENDENCIES",
    "CCC_OVERRIDE_OPTIONS",
    "CLANG_CONFIG_FILE_SYSTEM_DIR",
    "CLANG_CONFIG_FILE_USER_DIR",
    "LDEMULATION",
    "GNUTARGET",
    "LD_LIBRARY_PATH",
    "LD_PRELOAD",
    "LD_AUDIT",
    "DYLD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "SOURCE_DATE_EPOCH",
    "ZERO_AR_DATE",
    "PREFIX",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SSLKEYLOGFILE",
    "LANG",
    "LANGUAGE",
    "TZ",
    "XDG_CONFIG_HOME",
    "SDKROOT",
    "MACOSX_DEPLOYMENT_TARGET",
    "IPHONEOS_DEPLOYMENT_TARGET",
    "DEVELOPER_DIR",
    "TOOLCHAINS",
    "GRASS_NO_DEDICATED_STACK",
];
const DRIVER_ENV_PREFIXES: &[&str] = &[
    "LD_", "DYLD_", "GCC_", "CLANG_", "CCC_", "COLLECT_", "GLIBC_", "MALLOC_", "OPENSSL_", "SSL_",
    "LC_", "GRASS_", "CCACHE_", "SCCACHE_", "DISTCC_",
];

/// Digest of the driver environment exactly as set, plus the
/// working directory when a path-bearing variable is relative
/// (only then can the directory change what the compiler
/// reads). Computed once per link.
pub fn driver_env_digest(cc: &str) -> String {
    let mut names: Vec<String> = DRIVER_ENV_NAMES.iter().map(|s| s.to_string()).collect();
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy().into_owned();
        if DRIVER_ENV_PREFIXES.iter().any(|p| name.starts_with(p)) && !names.contains(&name) {
            names.push(name);
        }
    }
    names.sort();
    let mut h = Sha256::new();
    h.field(b"driver-env-v1");
    for name in &names {
        h.field(name.as_bytes());
        match std::env::var_os(name) {
            Some(value) => {
                h.field(b"present");
                h.field(&os_bytes(&value));
            }
            None => h.field(b"absent"),
        }
    }
    if cwd_can_matter(cc) {
        h.field(b"cwd");
        match std::env::current_dir() {
            Ok(cwd) => h.field(&os_bytes(cwd.as_os_str())),
            Err(_) => h.field(b"unknown"),
        }
    }
    h.finish_hex()
}

/// True when any path the compiler consults is relative, so
/// the working directory is part of what decides the object.
fn cwd_can_matter(cc: &str) -> bool {
    if cc.contains('/') && !Path::new(cc).is_absolute() {
        return true;
    }
    // Colon-list variables: an empty or relative entry is
    // resolved against the working directory.
    for name in [
        "PATH",
        "CPATH",
        "C_INCLUDE_PATH",
        "CPLUS_INCLUDE_PATH",
        "OBJC_INCLUDE_PATH",
        "OBJCPLUS_INCLUDE_PATH",
        "LIBRARY_PATH",
        "COMPILER_PATH",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "DYLD_FALLBACK_LIBRARY_PATH",
    ] {
        if let Some(value) = std::env::var_os(name) {
            for entry in std::env::split_paths(&value) {
                if entry.as_os_str().is_empty() || !entry.is_absolute() {
                    return true;
                }
            }
            // split_paths drops a trailing empty entry's
            // meaning on some inputs; a leading/trailing/double
            // colon is an empty entry by POSIX convention.
            let text = value.to_string_lossy();
            if text.starts_with(':') || text.ends_with(':') || text.contains("::") {
                return true;
            }
        }
    }
    for name in [
        "TMPDIR",
        "HOME",
        "GCC_EXEC_PREFIX",
        "DEPENDENCIES_OUTPUT",
        "SUNPRO_DEPENDENCIES",
        "CLANG_CONFIG_FILE_SYSTEM_DIR",
        "CLANG_CONFIG_FILE_USER_DIR",
        "XDG_CONFIG_HOME",
        "SDKROOT",
        "DEVELOPER_DIR",
        "PREFIX",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        if let Some(value) = std::env::var_os(name) {
            if !value.is_empty() && !Path::new(&value).is_absolute() {
                return true;
            }
        }
    }
    false
}

fn cache_key(spec: &RuntimeSpec, compiler: &str, env_digest: &str) -> String {
    let mut h = Sha256::new();
    h.field(CACHE_FORMAT.as_bytes());
    h.field(env!("CARGO_PKG_VERSION").as_bytes());
    h.field(spec.name.as_bytes());
    h.field(spec.source.as_bytes());
    h.field(std::env::consts::OS.as_bytes());
    h.field(std::env::consts::ARCH.as_bytes());
    // The logical compile argv. The temp paths differ per
    // build and decide nothing (no __FILE__/__DATE__ in the
    // runtimes; the depfile proves what was read), so the
    // placeholders are the honest form.
    h.field(format!("cc -c {}.c -o <object> -MD -MF <depfile>", spec.name).as_bytes());
    h.field(compiler.as_bytes());
    h.field(env_digest.as_bytes());
    h.finish_hex()
}

struct Manifest {
    object_sha256: String,
    object_bytes: u64,
    deps: Vec<(String, u64, PathBuf)>,
}

fn encode_manifest(key: &str, manifest: &Manifest) -> Vec<u8> {
    let mut out = String::new();
    out.push_str(CACHE_FORMAT);
    out.push('\n');
    out.push_str(&format!("key {key}\n"));
    out.push_str(&format!(
        "object {} {}\n",
        manifest.object_sha256, manifest.object_bytes
    ));
    for (hash, bytes, path) in &manifest.deps {
        // Paths are hex-encoded raw bytes: a header path with
        // spaces or newlines cannot break the line format.
        let raw = os_bytes(path.as_os_str());
        let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        out.push_str(&format!("dep {hash} {bytes} {hex}\n"));
    }
    out.into_bytes()
}

fn decode_manifest(data: &[u8], want_key: &str) -> Option<Manifest> {
    let text = std::str::from_utf8(data).ok()?;
    let mut lines = text.lines();
    if lines.next()? != CACHE_FORMAT {
        return None;
    }
    let key = lines.next()?.strip_prefix("key ")?;
    if key != want_key || !is_hex64(key) {
        return None;
    }
    let object_line = lines.next()?.strip_prefix("object ")?;
    let mut parts = object_line.split(' ');
    let object_sha256 = parts.next()?.to_string();
    let object_bytes: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !is_hex64(&object_sha256) || object_bytes == 0 {
        return None;
    }
    let mut deps = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for line in lines {
        let rest = line.strip_prefix("dep ")?;
        let mut parts = rest.split(' ');
        let hash = parts.next()?.to_string();
        let bytes: u64 = parts.next()?.parse().ok()?;
        let hex = parts.next()?;
        if parts.next().is_some() || !is_hex64(&hash) || bytes > MAX_DEP_BYTES {
            return None;
        }
        if hex.len() % 2 != 0 || hex.len() > 8192 {
            return None;
        }
        let mut raw = Vec::with_capacity(hex.len() / 2);
        let hex_bytes = hex.as_bytes();
        for pair in hex_bytes.chunks(2) {
            let hi = char::from(pair[0]).to_digit(16)?;
            let lo = char::from(pair[1]).to_digit(16)?;
            raw.push((hi * 16 + lo) as u8);
        }
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStringExt;
            PathBuf::from(std::ffi::OsString::from_vec(raw))
        };
        #[cfg(not(unix))]
        let path = PathBuf::from(String::from_utf8(raw).ok()?);
        if !path.is_absolute() || seen.contains(&path) {
            return None;
        }
        seen.push(path.clone());
        deps.push((hash, bytes, path));
        if deps.len() > MAX_DEPS {
            return None;
        }
    }
    Some(Manifest {
        object_sha256,
        object_bytes,
        deps,
    })
}

/// Parse a `-MD` depfile: `target: dep dep \` continuations,
/// backslash-escaped spaces and hashes in paths. Returns the
/// dependency paths of the first rule, or None on any shape
/// we do not understand (the caller then skips caching).
fn parse_depfile(data: &[u8]) -> Option<Vec<PathBuf>> {
    if data.len() as u64 > MAX_MANIFEST_BYTES {
        return None;
    }
    let text = String::from_utf8_lossy(data).into_owned();
    // Join continuations first; a backslash-newline is never
    // part of a path in make syntax.
    let joined = text.replace("\\\r\n", " ").replace("\\\n", " ");
    // The first unescaped ':' ends the target list.
    let bytes = joined.as_bytes();
    let mut colon = None;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b':' => {
                colon = Some(i);
                break;
            }
            b'\n' => return None,
            _ => i += 1,
        }
    }
    let rest = &joined[colon? + 1..];
    // Only the first rule is ours; a second rule would be a
    // phony -MP entry we never request, so stop at its line.
    let rest = rest.lines().next().unwrap_or("");
    let mut deps = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    let mut chars = rest.bytes().peekable();
    let flush = |current: &mut Vec<u8>, deps: &mut Vec<PathBuf>| {
        if !current.is_empty() {
            #[cfg(unix)]
            let path = {
                use std::os::unix::ffi::OsStringExt;
                PathBuf::from(std::ffi::OsString::from_vec(std::mem::take(current)))
            };
            #[cfg(not(unix))]
            let path = PathBuf::from(String::from_utf8_lossy(current).into_owned());
            #[cfg(not(unix))]
            current.clear();
            deps.push(path);
        }
    };
    while let Some(b) = chars.next() {
        match b {
            b'\\' => {
                let escaped = chars.next()?;
                current.push(escaped);
            }
            b' ' | b'\t' | b'\r' => flush(&mut current, &mut deps),
            _ => current.push(b),
        }
        if deps.len() > MAX_DEPS + 1 {
            return None;
        }
    }
    flush(&mut current, &mut deps);
    Some(deps)
}

/// An ELF relocatable object: magic plus ET_REL, either
/// endianness. Anything else is not cached (and a cached
/// entry that is not one is a miss), so a truncated or
/// foreign file can never reach the linker as a "hit".
fn is_elf_relocatable(data: &[u8]) -> bool {
    if data.len() < 18 || &data[0..4] != b"\x7fELF" {
        return false;
    }
    let e_type = match data[5] {
        1 => u16::from_le_bytes([data[16], data[17]]),
        2 => u16::from_be_bytes([data[16], data[17]]),
        _ => return false,
    };
    e_type == 1
}

/// Make the cache directory usable, or report it unusable
/// (the caller compiles fresh). The leaf is made 0700; a
/// symlinked leaf, or one that stays group/world-writable,
/// is refused.
fn ensure_cache_dir(dir: &Path) -> bool {
    let existed = std::fs::symlink_metadata(dir).is_ok();
    if !existed && std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(_) => return false,
    };
    if !meta.file_type().is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The leaf is private by design: make it 0700 (a
        // pre-created directory under a group-writable umask
        // would otherwise refuse forever), then verify. A
        // directory we cannot make private — someone else's,
        // or still group/world-writable — is refused.
        let _ = existed;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.permissions().mode() & 0o022 == 0 => {}
            _ => return false,
        }
    }
    true
}

fn sync_dir(dir: &Path) {
    if let Ok(file) = std::fs::File::open(dir) {
        let _ = file.sync_all();
    }
}

/// Write `data` to `path` atomically: unique create_new temp
/// in the same directory, fsync, rename, fsync the directory.
/// A reader sees the old file or the new one, never a partial.
fn write_atomic(dir: &Path, path: &Path, data: &[u8]) -> bool {
    let tmp = dir.join(format!(".tmp-{}", unique_suffix()));
    let written = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        use std::io::Write;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    sync_dir(dir);
    true
}

/// Look up a verified object. Every check failing is a miss:
/// manifest shape and key, object bytes and hash, ELF shape,
/// and every dependency's current hash. On a hit the manifest
/// mtime is refreshed so eviction spares what is in use.
fn lookup(dir: &Path, key: &str, max_object_bytes: u64) -> Option<Vec<u8>> {
    let manifest_path = dir.join(format!("{key}.manifest"));
    let manifest_data = read_entry_file(&manifest_path, MAX_MANIFEST_BYTES)?;
    let manifest = decode_manifest(&manifest_data, key)?;
    if manifest.object_bytes > max_object_bytes {
        return None;
    }
    let object = read_entry_file(&dir.join(format!("{key}.o")), max_object_bytes)?;
    if object.len() as u64 != manifest.object_bytes
        || sha256_hex(&object) != manifest.object_sha256
        || !is_elf_relocatable(&object)
    {
        return None;
    }
    for (hash, bytes, path) in &manifest.deps {
        let (current_hash, current_bytes) = hash_file_bounded(path, MAX_DEP_BYTES)?;
        if current_hash != *hash || current_bytes != *bytes {
            return None;
        }
    }
    if let Ok(file) = std::fs::File::open(&manifest_path) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
    Some(object)
}

fn store(dir: &Path, key: &str, object: &[u8], manifest: &Manifest, config: &CacheConfig) {
    // Object first, manifest second: an interrupted or racing
    // store leaves a pair whose hashes disagree (a miss).
    if !write_atomic(dir, &dir.join(format!("{key}.o")), object) {
        return;
    }
    if !write_atomic(
        dir,
        &dir.join(format!("{key}.manifest")),
        &encode_manifest(key, manifest),
    ) {
        return;
    }
    evict(dir, key, config);
}

/// Enforce the entry/byte bounds after a store, oldest first,
/// never evicting the entry just stored. Only files matching
/// the entry pattern are counted or deleted; foreign files
/// are left alone. Best-effort: a failed delete is retried by
/// the next store's sweep.
fn evict(dir: &Path, keep_key: &str, config: &CacheConfig) {
    // (key, newest mtime of its files, total bytes)
    let mut entries: Vec<(String, std::time::SystemTime, u64)> = Vec::new();
    let mut temps: Vec<(PathBuf, std::time::SystemTime, u64)> = Vec::new();
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        Err(_) => return,
    };
    for entry in read.take(8192) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = match entry.metadata() {
            Ok(meta) if meta.is_file() => meta,
            _ => continue,
        };
        let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if name.starts_with(".tmp-") {
            temps.push((entry.path(), mtime, meta.len()));
            continue;
        }
        let key = match name
            .strip_suffix(".manifest")
            .or_else(|| name.strip_suffix(".o"))
        {
            Some(key) if is_hex64(key) => key.to_string(),
            _ => continue,
        };
        match entries.iter_mut().find(|(k, _, _)| *k == key) {
            Some(slot) => {
                if mtime > slot.1 {
                    slot.1 = mtime;
                }
                slot.2 += meta.len();
            }
            None => entries.push((key, mtime, meta.len())),
        }
    }
    let mut total: u64 =
        entries.iter().map(|e| e.2).sum::<u64>() + temps.iter().map(|t| t.2).sum::<u64>();
    // Stale temps from killed writers go first when over the
    // byte bound; a live writer's temp is the newest thing in
    // the directory and is evicted last.
    temps.sort_by_key(|t| t.1);
    for (path, _, bytes) in &temps {
        if total <= config.max_bytes {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total = total.saturating_sub(*bytes);
        }
    }
    entries.sort_by_key(|e| e.1);
    let mut count = entries.len();
    for (key, _, bytes) in &entries {
        if count <= config.max_entries && total <= config.max_bytes {
            break;
        }
        if key == keep_key {
            continue;
        }
        let _ = std::fs::remove_file(dir.join(format!("{key}.o")));
        let _ = std::fs::remove_file(dir.join(format!("{key}.manifest")));
        count -= 1;
        total = total.saturating_sub(*bytes);
    }
}

/// Compile one runtime (or reuse its cached object) and return
/// the path of a temp object beside `obj_path` for the linker
/// to consume; the caller deletes it. `compiler`/`env_digest`
/// are the per-link identity digests; either being absent
/// disables caching for this build, never the build itself.
pub fn runtime_object(
    spec: &RuntimeSpec,
    obj_path: &Path,
    cc: &str,
    config: &CacheConfig,
    compiler: Option<&str>,
    env_digest: &str,
) -> Result<PathBuf, String> {
    let temp_object = obj_path.with_extension(format!("{}.o", spec.name));
    let cache_dir = match (&config.dir, compiler) {
        (Some(dir), Some(_)) if ensure_cache_dir(dir) => Some(dir.clone()),
        _ => None,
    };
    let key = match (&cache_dir, compiler) {
        (Some(_), Some(compiler)) => Some(cache_key(spec, compiler, env_digest)),
        _ => None,
    };
    if let (Some(dir), Some(key)) = (&cache_dir, &key) {
        if let Some(object) = lookup(dir, key, config.max_object_bytes) {
            // Link the verified bytes, copied beside the
            // program object: nothing can swap them between
            // verification and link.
            std::fs::write(&temp_object, &object)
                .map_err(|e| format!("write {}: {}", temp_object.display(), e))?;
            return Ok(temp_object);
        }
    }
    compile_fresh(
        spec,
        obj_path,
        &temp_object,
        cc,
        config,
        cache_dir.as_deref(),
        key.as_deref(),
    )
}

fn compile_fresh(
    spec: &RuntimeSpec,
    obj_path: &Path,
    temp_object: &Path,
    cc: &str,
    config: &CacheConfig,
    cache_dir: Option<&Path>,
    key: Option<&str>,
) -> Result<PathBuf, String> {
    // The source sits in a unique subdir under its fixed
    // logical name, so the object's FILE symbol reads
    // `json_runtime.c`, never a per-build temp name: a cached
    // object and a fresh one differ in nothing the source
    // path could leak into.
    let source_dir = obj_path.with_extension(format!("{}.src", spec.name));
    let source_path = source_dir.join(format!("{}.c", spec.name));
    let dep_path = obj_path.with_extension(format!("{}.d", spec.name));
    let log_path = obj_path.with_extension(format!("{}.cc.log", spec.name));
    let cleanup = |keep_object: bool| {
        let _ = std::fs::remove_file(&source_path);
        let _ = std::fs::remove_dir(&source_dir);
        let _ = std::fs::remove_file(&dep_path);
        let _ = std::fs::remove_file(&log_path);
        if !keep_object {
            let _ = std::fs::remove_file(temp_object);
        }
    };
    std::fs::create_dir_all(&source_dir)
        .map_err(|e| format!("create {}: {}", source_dir.display(), e))?;
    std::fs::write(&source_path, spec.source)
        .map_err(|e| format!("write {}: {}", source_path.display(), e))?;
    // With the cache in play, ask for the depfile that proves
    // what the compiler read. If that form fails, retry plain
    // before reporting: a cc without -MD keeps working
    // (uncached), and a real compile error is reported from
    // the plain form, exactly as v3.25.2 reported it.
    let want_depfile = cache_dir.is_some() && key.is_some();
    let mut depfile_ok = false;
    let attempt = |with_depfile: bool| -> Result<ExitStatus, RunError> {
        let mut args: Vec<&std::ffi::OsStr> = vec![
            std::ffi::OsStr::new("-c"),
            source_path.as_os_str(),
            std::ffi::OsStr::new("-o"),
            temp_object.as_os_str(),
        ];
        if with_depfile {
            args.push(std::ffi::OsStr::new("-MD"));
            args.push(std::ffi::OsStr::new("-MF"));
            args.push(dep_path.as_os_str());
        }
        run_to_log(cc, &args, &log_path, COMPILE_TIMEOUT_SECS)
    };
    let status = match attempt(want_depfile) {
        Ok(status) if status.success() => {
            depfile_ok = want_depfile;
            status
        }
        Ok(_) if want_depfile => match attempt(false) {
            Ok(status) => status,
            Err(e) => {
                let message = run_error_message(cc, spec, &e);
                cleanup(false);
                return Err(message);
            }
        },
        Ok(status) => status,
        Err(e) => {
            let message = run_error_message(cc, spec, &e);
            cleanup(false);
            return Err(message);
        }
    };
    if !status.success() {
        let hint = if spec.name == "http_runtime" {
            "\n(this program uses http_*: it needs the system OpenSSL; on Termux: pkg install openssl ca-certificates)"
        } else {
            ""
        };
        let message = format!(
            "C compiler '{}' failed compiling {}.c:\n{}{}",
            cc,
            spec.name,
            read_log_bounded(&log_path).trim(),
            hint
        );
        cleanup(false);
        return Err(message);
    }
    if depfile_ok {
        if let (Some(dir), Some(key)) = (cache_dir, key) {
            store_compiled(dir, key, temp_object, &source_path, &dep_path, config);
        }
    }
    cleanup(true);
    Ok(temp_object.to_path_buf())
}

fn run_error_message(cc: &str, spec: &RuntimeSpec, error: &RunError) -> String {
    match error {
        RunError::Spawn(e) => format!(
            "could not run C compiler '{}': {} (is a C compiler installed? on Termux: pkg install clang)",
            cc, e
        ),
        RunError::Timeout => format!(
            "C compiler '{}' timed out after {}s compiling {}.c (killed)",
            cc, COMPILE_TIMEOUT_SECS, spec.name
        ),
        RunError::Wait(e) => format!("could not wait for C compiler '{}': {}", cc, e),
    }
}

/// Record a freshly compiled object in the cache, if every
/// part of the record can be proven: bounded ELF object,
/// parsable depfile, every dependency hashable. Any doubt
/// skips the store; the build already has its object.
fn store_compiled(
    dir: &Path,
    key: &str,
    temp_object: &Path,
    source_path: &Path,
    dep_path: &Path,
    config: &CacheConfig,
) {
    let object = match read_entry_file(temp_object, config.max_object_bytes) {
        Some(object) if is_elf_relocatable(&object) => object,
        _ => return,
    };
    let dep_data = match read_entry_file(dep_path, MAX_MANIFEST_BYTES) {
        Some(data) => data,
        None => return,
    };
    let dep_paths = match parse_depfile(&dep_data) {
        Some(paths) => paths,
        None => return,
    };
    let source_canonical = std::fs::canonicalize(source_path).ok();
    let mut deps: Vec<(String, u64, PathBuf)> = Vec::new();
    for dep in dep_paths {
        // Relative deps resolve against the working directory
        // the compiler ran in; store the absolute form so a
        // later hit from elsewhere checks the same file.
        let absolute = if dep.is_absolute() {
            dep
        } else {
            match std::env::current_dir() {
                Ok(cwd) => cwd.join(dep),
                Err(_) => return,
            }
        };
        // The runtime source itself is in the key already.
        if let (Some(source), Ok(dep_canonical)) =
            (&source_canonical, std::fs::canonicalize(&absolute))
        {
            if *source == dep_canonical {
                continue;
            }
        }
        if deps.iter().any(|(_, _, p)| *p == absolute) {
            continue;
        }
        match hash_file_bounded(&absolute, MAX_DEP_BYTES) {
            Some((hash, bytes)) => deps.push((hash, bytes, absolute)),
            None => return,
        }
        if deps.len() > MAX_DEPS {
            return;
        }
    }
    deps.sort_by(|a, b| a.2.cmp(&b.2));
    let manifest = Manifest {
        object_sha256: sha256_hex(&object),
        object_bytes: object.len() as u64,
        deps,
    };
    store(dir, key, &object, &manifest, config);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!(".grass-rtcache-test-{tag}-{}", unique_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn spec(source: &'static str) -> RuntimeSpec {
        RuntimeSpec {
            name: "test_runtime",
            source,
        }
    }

    // A counting cc wrapper: logs every invocation, then runs
    // the real cc. Compile invocations are the lines with -c.
    fn counting_cc(dir: &Path) -> (String, PathBuf) {
        let log = dir.join("cc-invocations.log");
        let wrapper = dir.join("cc-wrapper.sh");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\necho \"$@\" >> {}\nexec cc \"$@\"\n",
                log.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        (wrapper.display().to_string(), log)
    }

    fn compile_count(log: &Path) -> usize {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.split(' ').any(|arg| arg == "-c"))
            .count()
    }

    fn build(spec: &RuntimeSpec, work: &Path, cc: &str, config: &CacheConfig) -> PathBuf {
        let compiler = compiler_identity(cc, work);
        let env = driver_env_digest(cc);
        let obj = work.join(".prog.grassc-test.o");
        let object = runtime_object(spec, &obj, cc, config, compiler.as_deref(), &env)
            .expect("runtime object");
        object
    }

    #[test]
    fn sha256_known_answers_and_streaming() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Streaming in odd-sized pieces matches one shot,
        // across block boundaries.
        let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let mut h = Sha256::new();
        for piece in data.chunks(777) {
            h.update(piece);
        }
        assert_eq!(h.finish_hex(), sha256_hex(&data));
        // Field boundaries cannot blur.
        let mut a = Sha256::new();
        a.field(b"ab");
        a.field(b"c");
        let mut b = Sha256::new();
        b.field(b"a");
        b.field(b"bc");
        assert_ne!(a.finish_hex(), b.finish_hex());
    }

    #[test]
    fn key_covers_source_compiler_and_env() {
        let base = cache_key(&spec("int x;\n"), "compiler-a", "env-a");
        assert_ne!(base, cache_key(&spec("int y;\n"), "compiler-a", "env-a"));
        assert_ne!(base, cache_key(&spec("int x;\n"), "compiler-b", "env-a"));
        assert_ne!(base, cache_key(&spec("int x;\n"), "compiler-a", "env-b"));
        let other_name = RuntimeSpec {
            name: "other_runtime",
            source: "int x;\n",
        };
        assert_ne!(base, cache_key(&other_name, "compiler-a", "env-a"));
        assert_eq!(base, cache_key(&spec("int x;\n"), "compiler-a", "env-a"));
    }

    #[test]
    fn depfile_and_manifest_roundtrip_and_corruption() {
        let deps = parse_depfile(
            b"obj.o: src.c /usr/include/stdio.h \\\n  /path/with\\ space/hdr.h /a\\#b.h\n",
        )
        .unwrap();
        assert_eq!(
            deps,
            vec![
                PathBuf::from("src.c"),
                PathBuf::from("/usr/include/stdio.h"),
                PathBuf::from("/path/with space/hdr.h"),
                PathBuf::from("/a#b.h"),
            ]
        );
        assert!(parse_depfile(b"no colon here\n").is_none());
        assert!(parse_depfile(b"").is_none());

        let key = "a".repeat(64);
        let manifest = Manifest {
            object_sha256: "b".repeat(64),
            object_bytes: 42,
            deps: vec![("c".repeat(64), 7, PathBuf::from("/usr/include/stdio.h"))],
        };
        let encoded = encode_manifest(&key, &manifest);
        let decoded = decode_manifest(&encoded, &key).unwrap();
        assert_eq!(decoded.object_bytes, 42);
        assert_eq!(decoded.deps.len(), 1);
        // Wrong key, truncation, extra junk, relative dep:
        // every corruption is a miss, never a guess.
        assert!(decode_manifest(&encoded, &"d".repeat(64)).is_none());
        assert!(decode_manifest(&encoded[..encoded.len() / 2], &key).is_none());
        let mut junk = encoded.clone();
        junk.extend_from_slice(b"surprise line\n");
        assert!(decode_manifest(&junk, &key).is_none());
        let relative = Manifest {
            deps: vec![("c".repeat(64), 7, PathBuf::from("relative.h"))],
            ..Manifest {
                object_sha256: "b".repeat(64),
                object_bytes: 42,
                deps: vec![],
            }
        };
        assert!(decode_manifest(&encode_manifest(&key, &relative), &key).is_none());
    }

    #[test]
    fn second_build_hits_and_corruption_recompiles() {
        let work = temp_dir("hit");
        let cache = temp_dir("hit-cache");
        let (cc, log) = counting_cc(&work);
        let config = CacheConfig::for_test(Some(cache.clone()));
        let runtime = spec("long grass_test_runtime(void) { return 42; }\n");

        let first = build(&runtime, &work, &cc, &config);
        let first_bytes = std::fs::read(&first).unwrap();
        assert!(is_elf_relocatable(&first_bytes));
        assert_eq!(compile_count(&log), 1);
        let second = build(&runtime, &work, &cc, &config);
        assert_eq!(compile_count(&log), 1, "second build must hit the cache");
        assert_eq!(std::fs::read(&second).unwrap(), first_bytes);

        // Corrupt the cached object: the next build recompiles
        // and the object it links is the fresh, correct one.
        let entries: Vec<PathBuf> = std::fs::read_dir(&cache)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().map(|e| e == "o").unwrap_or(false))
            .collect();
        assert_eq!(entries.len(), 1);
        let mut corrupted = std::fs::read(&entries[0]).unwrap();
        corrupted[100] ^= 0xff;
        std::fs::write(&entries[0], &corrupted).unwrap();
        let third = build(&runtime, &work, &cc, &config);
        assert_eq!(compile_count(&log), 2, "corrupt object must recompile");
        assert_eq!(std::fs::read(&third).unwrap(), first_bytes);

        // Corrupt the manifest: same self-healing.
        let manifests: Vec<PathBuf> = std::fs::read_dir(&cache)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.to_string_lossy().ends_with(".manifest"))
            .collect();
        assert_eq!(manifests.len(), 1);
        std::fs::write(&manifests[0], b"garbage\n").unwrap();
        let fourth = build(&runtime, &work, &cc, &config);
        assert_eq!(compile_count(&log), 3, "corrupt manifest must recompile");
        assert_eq!(std::fs::read(&fourth).unwrap(), first_bytes);

        // Object without manifest (crashed store): a miss.
        std::fs::remove_file(&manifests[0]).unwrap();
        build(&runtime, &work, &cc, &config);
        assert_eq!(compile_count(&log), 4);
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn header_change_and_compiler_change_recompile() {
        let work = temp_dir("deps");
        let cache = temp_dir("deps-cache");
        let (cc, log) = counting_cc(&work);
        let config = CacheConfig::for_test(Some(cache.clone()));
        // The runtime source includes a header beside itself
        // (the unique source subdir compile_fresh creates);
        // the depfile records it.
        let source_dir = work.join(".prog.grassc-test.test_runtime.src");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::write(
            source_dir.join("test_hdr.h"),
            "#define GRASS_TEST_VALUE 1\n",
        )
        .unwrap();
        let runtime = spec(
            "#include \"test_hdr.h\"\nlong grass_test_runtime(void) { return GRASS_TEST_VALUE; }\n",
        );
        build(&runtime, &work, &cc, &config);
        build(&runtime, &work, &cc, &config);
        assert_eq!(compile_count(&log), 1);
        // Same source, same compiler, changed header: the
        // manifest dep hash disagrees, so it recompiles
        // instead of linking the stale object.
        std::fs::write(
            source_dir.join("test_hdr.h"),
            "#define GRASS_TEST_VALUE 2\n",
        )
        .unwrap();
        build(&runtime, &work, &cc, &config);
        assert_eq!(compile_count(&log), 2, "header change must recompile");
        build(&runtime, &work, &cc, &config);
        assert_eq!(compile_count(&log), 2);
        // A changed compiler file is a different identity and
        // a different key. (A new file, not a rewrite of the
        // wrapper that just ran: rewriting a running script
        // is ETXTBSY on Linux.)
        let wrapper2 = work.join("cc-wrapper2.sh");
        let mut text = std::fs::read_to_string(work.join("cc-wrapper.sh")).unwrap();
        text.push_str("# changed\n");
        std::fs::write(&wrapper2, text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&wrapper2, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        build(&runtime, &work, &wrapper2.display().to_string(), &config);
        assert_eq!(compile_count(&log), 3, "compiler change must recompile");
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn disabled_and_unusable_cache_compile_fresh() {
        let work = temp_dir("disabled");
        let (cc, log) = counting_cc(&work);
        let runtime = spec("long grass_test_runtime(void) { return 1; }\n");
        let disabled = CacheConfig::for_test(None);
        build(&runtime, &work, &cc, &disabled);
        build(&runtime, &work, &cc, &disabled);
        assert_eq!(compile_count(&log), 2, "disabled cache compiles every time");

        // A symlinked cache directory is refused: the build
        // still succeeds, nothing is written through the link.
        #[cfg(unix)]
        {
            let target = temp_dir("link-target");
            let link = work.join("cache-link");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let config = CacheConfig::for_test(Some(link));
            build(&runtime, &work, &cc, &config);
            assert_eq!(compile_count(&log), 3);
            assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
            let _ = std::fs::remove_dir_all(&target);
        }
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn eviction_bounds_entries_and_bytes() {
        let cache = temp_dir("evict");
        let mut config = CacheConfig::for_test(Some(cache.clone()));
        config.max_entries = 3;
        config.max_bytes = 10_000;
        let object = vec![0x7f, b'E', b'L', b'F'];
        for i in 0..6 {
            let key = format!("{:064x}", i + 1);
            let manifest = Manifest {
                object_sha256: sha256_hex(&object),
                object_bytes: object.len() as u64,
                deps: vec![],
            };
            store(&cache, &key, &object, &manifest, &config);
            // Distinct mtimes so oldest-first is deterministic.
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let remaining: Vec<String> = std::fs::read_dir(&cache)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect();
        let manifests = remaining
            .iter()
            .filter(|n| n.ends_with(".manifest"))
            .count();
        assert_eq!(manifests, 3, "entries bounded: {remaining:?}");
        // The just-stored entry is never the one evicted.
        assert!(remaining.contains(&format!("{:064x}.manifest", 6)));
        // Foreign files are never deleted by the sweep.
        std::fs::write(cache.join("foreign.txt"), b"keep me").unwrap();
        let key = format!("{:064x}", 99);
        let manifest = Manifest {
            object_sha256: sha256_hex(&object),
            object_bytes: object.len() as u64,
            deps: vec![],
        };
        store(&cache, &key, &object, &manifest, &config);
        assert!(cache.join("foreign.txt").exists());
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn compile_failure_is_reported_not_cached() {
        let work = temp_dir("failure");
        let cache = temp_dir("failure-cache");
        let (cc, log) = counting_cc(&work);
        let config = CacheConfig::for_test(Some(cache.clone()));
        let runtime = spec("this is not C at all\n");
        let compiler = compiler_identity(&cc, &work);
        let env = driver_env_digest(&cc);
        let obj = work.join(".prog.grassc-test.o");
        let error = runtime_object(&runtime, &obj, &cc, &config, compiler.as_deref(), &env)
            .expect_err("invalid C must fail");
        assert!(error.contains("failed compiling test_runtime.c"), "{error}");
        // Nothing was stored for the failure.
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);
        // A missing compiler names itself, cache or not.
        let error = runtime_object(
            &runtime,
            &obj,
            "/nonexistent/grass-test-cc",
            &config,
            None,
            &env,
        )
        .expect_err("missing cc must fail");
        assert!(error.contains("could not run C compiler"), "{error}");
        let _ = log;
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&cache);
    }
}
