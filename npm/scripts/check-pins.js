'use strict';

// Publish gate (audit A-M2-R): `npm publish` must never
// ship a wrapper whose pinned hashes are empty or
// incomplete — such a package refuses every download at
// runtime, so publishing it is shipping a broken
// release. Wired as `prepublishOnly` in package.json;
// it does not run on install, pack, or in the test
// suite, because before the tag workflow runs an empty
// pin set is the honest repository state. Maintainer
// order: tag, wait for the GitHub release, copy its
// pinned-hashes.json over npm/pinned-hashes.json,
// commit, then `npm publish` from npm/.

const { VERSION, validatePinnedHashes } = require('../lib/run');
const pinnedHashes = require('../pinned-hashes.json');

function checkPins(pins = pinnedHashes.pins, version = VERSION) {
  return validatePinnedHashes(pins, version);
}

if (require.main === module) {
  const problems = checkPins();
  if (problems.length > 0) {
    for (const problem of problems) console.error(`check-pins: ${problem}`);
    console.error(
      'check-pins: refusing to publish grass-lang with incomplete pins',
    );
    process.exit(1);
  }
  console.log(`check-pins: pins complete for grass-lang ${VERSION}`);
}

module.exports = { checkPins };
