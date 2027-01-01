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
} = require('../lib/run');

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

test('targets and asset names are the release contract', () => {
  assert.equal(VERSION, '1.3.1');
  assert.equal(targetFor('linux', 'x64'), 'linux-x64');
  assert.equal(targetFor('linux', 'arm64'), 'linux-arm64');
  assert.equal(targetFor('android', 'arm64'), 'android-arm64');
  assert.equal(assetName('1.3.1', 'android-arm64'), 'grass-v1.3.1-android-arm64.zip');
  assert.throws(() => targetFor('darwin', 'arm64'), /unsupported platform/);
  assert.throws(() => targetFor('android', 'x64'), /unsupported platform/);
});

test('checksum parsing is exact', () => {
  const sha = 'a'.repeat(64);
  assert.equal(parseChecksums(`${sha}  grass-v1.3.1-linux-x64.zip\n`, 'grass-v1.3.1-linux-x64.zip'), sha);
  assert.throws(() => parseChecksums(`${sha}  other.zip\n`, 'grass-v1.3.1-linux-x64.zip'), /no entry/);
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
      return Buffer.from(`${sha}  grass-v1.3.1-linux-x64.zip\n`);
    }
    assert.ok(url.endsWith('/grass-v1.3.1-linux-x64.zip'));
    return archive;
  };

  const pinnedHashes = { [VERSION]: { 'linux-x64': sha } };
  const first = await ensureInstalled({
    cacheDir,
    target: 'linux-x64',
    pinnedHashes,
    baseUrl: 'https://example.invalid/releases/v1.3.1',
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
  await assert.rejects(
    ensureInstalled({
      cacheDir,
      target: 'linux-x64',
      pinnedHashes: { [VERSION]: { 'linux-x64': 'f'.repeat(64) } },
      baseUrl: 'https://example.invalid/releases/v1.3.1',
      downloadBuffer: async (url) =>
        url.endsWith('/SHA256SUMS')
          ? Buffer.from(`${'0'.repeat(64)}  grass-v1.3.1-linux-x64.zip\n`)
          : archive,
    }),
    /checksum mismatch/,
  );
});

test('planted or symlinked cache entries are reinstalled, never run', async () => {
  const archive = pairZip();
  const sha = crypto.createHash('sha256').update(archive).digest('hex');
  const pinnedHashes = { [VERSION]: { 'linux-x64': sha } };
  const downloadBuffer = async (url) =>
    url.endsWith('/SHA256SUMS')
      ? Buffer.from(`${sha}  ${assetName(VERSION, 'linux-x64')}\n`)
      : archive;

  for (const plant of ['planted', 'symlink', 'swapped']) {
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
      fs.writeFileSync(path.join(dir, 'grassc'), body, { mode: 0o755 });
      const hash = crypto.createHash('sha256').update(body).digest('hex');
      // Self-consistent marker, but not bound to the pin
      // (planted), or bound to the pin with binary hashes
      // that no longer match the files (swapped).
      fs.writeFileSync(
        path.join(dir, '.grass-release.json'),
        JSON.stringify({
          version: VERSION,
          target: 'linux-x64',
          asset: assetName(VERSION, 'linux-x64'),
          archiveSha256: plant === 'planted' ? 'a'.repeat(64) : sha,
          grassSha256: plant === 'planted' ? hash : 'b'.repeat(64),
          grasscSha256: plant === 'planted' ? hash : 'b'.repeat(64),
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
    /no pinned archive hash/,
  );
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
