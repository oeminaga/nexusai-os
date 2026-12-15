'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const {
  addressLiteral,
  nativeFlags,
  parseInteger,
  renderTemplate,
  scaffoldDriver,
  validateDriverOptions,
} = require('../src/scaffold');

const TEMPLATES = path.join(__dirname, '..', 'templates');

function temporaryRoot(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-scaffold-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.mkdirSync(path.join(root, 'examples', 'nxdrivers'), { recursive: true });
  return root;
}

function el0(name = 'test-probe') {
  return {
    name,
    kind: 'el0-i2c',
    bus: 'virtual0',
    address: 0x48,
    scriptId: 40,
    version: 1,
    resident: false,
    irq: false,
  };
}

function native(name = 'test-native', mode = { resident: true, irq: true }) {
  return {
    ...el0(name),
    kind: 'native-el1',
    bus: 'gic',
    address: 27,
    scriptId: 45,
    ...mode,
  };
}

test('EL0 scaffold renders a complete project without placeholders', (t) => {
  const root = temporaryRoot(t);
  const project = scaffoldDriver(root, TEMPLATES, el0());
  assert.equal(project.path, path.join(root, 'examples', 'nxdrivers', 'test_probe'));
  for (const file of ['driver.c', 'start.S', 'link.ld', 'Makefile', 'nexusai-driver.json', 'README.md']) {
    const text = fs.readFileSync(path.join(project.path, file), 'utf8');
    assert.doesNotMatch(text, /\{\{[A-Z_]+\}\}/);
  }
  const c = fs.readFileSync(path.join(project.path, 'driver.c'), 'utf8');
  assert.match(c, /driver_bus\[\] = "virtual0"/);
  assert.match(c, /\.address = 0x48/);
  const metadata = JSON.parse(fs.readFileSync(path.join(project.path, 'nexusai-driver.json'), 'utf8'));
  assert.equal(metadata.scriptId, 40);
  assert.equal(metadata.kind, 'el0-i2c');
  assert.throws(() => scaffoldDriver(root, TEMPLATES, el0()), /already exists/);
  assert.equal(fs.readFileSync(path.join(project.path, 'nexusai-driver.json'), 'utf8'), `${JSON.stringify(metadata, null, 2)}\n`);
});

test('native scaffold emits only selected lifecycle behavior', (t) => {
  const root = temporaryRoot(t);
  for (const [name, mode, expectedFlags] of [
    ['native-both', { resident: true, irq: true }, '--native-el1 --resident --irq'],
    ['native-poll', { resident: true, irq: false }, '--native-el1 --resident'],
    ['native-irq', { resident: false, irq: true }, '--native-el1 --irq'],
  ]) {
    const input = native(name, mode);
    const project = scaffoldDriver(root, TEMPLATES, input);
    const c = fs.readFileSync(path.join(project.path, 'driver.c'), 'utf8');
    const makefile = fs.readFileSync(path.join(project.path, 'Makefile'), 'utf8');
    assert.doesNotMatch(c, /\{\{[A-Z_]+\}\}/);
    assert.match(makefile, new RegExp(expectedFlags.replace(/-/g, '\\-')));
    assert.equal(nativeFlags(validateDriverOptions(input)), expectedFlags);
    if (mode.irq) {
      assert.match(c, /irq_enable\(DRIVER_IRQ/);
      assert.match(c, new RegExp(`native: ${name} IRQ`));
      assert.match(c, /irq_disable\(DRIVER_IRQ/);
    } else {
      assert.doesNotMatch(c, /irq_enable/);
      assert.match(c, /\(void\)irq_id/);
    }
  }
});

test('Rust scaffolds render EL0 and every native lifecycle without placeholders', (t) => {
  const root = temporaryRoot(t);
  const probe = scaffoldDriver(root, TEMPLATES, { ...el0('rust-probe'), language: 'rust' });
  for (const file of ['driver.rs', 'start.S', 'link.ld', 'Makefile', 'nexusai-driver.json', 'README.md']) {
    const text = fs.readFileSync(path.join(probe.path, file), 'utf8');
    assert.doesNotMatch(text, /\{\{[A-Z_]+\}\}/);
  }
  const probeSource = fs.readFileSync(path.join(probe.path, 'driver.rs'), 'utf8');
  assert.match(probeSource, /#!\[no_std\]/);
  assert.match(probeSource, /DRIVER_BUS: &\[u8\] = b"virtual0"/);
  assert.match(probeSource, /address: 0x48/);
  assert.match(fs.readFileSync(path.join(probe.path, 'README.md'), 'utf8'), /`driver\.rs`/);

  for (const [name, mode] of [
    ['rust-native-both', { resident: true, irq: true }],
    ['rust-native-poll', { resident: true, irq: false }],
    ['rust-native-irq', { resident: false, irq: true }],
  ]) {
    const project = scaffoldDriver(root, TEMPLATES, { ...native(name, mode), language: 'rust' });
    const rust = fs.readFileSync(path.join(project.path, 'driver.rs'), 'utf8');
    const makefile = fs.readFileSync(path.join(project.path, 'Makefile'), 'utf8');
    assert.doesNotMatch(rust, /\{\{[A-Z_]+\}\}/);
    assert.doesNotMatch(makefile, /\{\{[A-Z_]+\}\}/);
    assert.match(rust, /abi_version != NX_EL1_MODULE_ABI_VERSION/);
    if (mode.irq) {
      assert.match(rust, /irq_enable\)\(DRIVER_IRQ/);
      assert.match(rust, new RegExp(`native: ${name} IRQ`));
      assert.match(rust, /irq_disable\)\(DRIVER_IRQ/);
    } else {
      assert.doesNotMatch(rust, /\(\(\*api\)\.irq_enable\)/);
      assert.match(rust, /let _ = irq_id;/);
    }
    assert.equal(rust.includes('resident poll PASS'), mode.resident);
  }
});

test('validation enforces the NXDRV descriptor limits', () => {
  assert.equal(parseInteger('0x7f'), 127);
  assert.equal(parseInteger('42'), 42);
  assert.throws(() => parseInteger('12;id'), /Invalid integer/);
  assert.equal(addressLiteral(validateDriverOptions(el0())), '0x48');
  for (const input of [
    { ...el0(), name: '../escape' },
    { ...el0(), name: 'a'.repeat(25) },
    { ...el0(), bus: 'gic' },
    { ...el0(), address: 128 },
    { ...el0(), scriptId: 31 },
    { ...el0(), scriptId: 64 },
    { ...el0(), version: 0 },
    { ...el0(), language: 'c++' },
    { ...native(), bus: 'i2c1' },
    { ...native(), address: 1020 },
    native('native-none', { resident: false, irq: false }),
  ]) {
    assert.throws(() => validateDriverOptions(input));
  }
});

test('template rendering refuses unknown placeholders', () => {
  assert.equal(renderTemplate('name={{NAME}}', { NAME: 'demo' }), 'name=demo');
  assert.throws(() => renderTemplate('{{UNKNOWN}}', {}), /Unknown driver template placeholder/);
});
