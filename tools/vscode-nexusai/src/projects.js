'use strict';

const fs = require('node:fs');
const path = require('node:path');
const {
  addressLiteral,
  nativeFlags,
  validateDriverOptions,
} = require('./scaffold');

function makeDefaults(text) {
  const defaults = {};
  for (const match of text.matchAll(/^([A-Z_]+)\s*\?=\s*(.*)$/gm)) {
    defaults[match[1]] = match[2].trim();
  }
  return defaults;
}

function numeric(value) {
  if (typeof value === 'number') {
    return value;
  }
  const text = String(value || '');
  if (!/^(?:0[xX][0-9a-fA-F]+|[0-9]+)$/.test(text)) {
    throw new Error(`Invalid numeric driver setting: ${value}`);
  }
  return Number(text);
}

function loadDriverProject(root, directory) {
  const projectPath = path.join(root, 'examples', 'nxdrivers', directory);
  const makefile = path.join(projectPath, 'Makefile');
  const configPath = path.join(projectPath, 'nexusai-driver.json');
  let project;
  if (fs.existsSync(configPath)) {
    const data = JSON.parse(fs.readFileSync(configPath, 'utf8'));
    project = validateDriverOptions(data);
  } else {
    const defaults = makeDefaults(fs.readFileSync(makefile, 'utf8'));
    const kind = defaults.BUS === 'gic' ? 'native-el1' : 'el0-i2c';
    const packRule = fs.readFileSync(makefile, 'utf8');
    project = validateDriverOptions({
      name: defaults.NAME,
      kind,
      bus: defaults.BUS,
      address: numeric(defaults.ADDRESS),
      scriptId: numeric(defaults.SCRIPT_ID),
      version: numeric(defaults.VERSION),
      resident: kind === 'native-el1' && packRule.includes('--resident'),
      irq: kind === 'native-el1' && packRule.includes('--irq'),
    });
  }
  const buildDirectory = path.join(root, 'target', 'nxdrivers', directory);
  return {
    ...project,
    directory,
    path: projectPath,
    buildDirectory,
    packagePath: path.join(buildDirectory, `${project.name}.nxdrv`),
    manifestPath: path.join(buildDirectory, `${project.name}.nsmf`),
  };
}

function discoverDrivers(root) {
  const parent = path.join(root, 'examples', 'nxdrivers');
  if (!fs.existsSync(parent)) {
    return [];
  }
  return fs.readdirSync(parent, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => entry.name)
    .sort()
    .filter((directory) => fs.existsSync(path.join(parent, directory, 'Makefile')))
    .map((directory) => loadDriverProject(root, directory));
}

function makeArguments(project, signingKey) {
  const args = [
    '-C', project.path,
    `NAME=${project.name}`,
    `SCRIPT_ID=${project.scriptId}`,
    `BUS=${project.bus}`,
    `ADDRESS=${addressLiteral(project)}`,
    `VERSION=${project.version}`,
    `BUILD_DIR=${project.buildDirectory}`,
  ];
  if (signingKey) {
    args.push(`KEY=${signingKey}`);
  }
  return args;
}

module.exports = {
  discoverDrivers,
  loadDriverProject,
  makeArguments,
  makeDefaults,
  nativeFlags,
};
