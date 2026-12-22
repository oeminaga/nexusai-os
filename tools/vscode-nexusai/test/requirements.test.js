'use strict';

const assert = require('node:assert/strict');
const { execFileSync, spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const ROOT = path.resolve(__dirname, '..', '..', '..');
const CHECKER = path.join(ROOT, 'tools', 'check_dev_requirements.py');
const INSTALLER = path.join(ROOT, 'tools', 'install_dev_tools.py');
const PYTHON = execFileSync('python3', ['-c', 'import sys; print(sys.executable)'], {
  encoding: 'utf8',
}).trim();

function temporaryHome(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-requirements-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  return directory;
}

test('requirements checker reports every required toolchain group as structured data', () => {
  const result = spawnSync(PYTHON, [CHECKER, '--json'], {
    cwd: ROOT,
    encoding: 'utf8',
  });
  assert.ok([0, 1].includes(result.status), result.stderr);
  const checks = JSON.parse(result.stdout);
  const names = new Set(checks.map((check) => check.name));
  for (const name of [
    'Python 3.10+', 'Node.js 18+', 'Rust 1.95.0', 'Rust components', 'Rust targets',
    'Python cryptography', 'Pinned MicroPython tree', 'qemu-system-aarch64',
    'clang', 'rust-lld', 'ssh', 'sftp',
  ]) {
    assert.ok(names.has(name), `missing requirement check: ${name}`);
  }
  for (const check of checks) {
    assert.equal(typeof check.ok, 'boolean');
    assert.equal(typeof check.required, 'boolean');
    assert.equal(typeof check.detail, 'string');
  }
});

test('an empty PATH produces actionable required failures', () => {
  const result = spawnSync(PYTHON, [CHECKER, '--json'], {
    cwd: ROOT,
    encoding: 'utf8',
    env: { ...process.env, PATH: '', NEXUSAI_CODE_CMD: '' },
  });
  assert.equal(result.status, 1);
  const checks = JSON.parse(result.stdout);
  for (const name of ['make', 'cargo', 'Node.js 18+', 'Rust 1.95.0']) {
    const check = checks.find((candidate) => candidate.name === name);
    assert.ok(check);
    assert.equal(check.required, true);
    assert.equal(check.ok, false);
    assert.ok(check.remedy.length > 0);
  }
});

test('failed preflight stops installation before creating any assistant files', (t) => {
  const directory = temporaryHome(t);
  const result = spawnSync(PYTHON, [INSTALLER, '--home', directory], {
    cwd: ROOT,
    encoding: 'utf8',
    env: { ...process.env, PATH: '', NEXUSAI_CODE_CMD: '' },
  });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /no editor or assistant files were changed/);
  assert.equal(fs.existsSync(path.join(directory, '.claude')), false);
  assert.equal(fs.existsSync(path.join(directory, '.agents')), false);
  assert.equal(fs.existsSync(path.join(directory, '.kimi-code')), false);
  assert.equal(fs.existsSync(path.join(directory, '.gemini')), false);
  assert.equal(fs.existsSync(path.join(directory, '.vscode')), false);
});

test('requirements-only mode and invalid option combinations never install', (t) => {
  const directory = temporaryHome(t);
  const check = spawnSync(PYTHON, [INSTALLER, '--home', directory, '--check'], {
    cwd: ROOT,
    encoding: 'utf8',
  });
  assert.ok([0, 1].includes(check.status), check.stderr);
  const invalid = spawnSync(PYTHON, [INSTALLER, '--home', directory, '--check', '--skip-requirements'], {
    cwd: ROOT,
    encoding: 'utf8',
  });
  assert.equal(invalid.status, 2);
  assert.equal(fs.existsSync(path.join(directory, '.claude')), false);
  assert.equal(fs.existsSync(path.join(directory, '.agents')), false);
  assert.equal(fs.existsSync(path.join(directory, '.kimi-code')), false);
  assert.equal(fs.existsSync(path.join(directory, '.gemini')), false);
});

test('installation works without Make while the standalone checker can still require it', (t) => {
  const directory = temporaryHome(t);
  const script = `
import pathlib
import sys
sys.path.insert(0, ${JSON.stringify(path.join(ROOT, 'tools'))})
import check_dev_requirements as requirements
import install_dev_tools as installer

original_which = requirements.shutil.which
requirements.shutil.which = lambda name: None if name == 'make' else original_which(name)
optional = requirements.executable_check('make', required=False)
strict = requirements.executable_check('make', required=True)
assert not optional.ok and not optional.required
assert not strict.ok and strict.required

def checks_without_make(*args, **kwargs):
    assert kwargs['require_make'] is False
    return [optional]

installer.check_requirements = checks_without_make
status = installer.main(['--home', sys.argv[1], '--skip-vscode'])
assert status == 0
for relative in ('.claude', '.agents', '.kimi-code', '.gemini/config'):
    skill = pathlib.Path(sys.argv[1]) / relative / 'skills' / 'nexusai-os-dev'
    assert skill.exists(), skill
`;
  const result = spawnSync(PYTHON, ['-c', script, directory], {
    cwd: ROOT,
    encoding: 'utf8',
  });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /\[optional\] make/);
});
