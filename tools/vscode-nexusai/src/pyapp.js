'use strict';

// Python apps with an `app.profile` or a signed manifest.  Every rule lives in
// tools/app_profile.py, tools/py_app.py and tools/nxdev.py; this file finds
// the projects, writes the command lines and never opens a key file.
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

const APP_NAME = /^[a-z0-9_-]{1,24}$/;
const PROFILE = 'app.profile';

function appsDirectory(root) {
  return path.join(root, 'examples', 'nxtools');
}

function discoverPyApps(root) {
  try {
    return fs.readdirSync(appsDirectory(root), { withFileTypes: true })
      .filter((entry) => entry.isDirectory() && APP_NAME.test(entry.name)
        && fs.existsSync(path.join(appsDirectory(root), entry.name, 'main.py')))
      .map((entry) => entry.name)
      .sort();
  } catch {
    return [];
  }
}

function pyApp(root, name) {
  if (!APP_NAME.test(name || '')) {
    throw new Error('App name must match [a-z0-9_-]{1,24}.');
  }
  const directory = path.join(appsDirectory(root), name);
  if (!fs.existsSync(path.join(directory, 'main.py'))) {
    throw new Error(`No app project at ${directory} (main.py is missing).`);
  }
  return {
    name,
    path: directory,
    profile: path.join(directory, PROFILE),
    manifest: path.join(root, 'target', 'nxapps', `${name}.py.nsmf`),
  };
}

// Starts again after a crash, stays closed when a person closes it, keeps no
// state: the developer adds the rest from the guide.
function profileText(name) {
  return 'nxapp 1\n' +
    '# Reference: docs/development/app-profile.md\n' +
    `name ${name}\n` +
    'version 0.1.0\n' +
    'on-exit stop\n' +
    'on-crash restart\n' +
    'end\n';
}

function writeProfile(app) {
  try {
    fs.writeFileSync(app.profile, profileText(app.name), { flag: 'wx' });
  } catch (error) {
    if (error.code === 'EEXIST') {
      throw new Error(`${app.profile} already exists.`);
    }
    throw error;
  }
  return app.profile;
}

// The device's own rules for `app.profile`: null = no file or no mistake.
function profileProblem(root, directory, python) {
  if (!fs.existsSync(path.join(directory, PROFILE))) {
    return null;
  }
  const result = spawnSync(python,
    [path.join(root, 'tools', 'app_profile.py'), 'check', directory], { encoding: 'utf8' });
  if (result.error) {
    return `the ${PROFILE} check could not run: ${result.error.message}`;
  }
  return result.status === 0 ? null
    : (result.stderr || `the ${PROFILE} check failed`).trim().replace(/^app_profile: /, '');
}

function wholeNumber(value, low, high, what) {
  const text = String(value ?? '');
  if (!/^[0-9]{1,10}$/.test(text) || Number(text) < low || Number(text) > high) {
    throw new Error(`${what} must be a whole number in ${low}..${high}.`);
  }
  return String(Number(text));
}

function signArguments(root, app, options) {
  const caps = String(options.caps || '').trim();
  if (!/^[a-z-]+(,[a-z-]+)*$/.test(caps)) {
    throw new Error('Rights are a comma-separated list, for example fs-read,audit-write.');
  }
  return [
    path.join(root, 'tools', 'py_app.py'), 'sign', app.path,
    '--key', options.key, '--pq-key', options.mldsaKey,
    '--script-id', wholeNumber(options.scriptId, 32, 63, 'The script id'),
    '--version', wholeNumber(options.version, 1, 0xffffffff, 'The version'),
    '--caps', caps, '--out', app.manifest,
  ];
}

// The manifest to push: null when the app was never signed.  One made for
// other code is refused here; the device would refuse to start the app.
function currentManifest(root, app, python) {
  if (!fs.existsSync(app.manifest)) {
    return null;
  }
  const result = spawnSync(python,
    [path.join(root, 'tools', 'py_app.py'), 'digest', app.path], { encoding: 'utf8' });
  const digest = (result.stdout || '').trim();
  if (result.error || result.status !== 0 || !/^[0-9a-f]{64}$/.test(digest)) {
    throw new Error(`The digest of ${app.name} could not be made: ${(result.stderr || String(result.error || '')).trim()}`);
  }
  if (!fs.readFileSync(app.manifest).includes(Buffer.from(digest, 'hex'))) {
    throw new Error(`${app.name} was changed after it was signed. Sign it again with a higher version, `
      + `or remove ${app.manifest} to push it unsigned.`);
  }
  return app.manifest;
}

function pushArguments(app, manifest) {
  const args = ['app', 'push-py', app.name, app.path];
  return manifest ? [...args, '--manifest', manifest] : args;
}

module.exports = {
  currentManifest,
  discoverPyApps,
  profileProblem,
  pushArguments,
  pyApp,
  signArguments,
  writeProfile,
};
