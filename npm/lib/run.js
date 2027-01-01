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

// The archive hash pinned in this npm package for a
// version/target, or null. Pins are filled from the
// published release after the tag workflow runs and
// before `npm publish`, so a published wrapper always
// carries one; the same-origin SHA256SUMS fetched with
// the archive is then only a cross-check, never the
// sole authority (audit A-M2). options.pinnedHashes is
// the test seam.
function pinnedHash(version, target, options = {}) {
  const pins = options.pinnedHashes || pinnedHashes.pins || {};
  const byTarget = pins[version];
  const pin = byTarget && byTarget[target];
  return typeof pin === 'string' && /^[0-9a-f]{64}$/.test(pin) ? pin : null;
}

function sha256File(file) {
  return crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex');
}

// A cache entry is trusted only when it is bound end to
// end (audit A-M1): the directory, both binaries and the
// marker are regular files, never symlinks; the marker
// names this exact version/target/asset and the archive
// hash pinned in this package; and both binaries still
// hash to the values recorded when the verified archive
// was installed. A planted pair, a swapped binary, or a
// symlinked entry fails every check and is reinstalled
// from the pinned archive instead of executed.
function cachedInstall(dir, expected = {}) {
  const version = expected.version || VERSION;
  const target = expected.target || targetFor();
  const pin = pinnedHash(version, target, expected);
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
    if (fs.lstatSync(marker).size > 4096) return null;
    const record = JSON.parse(fs.readFileSync(marker, 'utf8'));
    if (
      record.version !== version ||
      record.target !== target ||
      record.asset !== assetName(version, target) ||
      record.archiveSha256 !== pin ||
      !/^[0-9a-f]{64}$/.test(record.grassSha256 || '') ||
      !/^[0-9a-f]{64}$/.test(record.grasscSha256 || '')
    ) {
      return null;
    }
    for (const [file, hash] of [
      [grass, record.grassSha256],
      [grassc, record.grasscSha256],
    ]) {
      fs.accessSync(file, fs.constants.X_OK);
      if (sha256File(file) !== hash) return null;
    }
    return { dir, grass, grassc, sha256: pin, cached: true };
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
  const pin = pinnedHash(version, target, options);
  if (!pin) {
    throw new Error(
      `no pinned archive hash for grass ${version} (${target}) in this ` +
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
  if (actual !== pin || expected !== pin) {
    throw new Error(
      `checksum mismatch for ${asset}: pinned ${pin}, SHA256SUMS says ` +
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
    const record = {
      version,
      target,
      asset,
      archiveSha256: pin,
      grassSha256: sha256File(path.join(temp, 'grass')),
      grasscSha256: sha256File(path.join(temp, 'grassc')),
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
  const installed = await ensureInstalled(options);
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
  pinnedHash,
  releaseBaseUrl,
  runChild,
  targetFor,
};
