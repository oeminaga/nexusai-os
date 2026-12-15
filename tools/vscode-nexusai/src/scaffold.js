'use strict';

const fs = require('node:fs');
const path = require('node:path');

const DRIVER_NAME = /^[a-z0-9_-]{1,24}$/;
const BUS_NAME = /^[a-z0-9_-]{1,8}$/;
const KINDS = new Set(['el0-i2c', 'native-el1']);
const LANGUAGES = new Set(['c', 'rust']);

function integer(value, label, minimum, maximum) {
  const parsed = typeof value === 'number' ? value : Number(value);
  if (!Number.isInteger(parsed) || parsed < minimum || parsed > maximum) {
    throw new Error(`${label} must be an integer in ${minimum}..${maximum}.`);
  }
  return parsed;
}

function parseInteger(value) {
  const text = String(value).trim();
  if (!/^(?:0[xX][0-9a-fA-F]+|[0-9]+)$/.test(text)) {
    throw new Error(`Invalid integer: ${value}`);
  }
  return Number(text);
}

function validateDriverOptions(options) {
  if (!DRIVER_NAME.test(options.name || '')) {
    throw new Error('Driver name must match [a-z0-9_-]{1,24}.');
  }
  if (!KINDS.has(options.kind)) {
    throw new Error('Driver kind must be el0-i2c or native-el1.');
  }
  if (!BUS_NAME.test(options.bus || '')) {
    throw new Error('Bus name must match [a-z0-9_-]{1,8}.');
  }
  if (options.kind === 'native-el1' && options.bus !== 'gic') {
    throw new Error('Native EL1 drivers must use the gic namespace.');
  }
  if (options.kind === 'el0-i2c' && options.bus === 'gic') {
    throw new Error('EL0 I2C drivers cannot use the gic namespace.');
  }
  const language = options.language || 'c';
  if (!LANGUAGES.has(language)) {
    throw new Error('Driver language must be c or rust.');
  }
  const native = options.kind === 'native-el1';
  const address = integer(options.address, native ? 'IRQ' : 'I2C address', 0, native ? 1019 : 0x7f);
  const scriptId = integer(options.scriptId, 'Script ID', 32, 63);
  const version = integer(options.version, 'Manifest version', 1, 0xffffffff);
  const resident = native && options.resident === true;
  const irq = native && options.irq === true;
  if (native && !resident && !irq) {
    throw new Error('A native EL1 driver must enable resident polling, IRQ handling, or both.');
  }
  return {
    name: options.name,
    kind: options.kind,
    bus: options.bus,
    address,
    scriptId,
    version,
    resident,
    irq,
    language,
  };
}

function addressLiteral(project) {
  return project.kind === 'el0-i2c' ? `0x${project.address.toString(16)}` : String(project.address);
}

function nativeFlags(project) {
  if (project.kind !== 'native-el1') {
    return '';
  }
  return [
    '--native-el1',
    project.resident ? '--resident' : '',
    project.irq ? '--irq' : '',
  ].filter(Boolean).join(' ');
}

function renderTemplate(template, values) {
  return template.replace(/\{\{([A-Z_]+)\}\}/g, (_match, key) => {
    if (!Object.hasOwn(values, key)) {
      throw new Error(`Unknown driver template placeholder: ${key}`);
    }
    return String(values[key]);
  });
}

function projectReadme(project) {
  const native = project.kind === 'native-el1';
  const sourceFile = project.language === 'rust' ? 'driver.rs' : 'driver.c';
  return `# ${project.name}\n\n` +
    (native
      ? 'Native EL1 NexusAI OS driver. This code is fully privileged kernel code, not a sandbox.\n'
      : 'Sandboxed one-shot EL0 I2C driver for NexusAI OS.\n') +
    `\nProject metadata is in \`nexusai-driver.json\`. Keep the bus/address constants in \`${sourceFile}\` and this file synchronized when changing the device binding.\n\n` +
    '```sh\n' +
    `make -C examples/nxdrivers/${project.directory} package\n` +
    `make -C examples/nxdrivers/${project.directory} sign KEY=<operator-ed25519.pem>\n` +
    '```\n\n' +
    `Artifacts are written to \`target/nxdrivers/${project.directory}/\`. Signing must be repeated after every package change, with a higher manifest \`VERSION\` for an upgrade.\n\n` +
    (native
      ? 'Remove a live native module before installing its replacement. Review `docs/development/loadable-drivers.md` before loading it.\n'
      : `Set the device-ID register and expected ID in \`${sourceFile}\` for the real device. The defaults match the QEMU \`virtual0\` fixture only.\n`);
}

function scaffoldDriver(root, templatesRoot, input) {
  const project = validateDriverOptions(input);
  const directory = project.name.replace(/-/g, '_');
  const destination = path.join(root, 'examples', 'nxdrivers', directory);
  if (fs.existsSync(destination)) {
    throw new Error(`Driver project already exists: ${destination}`);
  }
  const complete = { ...project, directory };
  const values = {
    NAME: project.name,
    SCRIPT_ID: project.scriptId,
    BUS: project.bus,
    ADDRESS: addressLiteral(project),
    VERSION: project.version,
    DIRECTORY: directory,
    NATIVE_FLAGS: nativeFlags(project),
    POLL_BODY: project.resident
      ? `    if INIT_SEEN.load(Ordering::Relaxed) && !POLL_SEEN.swap(true, Ordering::Relaxed) {\n        log(b"native: ${project.name} resident poll PASS\\n");\n    }`
      : '',
    IRQ_INIT: project.irq
      ? '    if (api->irq_enable(DRIVER_IRQ, 0x80) < 0) {\n        kernel = 0;\n        return -2;\n    }'
      : '    (void)DRIVER_IRQ;',
    IRQ_BODY: project.irq
      ? `    if (irq_id == DRIVER_IRQ && !irq_seen) {\n        irq_seen = 1;\n        log("native: ${project.name} IRQ\\n");\n    }`
      : '    (void)irq_id;',
    IRQ_DEINIT: project.irq
      ? '    if (kernel) {\n        kernel->irq_disable(DRIVER_IRQ);\n    }'
      : '',
    RUST_IRQ_INIT: project.irq
      ? '    if ((*api).irq_enable)(DRIVER_IRQ, 0x80) < 0 {\n        KERNEL.store(null_mut(), Ordering::Relaxed);\n        INIT_SEEN.store(false, Ordering::Relaxed);\n        return -2;\n    }'
      : '    let _ = DRIVER_IRQ;',
    RUST_IRQ_BODY: project.irq
      ? `    if irq_id == DRIVER_IRQ && !IRQ_SEEN.swap(true, Ordering::Relaxed) {\n        log(b"native: ${project.name} IRQ\\n");\n    }`
      : '    let _ = irq_id;',
    RUST_IRQ_DEINIT: project.irq
      ? '    let api = KERNEL.load(Ordering::Relaxed);\n    if !api.is_null() {\n        ((*api).irq_disable)(DRIVER_IRQ);\n    }'
      : '',
  };
  const templateDirectory = path.join(
    templatesRoot,
    project.language === 'rust' ? `${project.kind}-rust` : project.kind,
  );
  const files = fs.readdirSync(templateDirectory).sort();
  let created = false;
  try {
    fs.mkdirSync(destination, { recursive: false });
    created = true;
    for (const file of files) {
      const source = path.join(templateDirectory, file);
      if (!fs.statSync(source).isFile()) {
        continue;
      }
      const rendered = renderTemplate(fs.readFileSync(source, 'utf8'), values);
      fs.writeFileSync(path.join(destination, file), rendered, { flag: 'wx' });
    }
    fs.writeFileSync(
      path.join(destination, 'nexusai-driver.json'),
      `${JSON.stringify(complete, null, 2)}\n`,
      { flag: 'wx' },
    );
    fs.writeFileSync(path.join(destination, 'README.md'), projectReadme(complete), { flag: 'wx' });
  } catch (error) {
    if (created) {
      fs.rmSync(destination, { recursive: true, force: true });
    }
    throw error;
  }
  return { ...complete, path: destination };
}

module.exports = {
  addressLiteral,
  nativeFlags,
  parseInteger,
  projectReadme,
  renderTemplate,
  scaffoldDriver,
  validateDriverOptions,
};
