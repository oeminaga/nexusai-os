'use strict';

const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const { scaffoldDriver } = require('../src/scaffold');

const EXTENSION_ROOT = path.join(__dirname, '..');
const OS_ROOT = path.resolve(EXTENSION_ROOT, '..', '..');
const enabled = process.env.NEXUSAI_TEST_TOOLCHAIN === '1';

test('generated EL0 and native drivers compile with the real NXDRV toolchain', { skip: !enabled && 'set NEXUSAI_TEST_TOOLCHAIN=1' }, (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-toolchain-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.mkdirSync(path.join(root, 'examples', 'nxdrivers'), { recursive: true });
  fs.writeFileSync(path.join(root, 'Makefile'), 'build:\n');
  fs.writeFileSync(path.join(root, 'Cargo.toml'), '[package]\n');
  fs.symlinkSync(path.join(OS_ROOT, 'tools'), path.join(root, 'tools'), 'dir');
  fs.symlinkSync(path.join(OS_ROOT, 'include'), path.join(root, 'include'), 'dir');

  for (const options of [
    {
      name: 'compile-probe', kind: 'el0-i2c', bus: 'virtual0', address: 0x48,
      scriptId: 40, version: 1, resident: false, irq: false,
    },
    {
      name: 'compile-native', kind: 'native-el1', bus: 'gic', address: 27,
      scriptId: 45, version: 1, resident: true, irq: true,
    },
    {
      name: 'compile-rust-probe', kind: 'el0-i2c', bus: 'virtual0', address: 0x48,
      scriptId: 46, version: 1, resident: false, irq: false, language: 'rust',
    },
    {
      name: 'compile-rust-native', kind: 'native-el1', bus: 'gic', address: 27,
      scriptId: 47, version: 1, resident: true, irq: true, language: 'rust',
    },
    {
      name: 'compile-rust-poll', kind: 'native-el1', bus: 'gic', address: 27,
      scriptId: 48, version: 1, resident: true, irq: false, language: 'rust',
    },
    {
      name: 'compile-rust-irq', kind: 'native-el1', bus: 'gic', address: 27,
      scriptId: 49, version: 1, resident: false, irq: true, language: 'rust',
    },
  ]) {
    const project = scaffoldDriver(root, path.join(EXTENSION_ROOT, 'templates'), options);
    const venvPython = path.join(OS_ROOT, '.venv', 'bin', 'python3');
    const python = process.env.PYTHON || (fs.existsSync(venvPython) ? venvPython : 'python3');
    execFileSync(process.execPath, [
      path.join(EXTENSION_ROOT, 'src', 'cli.js'), 'build-driver',
      '--root', root, '--name', project.name,
    ], {
      cwd: root,
      env: { ...process.env, PYTHON: python },
      stdio: 'pipe',
    });
    const packagePath = path.join(root, 'target', 'nxdrivers', project.directory, `${project.name}.nxdrv`);
    const bytes = fs.readFileSync(packagePath);
    const elf = bytes.subarray(0, bytes.length - 64);
    assert.equal(elf.subarray(0, 4).toString('binary'), '\x7fELF');
    const entry = elf.readBigUInt64LE(24);
    if (options.kind === 'el0-i2c') {
      assert.equal(entry, 0x100000000n);
    } else {
      assert.ok(entry >= 0x200000000n && entry < 0x200200000n);
    }
    assert.ok(elf.readUInt16LE(56) > 0, 'ELF must contain loadable program headers');
    const symbols = execFileSync(process.env.RUST_OBJDUMP || 'rust-objdump', [
      '--syms', packagePath,
    ], { encoding: 'utf8' });
    const requiredSymbols = options.kind === 'el0-i2c'
      ? ['_start']
      : ['nx_module_init', 'nx_module_poll', 'nx_module_irq', 'nx_module_deinit'];
    for (const symbol of requiredSymbols) {
      assert.ok(symbols.includes(symbol), `ELF must export ${symbol}`);
    }
    const descriptor = bytes.subarray(bytes.length - 64);
    assert.equal(descriptor.subarray(0, 8).toString('ascii'), 'NXDRV001');
    assert.equal(descriptor.subarray(8, 32).toString('ascii').replace(/\0.*$/s, ''), options.name);
    assert.equal(descriptor.readUInt32LE(32), options.scriptId);
    assert.equal(descriptor.readUInt16LE(38), options.address);
    assert.equal(descriptor.readUInt32LE(40), 1);
    assert.equal(descriptor.readUInt8(36), options.kind === 'el0-i2c' ? 1 : 2);
    const expectedFlags = options.kind === 'el0-i2c'
      ? 0
      : 1 | (options.resident ? 2 : 0) | (options.irq ? 4 : 0);
    assert.equal(descriptor.readUInt32LE(52), expectedFlags);
  }
});
