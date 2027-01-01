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
  assert.equal(VERSION, '1.0.0');
  assert.equal(targetFor('linux', 'x64'), 'linux-x64');
  assert.equal(targetFor('linux', 'arm64'), 'linux-arm64');
  assert.equal(targetFor('android', 'arm64'), 'android-arm64');
  assert.equal(assetName('1.0.0', 'android-arm64'), 'grass-v1.0.0-android-arm64.zip');
  assert.throws(() => targetFor('darwin', 'arm64'), /unsupported platform/);
  assert.throws(() => targetFor('android', 'x64'), /unsupported platform/);
});

test('checksum parsing is exact', () => {
  const sha = 'a'.repeat(64);
  assert.equal(parseChecksums(`${sha}  grass-v1.0.0-linux-x64.zip\n`, 'grass-v1.0.0-linux-x64.zip'), sha);
  assert.throws(() => parseChecksums(`${sha}  other.zip\n`, 'grass-v1.0.0-linux-x64.zip'), /no entry/);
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
      return Buffer.from(`${sha}  grass-v1.0.0-linux-x64.zip\n`);
    }
    assert.ok(url.endsWith('/grass-v1.0.0-linux-x64.zip'));
    return archive;
  };

  const first = await ensureInstalled({
    cacheDir,
    target: 'linux-x64',
    baseUrl: 'https://example.invalid/releases/v1.0.0',
    downloadBuffer,
  });
  assert.equal(first.cached, false);
  assert.equal(first.sha256, sha);
  assert.equal(downloads, 2);

  const second = await ensureInstalled({
    cacheDir,
    target: 'linux-x64',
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
      baseUrl: 'https://example.invalid/releases/v1.0.0',
      downloadBuffer: async (url) =>
        url.endsWith('/SHA256SUMS')
          ? Buffer.from(`${'0'.repeat(64)}  grass-v1.0.0-linux-x64.zip\n`)
          : archive,
    }),
    /checksum mismatch/,
  );
});
