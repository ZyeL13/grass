'use strict';

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const {
  VERSION,
  assetName,
  crc32,
  ensureInstalled,
  extractZip,
  parseChecksums,
  targetFor,
  validatePinnedHashes,
} = require('../lib/run');
const { checkPins } = require('../scripts/check-pins');

function makeZip(entries) {
  const locals = [];
  const centrals = [];
  let offset = 0;
  for (const [name, data] of entries) {
    const nameBuffer = Buffer.from(name);
    const crc = crc32(data);
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(data.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(nameBuffer.length, 26);
    locals.push(local, nameBuffer, data);

    const central = Buffer.alloc(46);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE(20, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt32LE(crc, 16);
    central.writeUInt32LE(data.length, 20);
    central.writeUInt32LE(data.length, 24);
    central.writeUInt16LE(nameBuffer.length, 28);
    central.writeUInt32LE((0o100755 << 16) >>> 0, 38);
    central.writeUInt32LE(offset, 42);
    centrals.push(central, nameBuffer);
    offset += local.length + nameBuffer.length + data.length;
  }
  const centralSize = centrals.reduce((sum, part) => sum + part.length, 0);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(centralSize, 12);
  eocd.writeUInt32LE(offset, 16);
  return Buffer.concat([...locals, ...centrals, eocd]);
}

function pairZip() {
  return makeZip([
    ['grass', Buffer.from('#!/bin/sh\necho grass\n')],
    ['grassc', Buffer.from('#!/bin/sh\necho grassc\n')],
  ]);
}

function sha256(data) {
  return crypto.createHash('sha256').update(data).digest('hex');
}

// The pin set for pairZip() on linux-x64: archive hash
// plus both binary hashes (audit A-M1-R).
function pairPins(archive = pairZip()) {
  return {
    [VERSION]: {
      'linux-x64': {
        archive: sha256(archive),
        grass: sha256('#!/bin/sh\necho grass\n'),
        grassc: sha256('#!/bin/sh\necho grassc\n'),
      },
    },
  };
}

test('targets and asset names are the release contract', () => {
  assert.equal(VERSION, '1.4.0');
  assert.equal(targetFor('linux', 'x64'), 'linux-x64');
  assert.equal(targetFor('linux', 'arm64'), 'linux-arm64');
  assert.equal(targetFor('android', 'arm64'), 'android-arm64');
  assert.equal(assetName('1.3.2', 'android-arm64'), 'grass-v1.3.2-android-arm64.zip');
  assert.throws(() => targetFor('darwin', 'arm64'), /unsupported platform/);
  assert.throws(() => targetFor('android', 'x64'), /unsupported platform/);
});

test('checksum parsing is exact', () => {
  const sha = 'a'.repeat(64);
  assert.equal(parseChecksums(`${sha}  grass-v1.4.0-linux-x64.zip\n`, 'grass-v1.4.0-linux-x64.zip'), sha);
  assert.throws(() => parseChecksums(`${sha}  other.zip\n`, 'grass-v1.4.0-linux-x64.zip'), /no entry/);
  assert.throws(() => parseChecksums('not a checksum\n', 'x.zip'), /malformed/);
});

test('zip extraction accepts only the executable pair', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'grass-npm-test-'));
  extractZip(pairZip(), dir);
  assert.equal(fs.readFileSync(path.join(dir, 'grass'), 'utf8'), '#!/bin/sh\necho grass\n');
  assert.ok(fs.statSync(path.join(dir, 'grassc')).mode & 0o111);

  const evil = makeZip([
    ['grass', Buffer.from('x')],
    ['../grassc', Buffer.from('x')],
  ]);
  assert.throws(() => extractZip(evil, dir), /unexpected entry/);
});

test('ensureInstalled verifies, caches, and then stays offline', async () => {
  const cacheDir = fs.mkdtempSync(path.join(os.tmpdir(), 'grass-npm-cache-'));
  const archive = pairZip();
  const sha = crypto.createHash('sha256').update(archive).digest('hex');
  let downloads = 0;
  const downloadBuffer = async (url) => {
    downloads += 1;
    if (url.endsWith('/SHA256SUMS')) {
      return Buffer.from(`${sha}  grass-v1.4.0-linux-x64.zip\n`);
    }
    assert.ok(url.endsWith('/grass-v1.4.0-linux-x64.zip'));
    return archive;
  };

  const pinnedHashes = pairPins(archive);
  const first = await ensureInstalled({
    cacheDir,
    target: 'linux-x64',
    pinnedHashes,
    baseUrl: 'https://example.invalid/releases/v1.3.2',
    downloadBuffer,
  });
  assert.equal(first.cached, false);
  assert.equal(first.sha256, sha);
  assert.equal(downloads, 2);

  const second = await ensureInstalled({
    cacheDir,
    target: 'linux-x64',
    pinnedHashes,
    downloadBuffer: async () => {
      throw new Error('must not download');
    },
  });
  assert.equal(second.cached, true);
  assert.equal(second.grass, first.grass);
});

test('ensureInstalled refuses a checksum mismatch', async () => {
  const cacheDir = fs.mkdtempSync(path.join(os.tmpdir(), 'grass-npm-cache-'));
  const archive = pairZip();
  const pinnedHashes = pairPins(archive);
  pinnedHashes[VERSION]['linux-x64'].archive = 'f'.repeat(64);
  await assert.rejects(
    ensureInstalled({
      cacheDir,
      target: 'linux-x64',
      pinnedHashes,
      baseUrl: 'https://example.invalid/releases/v1.3.2',
      downloadBuffer: async (url) =>
        url.endsWith('/SHA256SUMS')
          ? Buffer.from(`${'0'.repeat(64)}  grass-v1.4.0-linux-x64.zip\n`)
          : archive,
    }),
    /checksum mismatch/,
  );
  // Archive pin right, binary pin wrong: the extracted
  // pair is refused, never cached (audit A-M1-R).
  const binaryPins = pairPins(archive);
  binaryPins[VERSION]['linux-x64'].grass = 'e'.repeat(64);
  const sha = sha256(archive);
  await assert.rejects(
    ensureInstalled({
      cacheDir: fs.mkdtempSync(path.join(os.tmpdir(), 'grass-npm-cache-')),
      target: 'linux-x64',
      pinnedHashes: binaryPins,
      downloadBuffer: async (url) =>
        url.endsWith('/SHA256SUMS')
          ? Buffer.from(`${sha}  ${assetName(VERSION, 'linux-x64')}\n`)
          : archive,
    }),
    /binary hash mismatch/,
  );
});

test('planted or symlinked cache entries are reinstalled, never run', async () => {
  const archive = pairZip();
  const sha = sha256(archive);
  const pinnedHashes = pairPins(archive);
  const pin = pinnedHashes[VERSION]['linux-x64'];
  const downloadBuffer = async (url) =>
    url.endsWith('/SHA256SUMS')
      ? Buffer.from(`${sha}  ${assetName(VERSION, 'linux-x64')}\n`)
      : archive;

  for (const plant of ['planted', 'symlink', 'swapped', 'informed', 'sparse']) {
    const cacheDir = fs.mkdtempSync(path.join(os.tmpdir(), 'grass-npm-cache-'));
    const dir = path.join(cacheDir, VERSION, 'linux-x64');
    fs.mkdirSync(path.dirname(dir), { recursive: true });
    if (plant === 'symlink') {
      const elsewhere = fs.mkdtempSync(path.join(os.tmpdir(), 'grass-npm-else-'));
      fs.writeFileSync(path.join(elsewhere, 'grass'), '#!/bin/sh\necho planted\n', { mode: 0o755 });
      fs.writeFileSync(path.join(elsewhere, 'grassc'), '#!/bin/sh\necho planted\n', { mode: 0o755 });
      fs.symlinkSync(elsewhere, dir);
    } else {
      fs.mkdirSync(dir, { recursive: true });
      const body = '#!/bin/sh\necho planted\n';
      fs.writeFileSync(path.join(dir, 'grass'), body, { mode: 0o755 });
      if (plant === 'sparse') {
        // Sparse-cache DoS (audit LOW): a huge sparse
        // binary must be refused by size, not read whole
        // into memory by the hash check.
        fs.truncateSync(path.join(dir, 'grass'), 512 * 1024 * 1024);
      }
      fs.writeFileSync(path.join(dir, 'grassc'), body, { mode: 0o755 });
      const hash = sha256(body);
      // Self-consistent marker, but not bound to the pin
      // (planted); bound to the pin with binary hashes
      // that no longer match the files (swapped); or the
      // informed plant (audit A-M1-R): the marker copies
      // every public pin exactly — archive and both
      // binary hashes — while the binaries are planted.
      // The old marker-as-authority check executed the
      // self-consistent form of this; only hashing the
      // binaries against the pins themselves refuses it.
      fs.writeFileSync(
        path.join(dir, '.grass-release.json'),
        JSON.stringify({
          version: VERSION,
          target: 'linux-x64',
          asset: assetName(VERSION, 'linux-x64'),
          archiveSha256: plant === 'planted' ? 'a'.repeat(64) : pin.archive,
          grassSha256:
            plant === 'swapped' ? 'b'.repeat(64)
            : plant === 'planted' ? hash
            : pin.grass,
          grasscSha256:
            plant === 'swapped' ? 'b'.repeat(64)
            : plant === 'planted' ? hash
            : pin.grassc,
        }),
      );
    }
    const installed = await ensureInstalled({
      cacheDir,
      target: 'linux-x64',
      pinnedHashes,
      downloadBuffer,
    });
    assert.equal(installed.cached, false, plant);
    assert.equal(
      fs.readFileSync(installed.grass, 'utf8'),
      '#!/bin/sh\necho grass\n',
      plant,
    );
    assert.ok(!fs.lstatSync(dir).isSymbolicLink(), plant);
  }
});

test('no pin in the package means no download is trusted', async () => {
  const cacheDir = fs.mkdtempSync(path.join(os.tmpdir(), 'grass-npm-cache-'));
  await assert.rejects(
    ensureInstalled({
      cacheDir,
      target: 'linux-x64',
      pinnedHashes: {},
      downloadBuffer: async () => {
        throw new Error('must not download');
      },
    }),
    /no pinned archive\/binary hashes/,
  );
  // Archive-only pin (the v1.3.1 shape) is not a pin.
  await assert.rejects(
    ensureInstalled({
      cacheDir,
      target: 'linux-x64',
      pinnedHashes: { [VERSION]: { 'linux-x64': 'a'.repeat(64) } },
      downloadBuffer: async () => {
        throw new Error('must not download');
      },
    }),
    /no pinned archive\/binary hashes/,
  );
});

test('publish gate refuses empty or incomplete pins (audit A-M2-R)', () => {
  const entry = (seed) => ({
    archive: sha256(`${seed}-archive`),
    grass: sha256(`${seed}-grass`),
    grassc: sha256(`${seed}-grassc`),
  });
  const complete = {
    [VERSION]: {
      'linux-x64': entry('x64'),
      'linux-arm64': entry('arm64'),
      'android-arm64': entry('android'),
    },
  };
  assert.deepEqual(validatePinnedHashes(complete), []);
  assert.deepEqual(checkPins(complete), []);
  // Empty, missing version, missing target, extra
  // target, archive-only, malformed, and copy-pasted
  // hashes all refuse.
  assert.ok(validatePinnedHashes({}).length > 0);
  assert.ok(checkPins({}).length > 0);
  assert.ok(validatePinnedHashes({ '0.0.1': complete[VERSION] }).length > 0);
  const missing = structuredClone(complete);
  delete missing[VERSION]['android-arm64'];
  assert.ok(validatePinnedHashes(missing).length > 0);
  const extra = structuredClone(complete);
  extra[VERSION]['darwin-arm64'] = entry('darwin');
  assert.ok(validatePinnedHashes(extra).length > 0);
  const archiveOnly = structuredClone(complete);
  archiveOnly[VERSION]['linux-x64'] = 'a'.repeat(64);
  assert.ok(validatePinnedHashes(archiveOnly).length > 0);
  const malformed = structuredClone(complete);
  malformed[VERSION]['linux-x64'].grass = 'not-a-hash';
  assert.ok(validatePinnedHashes(malformed).length > 0);
  const copied = structuredClone(complete);
  copied[VERSION]['linux-arm64'] = { ...copied[VERSION]['linux-x64'] };
  assert.ok(validatePinnedHashes(copied).length > 0);
  // The gate is wired where publish cannot skip it.
  const pkg = JSON.parse(
    fs.readFileSync(path.join(__dirname, '..', 'package.json'), 'utf8'),
  );
  assert.match(pkg.scripts.prepublishOnly, /check-pins\.js/);
  // Publishing a prebuilt tarball skips prepublishOnly,
  // so tarball creation itself is gated too.
  assert.match(pkg.scripts.prepack, /check-pins\.js/);
  assert.ok(pkg.files.includes('scripts/check-pins.js'));
  assert.ok(pkg.files.includes('pinned-hashes.json'));
});

test('make-pinned-hashes emits the complete pin set', () => {
  const { spawnSync } = require('node:child_process');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'grass-pins-'));
  const staging = path.join(dir, 'staging');
  const dist = path.join(dir, 'dist');
  fs.mkdirSync(dist, { recursive: true });
  for (const target of ['linux-x64', 'linux-arm64', 'android-arm64']) {
    fs.mkdirSync(path.join(staging, target), { recursive: true });
    fs.writeFileSync(path.join(staging, target, 'grass'), `grass-${target}`);
    fs.writeFileSync(path.join(staging, target, 'grassc'), `grassc-${target}`);
    fs.writeFileSync(
      path.join(dist, `grass-v${VERSION}-${target}.zip`),
      `zip-${target}`,
    );
  }
  const script = path.join(__dirname, '..', '..', 'scripts', 'make-pinned-hashes.py');
  const out = path.join(dist, 'pinned-hashes.json');
  const run = () =>
    spawnSync(
      'python3',
      [script, '--version', VERSION, '--staging', staging,
       '--dist', dist, '--out', out],
      { encoding: 'utf8' },
    );
  const made = run();
  assert.equal(made.status, 0, made.stderr);
  const document = JSON.parse(fs.readFileSync(out, 'utf8'));
  assert.deepEqual(validatePinnedHashes(document.pins), []);
  assert.equal(
    document.pins[VERSION]['linux-x64'].grass,
    sha256('grass-linux-x64'),
  );
  // Refuses to overwrite, and a missing target refuses.
  assert.notEqual(run().status, 0);
  fs.rmSync(path.join(staging, 'android-arm64', 'grassc'));
  fs.rmSync(out);
  const incomplete = run();
  assert.notEqual(incomplete.status, 0);
  assert.match(incomplete.stderr, /not a regular file/);
});

test('packager refuses any-executable inputs (audit B5)', () => {
  const { spawnSync } = require('node:child_process');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'grass-pack-'));
  const script = path.join(__dirname, '..', '..', 'scripts', 'package-release.py');
  for (const name of ['grass', 'grassc']) {
    fs.writeFileSync(path.join(dir, name), `#!/bin/sh\necho ${name}\n`, { mode: 0o755 });
  }
  const run = (grass, grassc) =>
    spawnSync(
      'python3',
      [script, '--version', VERSION, '--target', 'linux-x64',
       '--grass', grass, '--grassc', grassc, '--out-dir', path.join(dir, 'dist')],
      { encoding: 'utf8' },
    );
  const refused = run(path.join(dir, 'grass'), path.join(dir, 'grassc'));
  assert.notEqual(refused.status, 0);
  assert.match(refused.stderr, /not an ELF/);
  fs.symlinkSync(path.join(dir, 'grass'), path.join(dir, 'link'));
  const linked = run(path.join(dir, 'link'), path.join(dir, 'grassc'));
  assert.notEqual(linked.status, 0);
  assert.match(linked.stderr, /not a regular file/);
});
