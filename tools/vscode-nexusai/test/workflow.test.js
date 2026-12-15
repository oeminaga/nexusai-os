'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const { isPackageFile, isWorkflowFile, refusal } = require('../src/workflow');

test('workflow files are recognised by their double extension', () => {
  assert.ok(isWorkflowFile('/x/ward-check.workflow.json'));
  assert.ok(isWorkflowFile('/x/ward-check.workflow.yaml'));
  assert.ok(isWorkflowFile('/x/ward-check.workflow.yml'));
  assert.ok(!isWorkflowFile('/x/package.json'));
  assert.ok(!isWorkflowFile('/x/workflow.json'));
});

test('a refusal line of nxdev becomes a code and a message', () => {
  assert.deepEqual(refusal('noise\nnxdev: WF09 duplicate step id: a\n'), {
    code: 'WF09',
    message: 'duplicate step id: a',
  });
  assert.equal(refusal('nxdev: could not connect\n'), null);
  assert.equal(refusal(''), null);
});

test('package manifests are recognised and their refusals read', () => {
  assert.ok(isPackageFile('/x/ward-kit.nxpackage.json'));
  assert.ok(isPackageFile('/x/ward-kit.nxpackage.yml'));
  assert.ok(!isPackageFile('/x/.nxpackage.json'));
  assert.ok(!isPackageFile('/x/ward-kit.workflow.json'));
  assert.deepEqual(refusal('nxdev: PK03 format must be "nxpackage/1"\n'),
    { code: 'PK03', message: 'format must be "nxpackage/1"' });
});
