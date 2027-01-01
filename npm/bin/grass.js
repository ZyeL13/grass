#!/usr/bin/env node
'use strict';

const { main } = require('../lib/run');

main().then(
  (code) => {
    process.exitCode = code;
  },
  (error) => {
    console.error(`grass: ${error.message}`);
    process.exitCode = 1;
  },
);
