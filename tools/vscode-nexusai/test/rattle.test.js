'use strict';

const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const { discoverRattle, rattleArguments, rattleProject } = require('../src/rattle');

const REPOSITORY = path.resolve(__dirname, '..', '..', '..');
const CLI = path.join(__dirname, '..', 'src', 'cli.js');

function run(args) {
  return spawnSync(process.execPath, [CLI, ...args, '--root', REPOSITORY], { encoding: 'utf8' });
}

test('discovers the example apps and nothing in a folder without them', (t) => {
  const names = discoverRattle(REPOSITORY);
  assert.ok(names.includes('peak') && names.includes('tally'));
  const empty = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-rt-'));
  t.after(() => fs.rmSync(empty, { recursive: true, force: true }));
  assert.deepEqual(discoverRattle(empty), []);
});

test('names stay inside examples/rattleapps', () => {
  for (const name of ['../peak', 'Peak', 'a.b', '', 'a'.repeat(25)]) {
    assert.throws(() => rattleProject(REPOSITORY, name), /must match/);
  }
  assert.throws(() => rattleProject(REPOSITORY, 'no-such-app'), /No Rattle app named/);
});

test('command lines go through tools/rattle_app.py', () => {
  const project = rattleProject(REPOSITORY, 'peak');
  const tool = path.join(REPOSITORY, 'tools', 'rattle_app.py');
  assert.deepEqual(rattleArguments(REPOSITORY, 'prove', project), [tool, 'prove', project.path]);
  assert.deepEqual(rattleArguments(REPOSITORY, 'build', project),
    [tool, 'build', project.path, '--out', path.join(REPOSITORY, 'target', 'nxapps', 'peak.wasm')]);
});

test('the CLI documents the Rattle commands and refuses bad names before starting Python', () => {
  const help = run(['--help']).stdout;
  for (const command of ['new-rattle-app', 'prove-rattle-app', 'build-rattle-app']) {
    assert.ok(help.includes(command), command);
    assert.match(run([command]).stderr, /--name/);
    assert.match(run([command, '--name', '../x']).stderr, /must match/);
  }
  assert.match(help, /not of the WebAssembly module/);
  assert.match(run(['prove-rattle-app', '--name', 'no-such-app']).stderr, /No Rattle app named/);
  const taken = run(['new-rattle-app', '--name', 'peak']);
  assert.notEqual(taken.status, 0);
});
