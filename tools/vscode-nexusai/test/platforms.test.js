'use strict';

const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const ROOT = path.resolve(__dirname, '..', '..', '..');
const TOOLS = path.join(ROOT, 'tools');
const PYTHON = process.execPath && (() => {
  const result = spawnSync('python3', ['-c', 'import sys; print(sys.executable)'], { encoding: 'utf8' });
  assert.equal(result.status, 0);
  return result.stdout.trim();
})();

function temporary(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-platforms-'));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  return directory;
}

for (const launcher of ['install_dev_tools.sh', 'install_dev_tools.command']) {
  test(`${launcher} finds Python and forwards an unchanged argument sequence`, (t) => {
    const directory = temporary(t);
    const bin = path.join(directory, 'bin');
    const log = path.join(directory, 'python-args.txt');
    fs.mkdirSync(bin);
    const fakePython = path.join(bin, 'python3');
    fs.writeFileSync(fakePython, '#!/bin/sh\nprintf "%s\\n" "$@" > "$FAKE_PYTHON_LOG"\n');
    fs.chmodSync(fakePython, 0o755);
    const executable = path.join(TOOLS, launcher);
    assert.ok(fs.statSync(executable).mode & 0o100, `${launcher} must be executable`);
    const result = spawnSync(executable, ['--home', 'two words', '--skip-vscode'], {
      encoding: 'utf8',
      env: {
        ...process.env,
        PATH: `${bin}${path.delimiter}/usr/bin${path.delimiter}/bin`,
        FAKE_PYTHON_LOG: log,
      },
    });
    assert.equal(result.status, 0, result.stderr);
    assert.deepEqual(fs.readFileSync(log, 'utf8').trim().split('\n'), [
      path.join(TOOLS, 'install_dev_tools.py'), '--home', 'two words', '--skip-vscode',
    ]);
  });
}

test('Windows CMD and PowerShell launchers select Python and preserve remaining arguments', () => {
  const cmd = fs.readFileSync(path.join(TOOLS, 'install_dev_tools.cmd'), 'utf8');
  assert.match(cmd, /py -3 .*install_dev_tools\.py/);
  assert.match(cmd, /python .*install_dev_tools\.py/);
  assert.match(cmd, /exit \/b %ERRORLEVEL%/);
  assert.match(cmd, /%~dp0\.\./);
  const powershell = fs.readFileSync(path.join(TOOLS, 'install_dev_tools.ps1'), 'utf8');
  assert.match(powershell, /ValueFromRemainingArguments/);
  assert.match(powershell, /@InstallerArgs/);
  assert.match(powershell, /Get-Command python/);
  assert.match(powershell, /Get-Command py/);
  assert.match(powershell, /\$LASTEXITCODE/);
});

test('Windows VS Code, CMD execution, and venv paths are handled without Windows-only APIs', (t) => {
  const directory = temporary(t);
  const code = path.join(directory, 'Programs', 'Microsoft VS Code', 'bin', 'code.cmd');
  fs.mkdirSync(path.dirname(code), { recursive: true });
  fs.writeFileSync(code, '@echo off\r\n');
  const windowsPython = path.join(directory, '.venv', 'Scripts', 'python.exe');
  fs.mkdirSync(path.dirname(windowsPython), { recursive: true });
  fs.writeFileSync(windowsPython, '');
  const script = `
import os
import pathlib
import sys
sys.path.insert(0, ${JSON.stringify(TOOLS)})
import check_dev_requirements as requirements
import install_dev_tools as installer
assert installer.code_executable is requirements.code_executable
os.environ['LOCALAPPDATA'] = sys.argv[1]
os.environ['PATH'] = ''
os.environ.pop('NEXUSAI_CODE_CMD', None)
os.environ.pop('NEXUSAI_ANTIGRAVITY_CMD', None)
antigravity = pathlib.Path(sys.argv[1]) / 'Programs' / 'Antigravity IDE' / 'bin' / 'antigravity-ide.cmd'
antigravity.parent.mkdir(parents=True)
antigravity.write_text('')
assert requirements.antigravity_executable() == str(antigravity)
expected_code = str(pathlib.Path(sys.argv[1]) / 'Programs' / 'Microsoft VS Code' / 'bin' / 'code.cmd')
assert requirements.code_executable() == expected_code
command = requirements.native_command([expected_code, '--install-extension', 'two words'], platform='nt')
assert command[-4:] == ['call', expected_code, '--install-extension', 'two words'], command
assert command[:4] == [os.environ.get('COMSPEC', 'cmd.exe'), '/d', '/s', '/c']
expected_python = str(pathlib.Path(sys.argv[1]) / '.venv' / 'Scripts' / 'python.exe')
assert requirements.preferred_python(pathlib.Path(sys.argv[1])) == expected_python
`;
  const result = spawnSync(PYTHON, ['-c', script, directory], {
    cwd: ROOT,
    encoding: 'utf8',
  });
  assert.equal(result.status, 0, result.stderr);
});

test('VS Code discovery also works through a standard Unix PATH', (t) => {
  const directory = temporary(t);
  const code = path.join(directory, 'code');
  fs.writeFileSync(code, '#!/bin/sh\n');
  fs.chmodSync(code, 0o755);
  const script = `
import os
import sys
sys.path.insert(0, ${JSON.stringify(TOOLS)})
import check_dev_requirements as requirements
os.environ['PATH'] = sys.argv[1]
os.environ.pop('NEXUSAI_CODE_CMD', None)
assert requirements.code_executable() == sys.argv[2]
`;
  const result = spawnSync(PYTHON, ['-c', script, directory, code], {
    cwd: ROOT,
    encoding: 'utf8',
  });
  assert.equal(result.status, 0, result.stderr);
});

const powershellProbe = spawnSync('pwsh', ['-NoProfile', '-Command', 'exit 0'], {
  stdio: 'ignore',
});

test('PowerShell launcher executes and preserves arguments when pwsh is available', {
  skip: process.platform === 'win32' || powershellProbe.status !== 0,
}, (t) => {
  const directory = temporary(t);
  const bin = path.join(directory, 'bin');
  const log = path.join(directory, 'python-args.txt');
  fs.mkdirSync(bin);
  const fakePython = path.join(bin, 'python');
  fs.writeFileSync(fakePython, '#!/bin/sh\nprintf "%s\\n" "$@" > "$FAKE_PYTHON_LOG"\n');
  fs.chmodSync(fakePython, 0o755);
  const result = spawnSync('pwsh', [
    '-NoProfile', '-File', path.join(TOOLS, 'install_dev_tools.ps1'),
    '--home', 'two words', '--skip-vscode',
  ], {
    encoding: 'utf8',
    env: {
      ...process.env,
      PATH: `${bin}${path.delimiter}${process.env.PATH || ''}`,
      FAKE_PYTHON_LOG: log,
    },
  });
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(fs.readFileSync(log, 'utf8').trim().split('\n'), [
    path.join(TOOLS, 'install_dev_tools.py'), '--home', 'two words', '--skip-vscode',
  ]);
});
