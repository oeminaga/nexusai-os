'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const ROOT = path.join(__dirname, '..');
const manifest = JSON.parse(fs.readFileSync(path.join(ROOT, 'package.json'), 'utf8'));

test('every contributed command has a registered implementation', () => {
  const source = fs.readFileSync(path.join(ROOT, 'src', 'extension.js'), 'utf8');
  const ids = manifest.contributes.commands.map((command) => command.command);
  assert.equal(new Set(ids).size, ids.length);
  for (const id of ids) {
    assert.ok(source.includes(`'${id}'`), `missing command handler: ${id}`);
  }
});

test('packaged entry point, view icon, and templates exist', () => {
  assert.ok(fs.existsSync(path.join(ROOT, manifest.main)));
  const icon = manifest.contributes.viewsContainers.activitybar[0].icon;
  assert.ok(fs.existsSync(path.join(ROOT, icon)));
  for (const kind of ['el0-i2c', 'native-el1']) {
    for (const file of ['Makefile', 'driver.c', 'link.ld']) {
      assert.ok(fs.existsSync(path.join(ROOT, 'templates', kind, file)));
    }
  }
  for (const kind of ['el0-i2c-rust', 'native-el1-rust']) {
    for (const file of ['Makefile', 'driver.rs', 'link.ld']) {
      assert.ok(fs.existsSync(path.join(ROOT, 'templates', kind, file)));
    }
  }
  assert.ok(fs.existsSync(path.join(ROOT, 'templates', 'el0-i2c-rust', 'start.S')));
});

test('secure device defaults are packaged', () => {
  const properties = manifest.contributes.configuration.properties;
  assert.equal(properties['nexusai.device.insecure'].default, false);
  assert.equal(properties['nexusai.device.host'].default, '127.0.0.1');
  assert.equal(properties['nexusai.device.port'].default, 2222);
  assert.equal(properties['nexusai.driver.signingKey'].default, '');
});

test('workflow commands, schema validation and assistant templates are packaged', () => {
  const ids = manifest.contributes.commands.map((command) => command.command);
  for (const id of ['nexusai.workflow.new', 'nexusai.workflow.check', 'nexusai.workflow.deploy', 'nexusai.workflow.run']) {
    assert.ok(ids.includes(id), id);
  }
  const json = manifest.contributes.jsonValidation;
  const yaml = manifest.contributes.yamlValidation;
  assert.deepEqual(json, [
    { fileMatch: '*.workflow.json', url: './schemas/workflow.schema.json' },
    { fileMatch: '*.nxpackage.json', url: './schemas/package.schema.json' },
  ]);
  assert.deepEqual(yaml, [
    { fileMatch: ['*.workflow.yaml', '*.workflow.yml'], url: './schemas/workflow.schema.json' },
    { fileMatch: ['*.nxpackage.yaml', '*.nxpackage.yml'], url: './schemas/package.schema.json' },
  ]);
  const schema = JSON.parse(fs.readFileSync(path.join(ROOT, 'schemas', 'workflow.schema.json'), 'utf8'));
  assert.equal(schema.properties.format.const, 'nxworkflow/1');
  assert.equal(schema.additionalProperties, false);
  for (const file of ['AGENTS.md', 'CLAUDE.md']) {
    const text = fs.readFileSync(path.join(ROOT, 'templates', 'workflow', file), 'utf8');
    assert.match(text, /nxdev\.py workflow check|AGENTS\.md/);
  }
});
