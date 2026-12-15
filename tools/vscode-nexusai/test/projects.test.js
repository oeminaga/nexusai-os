'use strict';

const assert = require('node:assert/strict');
const path = require('node:path');
const test = require('node:test');
const { discoverDrivers, makeArguments, makeDefaults } = require('../src/projects');

const ROOT = path.resolve(__dirname, '..', '..', '..');

test('project discovery reads the repository EL0 and native examples', () => {
  const projects = discoverDrivers(ROOT);
  const el0 = projects.find((project) => project.name === 'virtual-probe');
  const native = projects.find((project) => project.name === 'native-irq');
  assert.ok(el0);
  assert.ok(native);
  assert.equal(el0.kind, 'el0-i2c');
  assert.equal(el0.bus, 'virtual0');
  assert.equal(el0.address, 0x48);
  assert.equal(el0.scriptId, 40);
  assert.equal(native.kind, 'native-el1');
  assert.equal(native.bus, 'gic');
  assert.equal(native.address, 27);
  assert.equal(native.resident, true);
  assert.equal(native.irq, true);
});

test('makeArguments passes explicit metadata and isolated artifact paths', () => {
  const project = discoverDrivers(ROOT).find((candidate) => candidate.name === 'virtual-probe');
  const args = makeArguments(project, '/tmp/operator key.pem');
  assert.deepEqual(args.slice(0, 2), ['-C', project.path]);
  assert.ok(args.includes('NAME=virtual-probe'));
  assert.ok(args.includes('SCRIPT_ID=40'));
  assert.ok(args.includes('BUS=virtual0'));
  assert.ok(args.includes('ADDRESS=0x48'));
  assert.ok(args.includes('VERSION=1'));
  assert.ok(args.includes(`BUILD_DIR=${project.buildDirectory}`));
  assert.ok(args.includes('KEY=/tmp/operator key.pem'));
  assert.equal(project.packagePath, path.join(project.buildDirectory, 'virtual-probe.nxdrv'));
  assert.equal(project.manifestPath, path.join(project.buildDirectory, 'virtual-probe.nsmf'));
});

test('Makefile default parsing accepts the repository assignment form', () => {
  assert.deepEqual(makeDefaults('NAME ?= demo\nSCRIPT_ID ?= 40\n# X ?= no\n'), {
    NAME: 'demo',
    SCRIPT_ID: '40',
  });
});
