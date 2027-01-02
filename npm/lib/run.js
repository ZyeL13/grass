'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const https = require('node:https');
const os = require('node:os');
const path = require('node:path');
const zlib = require('node:zlib');
const { spawn } = require('node:child_process');

const packageJson = require('../package.json');
const pinnedHashes = require('../pinned-hashes.json');

const VERSION = packageJson.version;
const REPOSITORY = 'ZyeL13/grass';
const MAX_ARCHIVE_BYTES = 64 * 1024 * 1024;
const MAX_CHECKSUM_BYTES = 64 * 1024;
const MAX_BINARY_BYTES = 128 * 1024 * 1024;
const MAX_TOTAL_BYTES = 256 * 1024 * 1024;
const DOWNLOAD_TIMEOUT_MS = 30_000;
const TARGETS = new Map([
  ['linux:x64', 'linux-x64'],
  ['linux:arm64', 'linux-arm64'],
  ['android:arm64', 'android-arm64'],
]);

function targetFor(platform = process.platform, arch = process.arch) {
  const target = TARGETS.get(`${platform}:${arch}`);
  if (!target) {
    throw new Error(
      `unsupported platform ${platform}/${arch}; ` +
        'prebuilt Grass is available for linux/x64, linux/arm64, ' +
        'and android/arm64 (Termux). Build from source instead: ' +
        'https://github.com/ZyeL13/grass#getting-started',
    );
  }
  return target;
}

function assetName(version = VERSION, target = targetFor()) {
  return `grass-v${version}-${target}.zip`;
}

function releaseBaseUrl(version = VERSION) {
  return `https://github.com/${REPOSITORY}/releases/download/v${version}`;
}

function cacheRoot(env = process.env) {
  if (env.GRASS_NPM_CACHE_DIR) return env.GRASS_NPM_CACHE_DIR;
  if (env.XDG_CACHE_HOME) return path.join(env.XDG_CACHE_HOME, 'grass-lang');
  return path.join(os.homedir(), '.cache', 'grass-lang');
}

function installDir(options = {}) {
  const version = options.version || VERSION;
  const target = options.target || targetFor(options.platform, options.arch);
  return path.join(options.cacheDir || cacheRoot(options.env), version, target);
}

// The hashes pinned in this npm package for a
// version/target, or null: the release archive and both
// binaries inside it. Pins are filled from the published
// release after the tag workflow runs and before
// `npm publish` (the prepublish gate refuses an empty or
// incomplete pin set, audit A-M2-R), so a published
// wrapper always carries them; the same-origin
// SHA256SUMS fetched with the archive is then only a
// cross-check, never the sole authority (audit A-M2).
// Pinning the binaries as well as the archive is what
// binds the cache (audit A-M1-R): the archive hash alone
// cannot authenticate extracted files, and a marker
// inside the cache directory can be rewritten by anyone
// who can plant files there, pin included.
// options.pinnedHashes is the test seam.
const PIN_TARGETS = ['linux-x64', 'linux-arm64', 'android-arm64'];
const PIN_FIELDS = ['archive', 'grass', 'grassc'];

function isHash(value) {
  return typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
}

function pinnedEntry(version, target, options = {}) {
  const pins = options.pinnedHashes || pinnedHashes.pins || {};
  const byTarget = pins[version];
  const pin = byTarget && byTarget[target];
  if (!pin || typeof pin !== 'object' || Array.isArray(pin)) return null;
  if (Object.keys(pin).sort().join(',') !== [...PIN_FIELDS].sort().join(',')) {
    return null;
  }
  if (!PIN_FIELDS.every((field) => isHash(pin[field]))) return null;
  return { archive: pin.archive, grass: pin.grass, grassc: pin.grassc };
}

// Publish-time completeness check for the whole pin set
// (audit A-M2-R): the current version must pin every
// target, every entry must carry exactly the archive and
// both binary hashes, and no hash may repeat (a repeated
// hash is a copy-paste pin, not three targets' bytes).
// Returns a list of problems; empty means publishable.
// This runs from `prepublishOnly`, not from the test
// suite: before the tag workflow runs, an empty pin set
// is the honest state of the repository, and the wrapper
// already refuses to download without a pin.
function validatePinnedHashes(pins, version = VERSION) {
  const problems = [];
  if (!pins || typeof pins !== 'object' || Array.isArray(pins)) {
    return ['pinned-hashes.json: "pins" must be an object'];
  }
  const seen = new Map();
  for (const [pinVersion, byTarget] of Object.entries(pins)) {
    if (!/^\d+\.\d+\.\d+$/.test(pinVersion)) {
      problems.push(`pinned-hashes.json: bad version key ${JSON.stringify(pinVersion)}`);
      continue;
    }
    if (!byTarget || typeof byTarget !== 'object' || Array.isArray(byTarget)) {
      problems.push(`pinned-hashes.json: pins[${pinVersion}] must be an object`);
      continue;
    }
    for (const target of Object.keys(byTarget)) {
      if (!PIN_TARGETS.includes(target)) {
        problems.push(`pinned-hashes.json: pins[${pinVersion}] has unknown target ${target}`);
      }
    }
    for (const target of PIN_TARGETS) {
      const entry = pinnedEntry(pinVersion, target, { pinnedHashes: pins });
      if (!entry) {
        if (pinVersion === version || target in byTarget) {
          problems.push(
            `pinned-hashes.json: pins[${pinVersion}][${target}] must pin ` +
              'exactly archive, grass, and grassc SHA256 hashes',
          );
        }
        continue;
      }
      for (const field of PIN_FIELDS) {
        const hash = entry[field];
        if (seen.has(hash)) {
          problems.push(
            `pinned-hashes.json: hash for ${pinVersion}/${target}/${field} ` +
              `repeats ${seen.get(hash)}`,
          );
        } else {
          seen.set(hash, `${pinVersion}/${target}/${field}`);
        }
      }
    }
  }
  if (!(version in pins)) {
    problems.push(
      `pinned-hashes.json: no pins for current version ${version}; ` +
        'fill them from the published release pinned-hashes.json before npm publish',
    );
  }
  return problems;
}

// Hash through an open descriptor with a size cap
// (audit LOW sparse-cache DoS): a planted sparse file
// of unbounded size must be refused by its stat, not
// read into memory first. O_NOFOLLOW keeps the hashed
// bytes the file that was stat'ed, not a symlink swap.
function sha256File(file, maxBytes = MAX_BINARY_BYTES) {
  const flags =
    fs.constants.O_RDONLY | (fs.constants.O_NOFOLLOW || 0);
  const fd = fs.openSync(file, flags);
  try {
    const stat = fs.fstatSync(fd);
    if (!stat.isFile() || stat.size > maxBytes) {
      throw new Error(`refusing to hash oversized file: ${file}`);
    }
    const hash = crypto.createHash('sha256');
    const buffer = Buffer.alloc(1024 * 1024);
    let total = 0;
    for (;;) {
      const read = fs.readSync(fd, buffer, 0, buffer.length, null);
      if (read === 0) break;
      total += read;
      if (total > maxBytes) {
        throw new Error(`refusing to hash oversized file: ${file}`);
      }
      hash.update(buffer.subarray(0, read));
    }
    return hash.digest('hex');
  } finally {
    fs.closeSync(fd);
  }
}

// Bounded marker read through a descriptor, same
// reasoning as sha256File: stat-then-readFileSync lets
// a swapped-in huge file be read whole.
function readBoundedFile(file, maxBytes) {
  const flags =
    fs.constants.O_RDONLY | (fs.constants.O_NOFOLLOW || 0);
  const fd = fs.openSync(file, flags);
  try {
    const stat = fs.fstatSync(fd);
    if (!stat.isFile() || stat.size > maxBytes) {
      throw new Error(`refusing to read oversized file: ${file}`);
    }
    const chunks = [];
    let total = 0;
    const buffer = Buffer.alloc(8192);
    for (;;) {
      const read = fs.readSync(fd, buffer, 0, buffer.length, null);
      if (read === 0) break;
      total += read;
      if (total > maxBytes) {
        throw new Error(`refusing to read oversized file: ${file}`);
      }
      chunks.push(Buffer.from(buffer.subarray(0, read)));
    }
    return Buffer.concat(chunks, total).toString('utf8');
  } finally {
    fs.closeSync(fd);
  }
}

// A cache entry is trusted only when it is bound end to
// end to the pins in this package (audit A-M1/A-M1-R):
// the directory, both binaries and the marker are
// regular files, never symlinks, and both binaries hash
// to the binary hashes pinned in this package. The
// marker must also name this exact version/target/asset
// and the pinned hashes, but it is consistency metadata,
// never the authority: an informed plant that copies the
// public pin into a forged marker and records its own
// binaries' hashes there still fails, because the
// binaries do not hash to the pinned values. A planted
// pair, a swapped binary, or a symlinked entry is
// reinstalled from the pinned archive instead of run.
function cachedInstall(dir, expected = {}) {
  const version = expected.version || VERSION;
  const target = expected.target || targetFor();
  const pin = pinnedEntry(version, target, expected);
  if (!pin) return null;
  const grass = path.join(dir, 'grass');
  const grassc = path.join(dir, 'grassc');
  const marker = path.join(dir, '.grass-release.json');
  try {
    if (!fs.lstatSync(dir).isDirectory()) return null;
    for (const file of [grass, grassc, marker]) {
      const stat = fs.lstatSync(file);
      if (!stat.isFile() || stat.isSymbolicLink()) return null;
    }
    const record = JSON.parse(readBoundedFile(marker, 4096));
    if (
      record.version !== version ||
      record.target !== target ||
      record.asset !== assetName(version, target) ||
      record.archiveSha256 !== pin.archive ||
      record.grassSha256 !== pin.grass ||
      record.grasscSha256 !== pin.grassc
    ) {
      return null;
    }
    for (const [file, hash] of [
      [grass, pin.grass],
      [grassc, pin.grassc],
    ]) {
      fs.accessSync(file, fs.constants.X_OK);
      if (sha256File(file) !== hash) return null;
    }
    return { dir, grass, grassc, sha256: pin.archive, cached: true };
  } catch {
    return null;
  }
}

// Remove a rejected cache entry without ever following
// a symlink into whatever it points at.
function removeCacheEntry(dir) {
  let stat;
  try {
    stat = fs.lstatSync(dir);
  } catch {
    return;
  }
  if (stat.isSymbolicLink() || !stat.isDirectory()) {
    fs.unlinkSync(dir);
  } else {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

function downloadBuffer(url, options = {}) {
  const maxBytes = options.maxBytes || MAX_ARCHIVE_BYTES;
  const redirectsLeft = options.redirectsLeft ?? 5;
  const allowHttp = options.allowHttp === true;

  return new Promise((resolve, reject) => {
    let parsed;
    try {
      parsed = new URL(url);
    } catch {
      reject(new Error(`invalid download URL: ${url}`));
      return;
    }
    if (parsed.protocol !== 'https:' && !(allowHttp && parsed.protocol === 'http:')) {
      reject(new Error(`refusing non-HTTPS download: ${parsed.href}`));
      return;
    }

    const client = parsed.protocol === 'https:' ? https : http;
    const request = client.get(
      parsed,
      {
        headers: {
          Accept: 'application/octet-stream',
          'User-Agent': `grass-lang/${VERSION}`,
        },
      },
      (response) => {
        const status = response.statusCode || 0;
        if ([301, 302, 303, 307, 308].includes(status)) {
          response.resume();
          if (redirectsLeft <= 0) {
            reject(new Error(`too many redirects downloading ${url}`));
            return;
          }
          if (!response.headers.location) {
            reject(new Error(`redirect without Location downloading ${url}`));
            return;
          }
          const next = new URL(response.headers.location, parsed).href;
          downloadBuffer(next, {
            ...options,
            redirectsLeft: redirectsLeft - 1,
          }).then(resolve, reject);
          return;
        }
        if (status !== 200) {
          response.resume();
          reject(new Error(`download failed with HTTP ${status}: ${url}`));
          return;
        }

        const declared = Number(response.headers['content-length']);
        if (Number.isFinite(declared) && declared > maxBytes) {
          response.destroy();
          reject(new Error(`download exceeds ${maxBytes} bytes: ${url}`));
          return;
        }

        const chunks = [];
        let total = 0;
        response.on('data', (chunk) => {
          total += chunk.length;
          if (total > maxBytes) {
            response.destroy();
            reject(new Error(`download exceeds ${maxBytes} bytes: ${url}`));
            return;
          }
          chunks.push(chunk);
        });
        response.on('end', () => resolve(Buffer.concat(chunks, total)));
        response.on('error', reject);
      },
    );
    request.setTimeout(DOWNLOAD_TIMEOUT_MS, () => {
      request.destroy(new Error(`download timed out: ${url}`));
    });
    request.on('error', reject);
  });
}

function parseChecksums(text, wantedAsset) {
  let found = null;
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) continue;
    const match = /^([0-9a-fA-F]{64})[ \t]+\*?([^ \t]+)$/.exec(line);
    if (!match) throw new Error('malformed SHA256SUMS line');
    const [, sha256, name] = match;
    if (name === wantedAsset) {
      if (found) throw new Error(`duplicate checksum for ${wantedAsset}`);
      found = sha256.toLowerCase();
    }
  }
  if (!found) throw new Error(`SHA256SUMS has no entry for ${wantedAsset}`);
  return found;
}

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n += 1) {
    let c = n;
    for (let k = 0; k < 8; k += 1) {
      c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(buffer) {
  let crc = 0xffffffff;
  for (const byte of buffer) {
    crc = CRC_TABLE[(crc ^ byte) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function extractZip(buffer, destination) {
  if (buffer.length < 22) throw new Error('release archive is too small');

  let eocd = -1;
  const scanStart = Math.max(0, buffer.length - 22 - 0xffff);
  for (let i = buffer.length - 22; i >= scanStart; i -= 1) {
    if (buffer.readUInt32LE(i) === 0x06054b50) {
      const commentLength = buffer.readUInt16LE(i + 20);
      if (i + 22 + commentLength === buffer.length) {
        eocd = i;
        break;
      }
    }
  }
  if (eocd < 0) throw new Error('release archive has no zip directory');

  const disk = buffer.readUInt16LE(eocd + 4);
  const centralDisk = buffer.readUInt16LE(eocd + 6);
  const entriesOnDisk = buffer.readUInt16LE(eocd + 8);
  const entries = buffer.readUInt16LE(eocd + 10);
  const centralSize = buffer.readUInt32LE(eocd + 12);
  const centralOffset = buffer.readUInt32LE(eocd + 16);
  if (
    disk !== 0 ||
    centralDisk !== 0 ||
    entriesOnDisk !== entries ||
    entries !== 2 ||
    centralOffset + centralSize !== eocd
  ) {
    throw new Error('release archive directory is not the expected pair');
  }

  const wanted = new Set(['grass', 'grassc']);
  const seen = new Set();
  let offset = centralOffset;
  let total = 0;

  for (let entryIndex = 0; entryIndex < entries; entryIndex += 1) {
    if (offset + 46 > eocd || buffer.readUInt32LE(offset) !== 0x02014b50) {
      throw new Error('release archive has a malformed central directory');
    }
    const flags = buffer.readUInt16LE(offset + 8);
    const method = buffer.readUInt16LE(offset + 10);
    const expectedCrc = buffer.readUInt32LE(offset + 16);
    const compressedSize = buffer.readUInt32LE(offset + 20);
    const uncompressedSize = buffer.readUInt32LE(offset + 24);
    const nameLength = buffer.readUInt16LE(offset + 28);
    const extraLength = buffer.readUInt16LE(offset + 30);
    const commentLength = buffer.readUInt16LE(offset + 32);
    const externalAttributes = buffer.readUInt32LE(offset + 38);
    const localOffset = buffer.readUInt32LE(offset + 42);
    const nameStart = offset + 46;
    const nameEnd = nameStart + nameLength;
    if (nameEnd + extraLength + commentLength > eocd) {
      throw new Error('release archive entry overruns the directory');
    }
    const name = buffer.toString('utf8', nameStart, nameEnd);
    if (!wanted.has(name) || seen.has(name)) {
      throw new Error(`release archive has unexpected entry ${JSON.stringify(name)}`);
    }
    seen.add(name);

    const unixMode = externalAttributes >>> 16;
    const fileType = unixMode & 0o170000;
    if (fileType !== 0 && fileType !== 0o100000) {
      throw new Error(`release archive entry ${name} is not a regular file`);
    }
    if (flags & 0x0001 || flags & 0x0008) {
      throw new Error(`release archive entry ${name} uses unsupported zip flags`);
    }
    if (method !== 0 && method !== 8) {
      throw new Error(`release archive entry ${name} uses unsupported compression`);
    }
    if (
      compressedSize === 0xffffffff ||
      uncompressedSize === 0xffffffff ||
      localOffset === 0xffffffff ||
      uncompressedSize > MAX_BINARY_BYTES
    ) {
      throw new Error(`release archive entry ${name} is too large`);
    }
    total += uncompressedSize;
    if (total > MAX_TOTAL_BYTES) {
      throw new Error('release archive expands beyond the size cap');
    }

    if (localOffset + 30 > centralOffset || buffer.readUInt32LE(localOffset) !== 0x04034b50) {
      throw new Error(`release archive entry ${name} has no local header`);
    }
    const localFlags = buffer.readUInt16LE(localOffset + 6);
    const localMethod = buffer.readUInt16LE(localOffset + 8);
    const localNameLength = buffer.readUInt16LE(localOffset + 26);
    const localExtraLength = buffer.readUInt16LE(localOffset + 28);
    const localNameStart = localOffset + 30;
    const dataStart = localNameStart + localNameLength + localExtraLength;
    const dataEnd = dataStart + compressedSize;
    const localName = buffer.toString('utf8', localNameStart, localNameStart + localNameLength);
    if (
      localFlags !== flags ||
      localMethod !== method ||
      localName !== name ||
      dataEnd > centralOffset
    ) {
      throw new Error(`release archive entry ${name} does not match its local header`);
    }

    const compressed = buffer.subarray(dataStart, dataEnd);
    let data;
    try {
      data =
        method === 0
          ? Buffer.from(compressed)
          : zlib.inflateRawSync(compressed, { maxOutputLength: uncompressedSize });
    } catch (error) {
      throw new Error(`release archive entry ${name} cannot be inflated: ${error.message}`);
    }
    if (data.length !== uncompressedSize || crc32(data) !== expectedCrc) {
      throw new Error(`release archive entry ${name} failed its CRC/size check`);
    }

    fs.writeFileSync(path.join(destination, name), data, { mode: 0o755 });
    offset = nameEnd + extraLength + commentLength;
  }

  if (offset !== eocd || seen.size !== wanted.size) {
    throw new Error('release archive does not contain exactly grass and grassc');
  }
}

async function ensureInstalled(options = {}) {
  const version = options.version || VERSION;
  const target = options.target || targetFor(options.platform, options.arch);
  const dir = installDir({ ...options, version, target });
  const pin = pinnedEntry(version, target, options);
  if (!pin) {
    throw new Error(
      `no pinned archive/binary hashes for grass ${version} (${target}) in this ` +
        'grass-lang package; refusing to trust a same-origin checksum. ' +
        'Build from source instead: https://github.com/ZyeL13/grass#getting-started',
    );
  }
  const cached = cachedInstall(dir, { ...options, version, target });
  if (cached) return cached;

  const asset = assetName(version, target);
  const baseUrl = (options.baseUrl || releaseBaseUrl(version)).replace(/\/$/, '');
  const download = options.downloadBuffer || downloadBuffer;
  const [archive, checksumText] = await Promise.all([
    download(`${baseUrl}/${asset}`, {
      maxBytes: MAX_ARCHIVE_BYTES,
      allowHttp: options.allowHttp,
    }),
    download(`${baseUrl}/SHA256SUMS`, {
      maxBytes: MAX_CHECKSUM_BYTES,
      allowHttp: options.allowHttp,
    }).then((buffer) => buffer.toString('utf8')),
  ]);

  const expected = parseChecksums(checksumText, asset);
  const actual = crypto.createHash('sha256').update(archive).digest('hex');
  if (actual !== pin.archive || expected !== pin.archive) {
    throw new Error(
      `checksum mismatch for ${asset}: pinned ${pin.archive}, SHA256SUMS says ` +
        `${expected}, archive hashes to ${actual}; refusing to install`,
    );
  }

  const parent = path.dirname(dir);
  // A symlinked version directory would redirect the
  // install (and later execution) outside the cache;
  // replace the link itself, never its target.
  try {
    if (fs.lstatSync(parent).isSymbolicLink()) fs.unlinkSync(parent);
  } catch {
    // Absent is the normal first-run case.
  }
  fs.mkdirSync(parent, { recursive: true, mode: 0o755 });
  const temp = fs.mkdtempSync(path.join(parent, '.grass-install-'));
  try {
    extractZip(archive, temp);
    // The extracted pair must hash to the pinned binary
    // hashes, not merely come out of a pinned archive: a
    // pin set whose archive and binary hashes disagree
    // (maintainer copy error) refuses instead of caching
    // a pair the cache check would reject forever.
    const grassSha256 = sha256File(path.join(temp, 'grass'));
    const grasscSha256 = sha256File(path.join(temp, 'grassc'));
    if (grassSha256 !== pin.grass || grasscSha256 !== pin.grassc) {
      throw new Error(
        `binary hash mismatch for ${asset}: pinned grass ${pin.grass} / ` +
          `grassc ${pin.grassc}, archive contains ${grassSha256} / ` +
          `${grasscSha256}; refusing to install`,
      );
    }
    const record = {
      version,
      target,
      asset,
      archiveSha256: pin.archive,
      grassSha256,
      grasscSha256,
    };
    fs.writeFileSync(
      path.join(temp, '.grass-release.json'),
      `${JSON.stringify(record, null, 2)}\n`,
      { mode: 0o644 },
    );

    const bound = { ...options, version, target };
    const installed = cachedInstall(temp, bound);
    if (!installed) throw new Error('release archive did not produce an executable pair');

    const raced = cachedInstall(dir, bound);
    if (raced) return raced;
    removeCacheEntry(dir);
    try {
      fs.renameSync(temp, dir);
    } catch (error) {
      const winner = cachedInstall(dir, bound);
      if (!winner) throw error;
      return winner;
    }
    return { ...cachedInstall(dir, bound), cached: false };
  } finally {
    fs.rmSync(temp, { recursive: true, force: true });
  }
}

function runChild(installed, args, options = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(installed.grass, args, {
      stdio: 'inherit',
      shell: false,
      env: { ...process.env, ...(options.env || {}), GRASS_GRASSC: installed.grassc },
    });
    const forwarders = new Map();
    for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
      const forward = () => {
        if (!child.killed) child.kill(signal);
      };
      forwarders.set(signal, forward);
      process.on(signal, forward);
    }
    child.on('error', (error) => {
      for (const [signal, forward] of forwarders) process.off(signal, forward);
      reject(error);
    });
    child.on('exit', (code, signal) => {
      for (const [signalName, forward] of forwarders) process.off(signalName, forward);
      if (signal) {
        const number = os.constants.signals[signal] || 1;
        resolve(128 + number);
      } else {
        resolve(code ?? 1);
      }
    });
  });
}

async function main(args = process.argv.slice(2), options = {}) {
  let installed = await ensureInstalled(options);
  // TOCTOU narrowing (audit LOW): re-verify the pair
  // against the pins immediately before spawning, so a
  // swap between install-check and exec is caught and
  // reinstalled rather than run. The residual window
  // between this check and execve is same-user only:
  // anyone who can write the cache and win that race
  // already runs code as this user.
  const bound = {
    ...options,
    version: options.version || VERSION,
    target: options.target || targetFor(options.platform, options.arch),
  };
  if (!cachedInstall(installed.dir, bound)) {
    installed = await ensureInstalled(options);
    if (!cachedInstall(installed.dir, bound)) {
      throw new Error('installed Grass pair failed pin verification; refusing to run');
    }
  }
  return runChild(installed, args, options);
}

module.exports = {
  VERSION,
  assetName,
  cacheRoot,
  cachedInstall,
  crc32,
  downloadBuffer,
  ensureInstalled,
  extractZip,
  installDir,
  main,
  parseChecksums,
  pinnedEntry,
  releaseBaseUrl,
  runChild,
  targetFor,
  validatePinnedHashes,
};
