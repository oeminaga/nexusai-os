'use strict';

const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const CLI = path.join(__dirname, '..', 'src', 'cli.js');

function fixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-cli-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.mkdirSync(path.join(root, 'examples', 'nxdrivers'), { recursive: true });
  fs.mkdirSync(path.join(root, 'tools'));
  fs.writeFileSync(path.join(root, 'Makefile'), 'build:\n');
  fs.writeFileSync(path.join(root, 'Cargo.toml'), '[package]\n');
  fs.writeFileSync(path.join(root, 'tools', 'nxdev.py'), '# fixture\n');
  return root;
}

function run(args) {
  return spawnSync(process.execPath, [CLI, ...args], { encoding: 'utf8' });
}

test('CLI help documents non-deploying local workflows', () => {
  const result = run(['--help']);
  assert.equal(result.status, 0);
  for (const command of ['doctor', 'build-kernel', 'test-drivers', 'new-driver', 'build-driver', 'sign-driver']) {
    assert.ok(result.stdout.includes(command));
  }
  assert.match(result.stdout, /never uploads/);
});

test('CLI generates both driver kinds through the shared implementation', (t) => {
  const root = fixture(t);
  const el0 = run([
    'new-driver', '--root', root, '--name', 'cli-probe', '--kind', 'el0-i2c',
    '--bus', 'virtual0', '--address', '0x48', '--script-id', '40',
  ]);
  assert.equal(el0.status, 0, el0.stderr);
  assert.match(el0.stdout, /Nothing was deployed/);
  assert.ok(fs.existsSync(path.join(root, 'examples', 'nxdrivers', 'cli_probe', 'driver.c')));

  const native = run([
    'new-driver', '--root', root, '--name', 'cli-native', '--kind', 'native-el1',
    '--bus', 'gic', '--address', '27', '--script-id', '45', '--irq',
  ]);
  assert.equal(native.status, 0, native.stderr);
  assert.match(
    fs.readFileSync(path.join(root, 'examples', 'nxdrivers', 'cli_native', 'driver.c'), 'utf8'),
    /irq_enable\(DRIVER_IRQ/,
  );

  const rust = run([
    'new-driver', '--root', root, '--name', 'cli-rust', '--kind', 'el0-i2c',
    '--bus', 'virtual0', '--address', '0x48', '--script-id', '41', '--lang', 'rust',
  ]);
  assert.equal(rust.status, 0, rust.stderr);
  assert.match(rust.stdout, /edit driver\.rs/);
  assert.ok(fs.existsSync(path.join(root, 'examples', 'nxdrivers', 'cli_rust', 'driver.rs')));
  const metadata = JSON.parse(fs.readFileSync(
    path.join(root, 'examples', 'nxdrivers', 'cli_rust', 'nexusai-driver.json'),
    'utf8',
  ));
  assert.equal(metadata.language, 'rust');
});

test('CLI refuses unsafe or incomplete driver requests', (t) => {
  const root = fixture(t);
  const traversal = run([
    'new-driver', '--root', root, '--name', '../escape', '--kind', 'el0-i2c',
    '--bus', 'virtual0', '--address', '0x48', '--script-id', '40',
  ]);
  assert.notEqual(traversal.status, 0);
  const noLifecycle = run([
    'new-driver', '--root', root, '--name', 'native-none', '--kind', 'native-el1',
    '--bus', 'gic', '--address', '27', '--script-id', '45',
  ]);
  assert.notEqual(noLifecycle.status, 0);
  assert.match(noLifecycle.stderr, /resident polling, IRQ handling, or both/);
  const missingBuild = run(['build-driver', '--root', root, '--name', 'missing']);
  assert.notEqual(missingBuild.status, 0);
  assert.match(missingBuild.stderr, /No NexusAI driver/);
});

const REPOSITORY = path.resolve(__dirname, '..', '..', '..');

test('CLI help documents the workflow commands', () => {
  const result = run(['--help']);
  assert.equal(result.status, 0);
  for (const command of ['new-workflow', 'check-workflow', 'push-workflow', 'run-workflow']) {
    assert.ok(result.stdout.includes(command), command);
  }
  assert.match(result.stdout, /unverified/);
});

test('new-workflow writes a file that check-workflow accepts', (t) => {
  const out = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-wf-'));
  t.after(() => fs.rmSync(out, { recursive: true, force: true }));
  const created = run(['new-workflow', '--root', REPOSITORY, '--name', 'cli-demo', '--out', out]);
  assert.equal(created.status, 0, created.stderr);
  const file = path.join(out, 'cli-demo.workflow.json');
  assert.equal(JSON.parse(fs.readFileSync(file, 'utf8')).format, 'nxworkflow/1');
  assert.match(created.stdout, /Nothing was deployed/);
  const checked = run(['check-workflow', '--root', REPOSITORY, '--file', file]);
  assert.equal(checked.status, 0, checked.stderr);
  assert.match(checked.stdout, /workflow cli-demo ok/);
  const again = run(['new-workflow', '--root', REPOSITORY, '--name', 'cli-demo', '--out', out]);
  assert.notEqual(again.status, 0);
});

test('check-workflow reports the refusal code of a bad file', (t) => {
  const out = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-wf-'));
  t.after(() => fs.rmSync(out, { recursive: true, force: true }));
  const file = path.join(out, 'twice.workflow.json');
  fs.writeFileSync(file, JSON.stringify({
    format: 'nxworkflow/1', name: 'twice', version: '1.0.0', publisher: 'acme',
    description: 'Two steps share one id',
    steps: [{ id: 'a', cmd: 'status' }, { id: 'a', cmd: 'storage_status' }],
  }));
  const checked = run(['check-workflow', '--root', REPOSITORY, '--file', file]);
  assert.notEqual(checked.status, 0);
  assert.match(checked.stderr, /WF09/);
});

test('workflow commands refuse a missing file or name before starting Python', () => {
  assert.match(run(['check-workflow', '--root', REPOSITORY]).stderr, /--file/);
  assert.match(run(['push-workflow', '--root', REPOSITORY]).stderr, /--file/);
  assert.match(run(['run-workflow', '--root', REPOSITORY]).stderr, /--name/);
  assert.match(run(['build-kernel', '--root', REPOSITORY, 'extra']).stderr, /Unexpected positional/);
});

test('CLI help documents the package commands', () => {
  const result = run(['--help']);
  for (const command of ['new-package', 'check-package', 'sign-package', 'push-package']) {
    assert.ok(result.stdout.includes(command), command);
  }
  assert.match(result.stdout, /never asks for or sends a sign-in/);
});

test('new-package writes a manifest that check-package accepts', (t) => {
  const out = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-pk-'));
  t.after(() => fs.rmSync(out, { recursive: true, force: true }));
  const created = run(['new-package', '--root', REPOSITORY, '--name', 'cli-kit', '--out', out]);
  assert.equal(created.status, 0, created.stderr);
  const file = path.join(out, 'cli-kit.nxpackage.json');
  assert.equal(JSON.parse(fs.readFileSync(file, 'utf8')).format, 'nxpackage/1');
  const checked = run(['check-package', '--root', REPOSITORY, '--file', file]);
  assert.equal(checked.status, 0, checked.stderr);
  assert.match(checked.stdout, /package cli-kit ok/);
});

test('check-package reports the refusal code of a bad manifest', (t) => {
  const out = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-pk-'));
  t.after(() => fs.rmSync(out, { recursive: true, force: true }));
  const file = path.join(out, 'old.nxpackage.json');
  fs.writeFileSync(file, JSON.stringify({
    format: 'nxpackage/2', name: 'old', version: '1.0.0', publisher: 'acme',
  }));
  const checked = run(['check-package', '--root', REPOSITORY, '--file', file]);
  assert.notEqual(checked.status, 0);
  assert.match(checked.stderr, /PK03/);
});

test('package commands refuse a missing file or key before starting Python', (t) => {
  assert.match(run(['check-package', '--root', REPOSITORY]).stderr, /--file/);
  assert.match(run(['push-package', '--root', REPOSITORY]).stderr, /--file/);
  const out = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-pk-'));
  t.after(() => fs.rmSync(out, { recursive: true, force: true }));
  run(['new-package', '--root', REPOSITORY, '--name', 'cli-kit', '--out', out]);
  const file = path.join(out, 'cli-kit.nxpackage.json');
  assert.match(run(['sign-package', '--root', REPOSITORY, '--file', file]).stderr, /--key/);
  assert.match(
    run(['sign-package', '--root', REPOSITORY, '--file', file, '--key', path.join(out, 'none.pem')]).stderr,
    /Signing key is not a regular file/,
  );
});
