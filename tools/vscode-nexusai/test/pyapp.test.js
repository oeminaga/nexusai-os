'use strict';

const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const { pythonExecutable } = require('../src/config');
const {
  currentManifest, discoverPyApps, profileProblem, pushArguments, pyApp, signArguments, writeProfile,
} = require('../src/pyapp');

const REPOSITORY = path.resolve(__dirname, '..', '..', '..');
const CLI = path.join(__dirname, '..', 'src', 'cli.js');
const PYTHON = pythonExecutable(REPOSITORY, '');

// A repository root with one app and the real host tools.
function fixture(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-py-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.symlinkSync(path.join(REPOSITORY, 'tools'), path.join(root, 'tools'));
  fs.writeFileSync(path.join(root, 'Makefile'), 'build:\n');
  fs.writeFileSync(path.join(root, 'Cargo.toml'), '[package]\n');
  fs.mkdirSync(path.join(root, 'examples', 'nxtools', 'demo'), { recursive: true });
  fs.writeFileSync(path.join(root, 'examples', 'nxtools', 'demo', 'main.py'), 'print(1)\n');
  return root;
}

function run(root, ...args) {
  return spawnSync(process.execPath, [CLI, ...args, '--root', root], {
    encoding: 'utf8', env: { ...process.env, PYTHONDONTWRITEBYTECODE: '1' },
  });
}

test('apps are found in examples/nxtools and names stay inside it', () => {
  assert.ok(discoverPyApps(REPOSITORY).includes('ward-round'));
  assert.deepEqual(discoverPyApps(path.join(os.tmpdir(), 'no-such-root')), []);
  for (const name of ['../x', 'Demo', '', 'a'.repeat(25)]) {
    assert.throws(() => pyApp(REPOSITORY, name), /must match/);
  }
  assert.throws(() => pyApp(REPOSITORY, 'no-such-app'), /No app project/);
});

test('the first app.profile passes the device rules, a mistake is named, a file is never replaced', (t) => {
  const root = fixture(t);
  const app = pyApp(root, 'demo');
  assert.equal(profileProblem(root, app.path, PYTHON), null);
  const made = run(root, 'new-app-profile', '--name', 'demo');
  assert.equal(made.status, 0, made.stderr);
  assert.equal(profileProblem(root, app.path, PYTHON), null);
  assert.throws(() => writeProfile(app), /already exists/);
  fs.appendFileSync(app.profile, 'restart always\n');
  assert.match(profileProblem(root, app.path, PYTHON), /app\.profile: line \d+/);
});

test('sign arguments carry key paths and refuse bad ids, versions and rights', () => {
  const app = pyApp(REPOSITORY, 'ward-round');
  const good = { key: '/k/ed.pem', mldsaKey: '/k/pq.pem', scriptId: '40', version: '2', caps: 'fs-read,records-ask' };
  assert.deepEqual(signArguments(REPOSITORY, app, good), [
    path.join(REPOSITORY, 'tools', 'py_app.py'), 'sign', app.path, '--key', '/k/ed.pem', '--pq-key', '/k/pq.pem',
    '--script-id', '40', '--version', '2', '--caps', 'fs-read,records-ask',
    '--out', path.join(REPOSITORY, 'target', 'nxapps', 'ward-round.py.nsmf'),
  ]);
  for (const bad of [{ scriptId: '31' }, { scriptId: '64' }, { version: '0' }, { version: '1.5' }, { caps: '' }, { caps: '--out x' }]) {
    assert.throws(() => signArguments(REPOSITORY, app, { ...good, ...bad }), /must be|comma-separated/);
  }
});

test('a manifest made for other code is refused before anything is pushed', (t) => {
  const root = fixture(t);
  const app = pyApp(root, 'demo');
  assert.equal(currentManifest(root, app, PYTHON), null);
  assert.deepEqual(pushArguments(app, null), ['app', 'push-py', 'demo', app.path]);
  const digest = spawnSync(PYTHON, [path.join(root, 'tools', 'py_app.py'), 'digest', app.path], { encoding: 'utf8' });
  assert.equal(digest.status, 0, digest.stderr);
  fs.mkdirSync(path.dirname(app.manifest), { recursive: true });
  // Header of an NSMF blob: 20 bytes, then the digest, then the signature.
  fs.writeFileSync(app.manifest, Buffer.concat([
    Buffer.from('NSMF'), Buffer.alloc(16), Buffer.from(digest.stdout.trim(), 'hex'), crypto.randomBytes(64),
  ]));
  assert.equal(currentManifest(root, app, PYTHON), app.manifest);
  assert.deepEqual(pushArguments(app, app.manifest).slice(-2), ['--manifest', app.manifest]);
  fs.appendFileSync(path.join(app.path, 'main.py'), 'print(2)\n');
  assert.throws(() => currentManifest(root, app, PYTHON), /changed after it was signed/);
  const pushed = run(root, 'push-app', '--name', 'demo');
  assert.notEqual(pushed.status, 0);
  assert.match(pushed.stderr, /Sign it again with a higher version/);
});

test('sign-app makes a manifest for the current code with real keys', (t) => {
  const openssl = spawnSync('openssl', ['list', '-signature-algorithms'], { encoding: 'utf8' });
  if (!/ML-DSA-65/i.test(openssl.stdout || '')) {
    t.skip('needs OpenSSL >= 3.5');
    return;
  }
  const root = fixture(t);
  const ed = path.join(root, 'ed.pem');
  const pq = path.join(root, 'pq.pem');
  for (const args of [
    ['sign_sandbox_manifest.py', 'keygen', '--priv-out', ed, '--pub-out', path.join(root, 'ed.pub')],
    ['sign_ota_manifest.py', 'keygen', '--algorithm', 'ml-dsa-65', '--out', pq],
  ]) {
    const made = spawnSync(PYTHON, [path.join(root, 'tools', args[0]), ...args.slice(1)], { encoding: 'utf8' });
    assert.equal(made.status, 0, made.stderr);
  }
  const signed = run(root, 'sign-app', '--name', 'demo', '--key', ed, '--mldsa-key', pq,
    '--script-id', '40', '--version', '1', '--caps', 'fs-read,audit-write');
  assert.equal(signed.status, 0, signed.stderr);
  assert.match(signed.stdout, /No device upload was attempted/);
  const app = pyApp(root, 'demo');
  assert.equal(currentManifest(root, app, PYTHON), app.manifest);
});

test('the CLI documents the commands and refuses a missing name or key', (t) => {
  const root = fixture(t);
  const help = run(root, '--help').stdout;
  for (const command of ['new-app-profile', 'sign-app', 'push-app']) {
    assert.ok(help.includes(command), command);
    assert.match(run(root, command).stderr, /--name/);
  }
  assert.match(run(root, 'sign-app', '--name', 'demo').stderr, /--key/);
});
