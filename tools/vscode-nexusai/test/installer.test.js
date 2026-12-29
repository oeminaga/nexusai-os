'use strict';

const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const ROOT = path.resolve(__dirname, '..', '..', '..');
const INSTALLER = path.join(ROOT, 'tools', 'install_dev_tools.py');
const SKILLS = path.join(ROOT, '.agents', 'skills');
const NAMES = [
  'nexusai-os-dev', 'nexusai-ai', 'nexusai-app', 'nexusai-driver', 'nexusai-fleet',
  'nexusai-medical', 'nexusai-model-dev', 'nexusai-models',
  'nexusai-rattle', 'nexusai-vision-gui', 'nexusai-workflow', 'nxss-sensor',
];

function home(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-install-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  return directory;
}

function run(directory, args, environment = {}) {
  return spawnSync('python3', [INSTALLER, '--skip-requirements', '--home', directory, ...args], {
    cwd: ROOT,
    encoding: 'utf8',
    env: { ...process.env, ...environment },
  });
}

function destinations(directory) {
  return ['.claude', '.agents', '.kimi-code', path.join('.gemini', 'config')]
    .flatMap((host) => NAMES.map((name) => path.join(directory, host, 'skills', name)));
}

test('one command installs and removes every linked skill for all four assistants', (t) => {
  const directory = home(t);
  const first = run(directory, ['--skip-vscode']);
  assert.equal(first.status, 0, first.stderr);
  for (const destination of destinations(directory)) {
    assert.equal(fs.realpathSync(destination), fs.realpathSync(path.join(SKILLS, path.basename(destination))));
    assert.ok(fs.lstatSync(destination).isSymbolicLink());
  }
  const second = run(directory, ['--skip-vscode']);
  assert.equal(second.status, 0, second.stderr);
  assert.match(second.stdout, /\[current\] Claude Code/);
  const removed = run(directory, ['--skip-vscode', '--uninstall']);
  assert.equal(removed.status, 0, removed.stderr);
  for (const destination of destinations(directory)) {
    assert.equal(fs.existsSync(destination), false);
  }
});

test('dry-run makes no filesystem or editor changes', (t) => {
  const directory = home(t);
  const result = run(directory, ['--dry-run']);
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /\[dry-run\]/);
  for (const destination of destinations(directory)) {
    assert.equal(fs.existsSync(destination), false);
  }
  assert.equal(fs.existsSync(path.join(directory, '.vscode')), false);
  assert.equal(fs.existsSync(path.join(directory, '.antigravity-ide')), false);
});

test('copied installations update only copies owned by this installer', (t) => {
  const directory = home(t);
  const first = run(directory, ['--skip-vscode', '--copy']);
  assert.equal(first.status, 0, first.stderr);
  const destination = destinations(directory)[0];
  assert.ok(fs.statSync(destination).isDirectory());
  assert.ok(fs.existsSync(path.join(destination, '.nexusai-dev-source.json')));
  const extra = path.join(destination, 'obsolete.txt');
  fs.writeFileSync(extra, 'old copy');
  const second = run(directory, ['--skip-vscode', '--copy']);
  assert.equal(second.status, 0, second.stderr);
  assert.equal(fs.existsSync(extra), false);
  const removed = run(directory, ['--skip-vscode', '--uninstall']);
  assert.equal(removed.status, 0, removed.stderr);
  assert.equal(fs.existsSync(destination), false);
});

test('an unrelated existing skill is never overwritten', (t) => {
  const directory = home(t);
  const destination = destinations(directory)[1];
  fs.mkdirSync(destination, { recursive: true });
  const preserved = path.join(destination, 'keep.txt');
  fs.writeFileSync(preserved, 'user work');
  const result = run(directory, ['--skip-vscode']);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /unrelated skill/);
  assert.equal(fs.readFileSync(preserved, 'utf8'), 'user work');
  const removed = run(directory, ['--skip-vscode', '--uninstall']);
  assert.equal(removed.status, 0, removed.stderr);
  assert.equal(fs.readFileSync(preserved, 'utf8'), 'user work');
});

for (const [label, variable, other, data] of [
  ['VS Code', 'NEXUSAI_CODE_CMD', 'NEXUSAI_ANTIGRAVITY_CMD', '.vscode'],
  ['Antigravity IDE', 'NEXUSAI_ANTIGRAVITY_CMD', 'NEXUSAI_CODE_CMD', '.antigravity-ide'],
]) test(`${label} installation and removal use its launcher with a real argument array`, (t) => {
  const directory = home(t);
  const launcher = path.join(directory, 'code');
  const log = path.join(directory, 'code-args.txt');
  fs.writeFileSync(launcher, '#!/bin/sh\nprintf "%s\\n" "$@" > "$CODE_LOG"\n');
  fs.chmodSync(launcher, 0o755);
  const extension = path.join(directory, 'fixture.vsix');
  fs.writeFileSync(extension, 'fixture');
  const environment = { [variable]: launcher, [other]: '/usr/bin/true', CODE_LOG: log };
  const installed = run(directory, ['--extension', extension], environment);
  assert.equal(installed.status, 0, installed.stderr);
  const isolated = fs.realpathSync(directory);
  const prefix = [
    '--extensions-dir', path.join(isolated, data, 'extensions'),
    '--user-data-dir', path.join(isolated, data, 'user'),
  ];
  assert.deepEqual(fs.readFileSync(log, 'utf8').trim().split('\n'), [
    ...prefix, '--install-extension', fs.realpathSync(extension), '--force',
  ]);
  const removed = run(directory, ['--uninstall', '--extension', extension], environment);
  assert.equal(removed.status, 0, removed.stderr);
  assert.deepEqual(fs.readFileSync(log, 'utf8').trim().split('\n'), [
    ...prefix, '--uninstall-extension', 'nexusai.nexusai-os-dev',
  ]);
});

test('a failing VS Code launcher is reported and does not stop the Antigravity IDE', (t) => {
  const directory = home(t);
  const launcher = path.join(directory, 'antigravity-ide');
  const log = path.join(directory, 'args.txt');
  fs.writeFileSync(launcher, '#!/bin/sh\nprintf "%s\\n" "$@" > "$CODE_LOG"\n');
  fs.chmodSync(launcher, 0o755);
  const extension = path.join(directory, 'fixture.vsix');
  fs.writeFileSync(extension, 'fixture');
  const result = run(directory, ['--extension', extension], {
    NEXUSAI_CODE_CMD: '/usr/bin/false', NEXUSAI_ANTIGRAVITY_CMD: launcher, CODE_LOG: log,
  });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /error: VS Code:/);
  assert.match(fs.readFileSync(log, 'utf8'), /--install-extension/);
});
