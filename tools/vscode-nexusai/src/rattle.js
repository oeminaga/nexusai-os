'use strict';

// Rattle apps (experimental): every rule lives in tools/rattle_app.py; this
// file only finds the projects and writes the command lines.
const fs = require('node:fs');
const path = require('node:path');

const RATTLE_NAME = /^[a-z0-9_-]{1,24}$/;

function rattleDirectory(root) {
  return path.join(root, 'examples', 'rattleapps');
}

function discoverRattle(root) {
  try {
    return fs.readdirSync(rattleDirectory(root), { withFileTypes: true })
      .filter((entry) => entry.isDirectory() && RATTLE_NAME.test(entry.name)
        && fs.existsSync(path.join(rattleDirectory(root), entry.name, 'src', 'main.rt')))
      .map((entry) => entry.name)
      .sort();
  } catch {
    return [];
  }
}

function rattleProject(root, name, mustExist = true) {
  if (!RATTLE_NAME.test(name)) {
    throw new Error(`Rattle app name must match [a-z0-9_-]{1,24}: ${name}`);
  }
  if (mustExist && !discoverRattle(root).includes(name)) {
    throw new Error(`No Rattle app named ${name} exists in examples/rattleapps.`);
  }
  return {
    name,
    path: path.join(rattleDirectory(root), name),
    source: path.join(rattleDirectory(root), name, 'src', 'main.rt'),
    module: path.join(root, 'target', 'nxapps', `${name}.wasm`),
    manifest: path.join(root, 'target', 'nxapps', `${name}.nsmf`),
  };
}

function rattleArguments(root, verb, project) {
  const args = [path.join(root, 'tools', 'rattle_app.py'), verb, project.path];
  return verb === 'build' ? [...args, '--out', project.module] : args;
}

module.exports = { RATTLE_NAME, discoverRattle, rattleArguments, rattleProject };
