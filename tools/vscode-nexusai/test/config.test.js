'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const {
  deviceTarget,
  expandHome,
  hostTarget,
  nxdevArguments,
  pythonExecutable,
  workspaceRoot,
} = require('../src/config');

function repository(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-config-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.mkdirSync(path.join(root, 'tools'));
  fs.writeFileSync(path.join(root, 'Makefile'), 'build:\n');
  fs.writeFileSync(path.join(root, 'Cargo.toml'), '[package]\n');
  fs.writeFileSync(path.join(root, 'tools', 'nxdev.py'), '# test\n');
  return root;
}

test('workspaceRoot finds a NexusAI repository among workspace folders', (t) => {
  const root = repository(t);
  assert.equal(workspaceRoot([{ uri: { fsPath: '/not/nexusai' } }, { uri: { fsPath: root } }]), root);
  assert.throws(() => workspaceRoot([{ uri: { fsPath: '/not/nexusai' } }]), /repository root/);
});

test('Python selection prefers an explicit path and then the repository venv', (t) => {
  const root = repository(t);
  assert.equal(pythonExecutable(root, ''), 'python3');
  fs.mkdirSync(path.join(root, '.venv', 'bin'), { recursive: true });
  fs.writeFileSync(path.join(root, '.venv', 'bin', 'python3'), '');
  assert.equal(pythonExecutable(root, ''), path.join(root, '.venv', 'bin', 'python3'));
  fs.mkdirSync(path.join(root, '.venv', 'Scripts'), { recursive: true });
  fs.writeFileSync(path.join(root, '.venv', 'Scripts', 'python.exe'), '');
  assert.equal(pythonExecutable(root, ''), path.join(root, '.venv', 'Scripts', 'python.exe'));
  assert.equal(pythonExecutable(root, '~/custom-python'), path.join(os.homedir(), 'custom-python'));
  assert.equal(expandHome('~'), os.homedir());
});

test('nxdevArguments keeps global options before the subcommand', () => {
  const target = deviceTarget({
    host: '127.0.0.1',
    port: 2222,
    user: 'admin',
    identity: '/tmp/id',
    knownHosts: '/tmp/hosts',
    connectTimeout: 10,
    insecure: false,
  });
  const args = nxdevArguments(target, ['driver', 'list']);
  assert.deepEqual(args, [
    '--host', '127.0.0.1', '--port', '2222', '--user', 'admin', '--connect-timeout', '10',
    '--identity', '/tmp/id', '--known-hosts', '/tmp/hosts', 'driver', 'list',
  ]);
  assert.equal(args.includes('--insecure'), false);
  assert.equal(nxdevArguments({ ...target, insecure: true }, ['status']).includes('--insecure'), true);
});

test('deviceTarget rejects malformed connection settings', () => {
  const valid = { host: 'board.local', port: 22, user: 'admin', connectTimeout: 60 };
  assert.equal(deviceTarget(valid).port, 22);
  for (const override of [
    { host: 'bad host' },
    { host: '-oProxyCommand=bad' },
    { user: '-bad' },
    { port: 0 },
    { port: 65536 },
    { port: 22.5 },
    { connectTimeout: 0 },
    { connectTimeout: 3601 },
  ]) {
    assert.throws(() => deviceTarget({ ...valid, ...override }));
  }
});

test('hostTarget parses rustc verbose version output', () => {
  assert.equal(hostTarget('rustc 1.95.0\nhost: aarch64-apple-darwin\nrelease: 1.95.0\n'), 'aarch64-apple-darwin');
  assert.throws(() => hostTarget('rustc without a host'), /Could not detect/);
});
