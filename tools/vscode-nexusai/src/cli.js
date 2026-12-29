#!/usr/bin/env node
'use strict';

const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { parseArgs } = require('node:util');
const { checkApp, discoverParts, scaffoldApp } = require('./app');
const { expandHome, pythonExecutable, workspaceRoot } = require('./config');
const { discoverDrivers, makeArguments } = require('./projects');
const { addMain, currentManifest, pushArguments, pyApp, signArguments, writeProfile } = require('./pyapp');
const { rattleArguments, rattleProject } = require('./rattle');
const { parseInteger, scaffoldDriver } = require('./scaffold');

const USAGE = `NexusAI OS development workflow

Usage:
  nexusai-os doctor [--root <repository>]
  nexusai-os build-kernel [--root <repository>]
  nexusai-os test-drivers [--root <repository>]
  nexusai-os new-driver --name <name> --kind <el0-i2c|native-el1>
    --bus <bus> --address <decimal-or-hex> --script-id <32..63>
    [--lang <c|rust>] [--version <n>] [--resident] [--irq] [--root <repository>]
  nexusai-os build-driver --name <name> [--root <repository>]
  nexusai-os sign-driver --name <name> --key <operator-ed25519.pem>
    [--root <repository>]
  nexusai-os list-app-parts [--root <repository>]
  nexusai-os new-app --name <name> --task <what the app should do>
    [--template <gui template>] [--layer <det|seg|txt> ...]
    [--lib <module> ...] [--skill <skill> ...]
    [--root <repository>]
  nexusai-os check-app --name <name> [--root <repository>]
  nexusai-os new-app-profile --name <name> [--root <repository>]
  nexusai-os add-app-main --name <name> --module <module>
    [--on-end app|restart|stop] [--root <repository>]
  nexusai-os sign-app --name <name> --key <ed25519.pem> --mldsa-key <mldsa.pem>
    --script-id <32..63> --version <n> --caps <right,right,...>
  nexusai-os push-app --name <name> [device options]
  nexusai-os new-rattle-app --name <name> [--root <repository>]
  nexusai-os prove-rattle-app --name <name> [--root <repository>]
  nexusai-os build-rattle-app --name <name> [--root <repository>]
  nexusai-os new-workflow --name <name> [--yaml] [--assistant] [--out <directory>]
  nexusai-os check-workflow --file <name.workflow.json|yaml> [--device]
  nexusai-os push-workflow --file <name.workflow.json|yaml> [device options]
  nexusai-os run-workflow --name <name> [key=value ...] [device options]
  nexusai-os new-package --name <name> [--yaml] [--out <directory>]
  nexusai-os check-package --file <name.nxpackage.json|yaml> [--device]
  nexusai-os sign-package --file <name.nxpackage.json|yaml> --key <config-ed25519.pem>
    [--mldsa-key <config-mldsa.key>] [--allow-classical] [--out <directory>]
  nexusai-os push-package --file <name.nxpackage.json|yaml> [--signed <name.json>]
    [device options]

Device options (as tools/nxdev.py): --host --port --user --identity
  --known-hosts --connect-timeout --insecure (lab only)

new-driver creates a project without building or deploying it. Native EL1
projects require --resident, --irq, or both. sign-driver writes a signature but
never uploads it. Use tools/nxdev.py for an explicitly confirmed deployment.

new-app assembles a MicroPython app project in examples/nxtools/<name>/ from
a GUI template, libraries and agent skills (list-app-parts prints the
choices) with a brief and rules for an AI coding agent; main.py starts as the
template at its defaults. check-app refuses a leftover placeholder, a syntax
error, an import the brief does not list and a mistake in app.profile. Neither
touches a device: deploy with tools/nxdev.py tool push after the target was
confirmed.

new-app-profile writes a starting app.profile (docs/development/app-profile.md):
what the device does when the app closes, crashes or hangs. add-app-main adds
one of several mains that run side by side: a line in app.profile and
<module>.py with \`async def main()\`. --on-end says what follows when it ends:
the app ends (app, the default), it starts again (restart) or it stays ended
(stop). They take turns on one core; no core can be chosen. sign-app hands the
key files to tools/py_app.py by path, writes target/nxapps/<name>.py.nsmf and
uploads nothing. push-app uploads the folder, with that manifest when there is
one, and refuses a manifest made for other code. A signed app has the rights in
--caps and no others (docs/development/app-medical-access.md).

Rattle apps (docs/development/rattle-apps.md) are experimental and live in
examples/rattleapps/<name>/. prove-rattle-app checks the proofs of the source,
not of the WebAssembly module build-rattle-app makes. Both need Docker and
touch no device: deploy with tools/nxdev.py app push after the target was
confirmed.

A workflow file (docs/development/workflows.md) names tools already on the
device. new-workflow and check-workflow touch no device unless --device is
given. push-workflow installs on the device named by the device options: run
it only after the target and the file were confirmed. The device lists the
file's publisher as unverified.

A package (docs/development/packages.md) carries tools, skills, workflows,
prompts, policies and agents. One that adds more than skills and workflows
must be signed with the device's config-signing key: sign-package hands the
key files to tools/sign_config.py by path and uploads nothing. push-package
uploads; the device then prints what would be added and an Admin confirms on
the device console. This tool never asks for or sends a sign-in.
`;

function argumentsFor(argv) {
  return parseArgs({
    args: argv,
    allowPositionals: true,
    strict: true,
    options: {
      root: { type: 'string' },
      name: { type: 'string' },
      task: { type: 'string' },
      template: { type: 'string' },
      lib: { type: 'string', multiple: true },
      skill: { type: 'string', multiple: true },
      layer: { type: 'string', multiple: true },
      kind: { type: 'string' },
      lang: { type: 'string', default: 'c' },
      bus: { type: 'string' },
      address: { type: 'string' },
      'script-id': { type: 'string' },
      version: { type: 'string' },
      resident: { type: 'boolean', default: false },
      irq: { type: 'boolean', default: false },
      key: { type: 'string' },
      file: { type: 'string' },
      out: { type: 'string' },
      yaml: { type: 'boolean', default: false },
      assistant: { type: 'boolean', default: false },
      signed: { type: 'string' },
      'mldsa-key': { type: 'string' },
      caps: { type: 'string' },
      module: { type: 'string' },
      'on-end': { type: 'string', default: 'app' },
      'allow-classical': { type: 'boolean', default: false },
      device: { type: 'boolean', default: false },
      host: { type: 'string' },
      port: { type: 'string' },
      user: { type: 'string' },
      identity: { type: 'string' },
      'known-hosts': { type: 'string' },
      'connect-timeout': { type: 'string' },
      insecure: { type: 'boolean', default: false },
      help: { type: 'boolean', default: false },
    },
  });
}

function repository(values) {
  return workspaceRoot([{ uri: { fsPath: path.resolve(values.root || process.cwd()) } }]);
}

function required(value, option) {
  if (!value) {
    throw new Error(`Missing required option: ${option}`);
  }
  return value;
}

function runMake(root, args) {
  const result = spawnSync(process.env.MAKE || 'make', args, {
    cwd: root,
    shell: false,
    stdio: 'inherit',
  });
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    throw new Error(`Make failed with exit status ${result.status}.`);
  }
}

function driver(root, values) {
  const name = required(values.name, '--name');
  const project = discoverDrivers(root).find((candidate) => candidate.name === name);
  if (!project) {
    throw new Error(`No NexusAI driver named ${name} exists in examples/nxdrivers.`);
  }
  return project;
}

function executable(name) {
  if (name.includes(path.sep)) {
    try {
      fs.accessSync(name, fs.constants.X_OK);
      return true;
    } catch {
      return false;
    }
  }
  for (const directory of (process.env.PATH || '').split(path.delimiter)) {
    if (!directory) {
      continue;
    }
    try {
      fs.accessSync(path.join(directory, name), fs.constants.X_OK);
      return true;
    } catch {
      // Continue searching PATH.
    }
  }
  return false;
}

function doctor(root) {
  const python = pythonExecutable(root, '');
  const result = spawnSync(python, [path.join(root, 'tools', 'check_dev_requirements.py')], {
    cwd: root,
    shell: false,
    stdio: 'inherit',
  });
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    throw new Error('Required NexusAI development prerequisites are missing.');
  }
}

// Workflow commands run tools/nxdev.py: the file rules live in
// tools/nxworkflow.py only and are never repeated here.
function runNxdev(root, values, commandArguments, accepted = [0]) {
  const args = [path.join(root, 'tools', 'nxdev.py')];
  for (const option of ['host', 'port', 'user', 'identity', 'known-hosts', 'connect-timeout']) {
    if (values[option] !== undefined) {
      args.push(`--${option}`, option === 'identity' || option === 'known-hosts'
        ? expandHome(values[option]) : values[option]);
    }
  }
  if (values.insecure) {
    args.push('--insecure');
  }
  const result = spawnSync(pythonExecutable(root, ''), [...args, ...commandArguments], {
    cwd: root,
    shell: false,
    stdio: 'inherit',
  });
  if (result.error) {
    throw result.error;
  }
  if (!accepted.includes(result.status)) {
    throw new Error(`nxdev ${commandArguments.slice(0, 2).join(' ')} failed with exit status ${result.status}.`);
  }
  return result.status;
}

function workflowFile(values) {
  const file = path.resolve(expandHome(required(values.file, '--file')));
  if (!fs.existsSync(file) || !fs.statSync(file).isFile()) {
    throw new Error(`Workflow file is not a regular file: ${file}`);
  }
  return file;
}

function regularFile(value, option, what) {
  const file = path.resolve(expandHome(required(value, option)));
  if (!fs.existsSync(file) || !fs.statSync(file).isFile()) {
    throw new Error(`${what} is not a regular file: ${file}`);
  }
  return file;
}

// <dir>/signed/<name>.json: where sign-package writes and push-package looks.
function signedCopy(file, out) {
  const name = path.basename(file).replace(/\.nxpackage\.(json|yaml|yml)$/, '');
  const directory = out ? path.resolve(expandHome(out)) : path.join(path.dirname(file), 'signed');
  return { directory, file: path.join(directory, `${name}.json`) };
}

function main(argv) {
  const { values, positionals } = argumentsFor(argv);
  const command = positionals[0];
  if (values.help || !command) {
    process.stdout.write(USAGE);
    return;
  }
  if (positionals.length !== 1 && command !== 'run-workflow') {
    throw new Error(`Unexpected positional argument: ${positionals[1]}`);
  }
  const root = repository(values);
  switch (command) {
    case 'doctor':
      doctor(root);
      return;
    case 'build-kernel':
      runMake(root, ['build']);
      return;
    case 'test-drivers':
      runMake(root, ['test-nxdrv']);
      return;
    case 'new-driver': {
      const project = scaffoldDriver(root, path.join(__dirname, '..', 'templates'), {
        name: required(values.name, '--name'),
        kind: required(values.kind, '--kind'),
        bus: required(values.bus, '--bus'),
        address: parseInteger(required(values.address, '--address')),
        scriptId: Number(required(values['script-id'], '--script-id')),
        version: values.version === undefined ? 1 : Number(values.version),
        resident: values.resident,
        irq: values.irq,
        language: values.lang,
      });
      console.log(`Created ${project.name} at ${project.path}`);
      console.log(`Next: edit ${project.language === 'rust' ? 'driver.rs' : 'driver.c'}, then run build-driver. Nothing was deployed.`);
      return;
    }
    case 'build-driver': {
      const project = driver(root, values);
      runMake(root, [...makeArguments(project), 'package']);
      console.log(`Package: ${project.packagePath}`);
      return;
    }
    case 'sign-driver': {
      const project = driver(root, values);
      const key = expandHome(required(values.key, '--key'));
      if (!fs.existsSync(key) || !fs.statSync(key).isFile()) {
        throw new Error(`Signing key is not a regular file: ${key}`);
      }
      runMake(root, [...makeArguments(project, key), 'sign']);
      console.log(`Manifest: ${project.manifestPath}`);
      console.log('No device upload was attempted.');
      return;
    }
    case 'list-app-parts': {
      const parts = discoverParts(root);
      console.log('GUI templates (--template):');
      for (const entry of parts.templates) {
        console.log(`  ${entry.name}${entry.slots.length ? `  (${entry.slots.join(', ')})` : ''}`);
      }
      console.log('Python libraries (--lib):');
      console.log(`  ${parts.libraries.map((entry) => entry.name).join(' ')}`);
      console.log('Agent skills (--skill):');
      for (const entry of parts.skills) {
        console.log(`  ${entry.name}${entry.description ? `  ${entry.description}` : ''}`);
      }
      return;
    }
    case 'new-app': {
      const project = scaffoldApp(root, discoverParts(root), {
        name: required(values.name, '--name'),
        task: required(values.task, '--task'),
        template: values.template || '',
        layers: values.layer || [],
        libraries: values.lib || [],
        skills: values.skill || [],
      });
      console.log(`Created ${project.name} at ${project.path}`);
      console.log(`Next: ${project.prompt}`);
      console.log('Nothing was deployed.');
      return;
    }
    case 'check-app': {
      const name = required(values.name, '--name');
      const problems = checkApp(root, discoverParts(root), name, pythonExecutable(root, ''));
      if (problems.length) {
        for (const problem of problems) {
          console.error(`check-app: ${problem}`);
        }
        throw new Error(`${name}: ${problems.length} problem${problems.length === 1 ? '' : 's'} found.`);
      }
      console.log(`check-app: ${name} passed (placeholders, syntax, NXUI documents, imports, app.profile). Not run on a device.`);
      return;
    }
    case 'new-app-profile': {
      const app = pyApp(root, required(values.name, '--name'));
      console.log(`Created ${writeProfile(app)}`);
      console.log('Next: set the rules (docs/development/app-profile.md), then run check-app. Nothing was deployed.');
      return;
    }
    case 'add-app-main': {
      const app = pyApp(root, required(values.name, '--name'));
      const added = addMain(root, app, required(values.module, '--module'), values['on-end'], pythonExecutable(root, ''));
      console.log(`${added.created ? 'Created' : 'Kept'} ${added.file} and named it in ${app.profile}`);
      console.log('main.py runs first and must end: move its window loop into a main. Then run check-app. Nothing was deployed.');
      return;
    }
    case 'sign-app': {
      const app = pyApp(root, required(values.name, '--name'));
      const args = signArguments(root, app, {
        key: regularFile(values.key, '--key', 'Signing key'),
        mldsaKey: regularFile(values['mldsa-key'], '--mldsa-key', 'ML-DSA signing key'),
        scriptId: required(values['script-id'], '--script-id'),
        version: required(values.version, '--version'),
        caps: required(values.caps, '--caps'),
      });
      fs.mkdirSync(path.dirname(app.manifest), { recursive: true });
      const result = spawnSync(pythonExecutable(root, ''), args, { cwd: root, shell: false, stdio: 'inherit' });
      if (result.error) {
        throw result.error;
      }
      if (result.status !== 0) {
        throw new Error(`sign-app ${app.name} failed with exit status ${result.status}.`);
      }
      console.log(`Manifest: ${app.manifest}`);
      console.log('No device upload was attempted.');
      return;
    }
    case 'push-app': {
      const app = pyApp(root, required(values.name, '--name'));
      const manifest = currentManifest(root, app, pythonExecutable(root, ''));
      console.log(manifest ? `Pushing with ${manifest}` : 'Pushing without a manifest (unsigned app).');
      // 3 = uploaded, but old code files on the device block the signed app.
      if (runNxdev(root, values, pushArguments(app, manifest), [0, 3]) === 3) {
        throw new Error('Uploaded, but the signed app will not start until the files named above are removed on the device.');
      }
      console.log(`Start it on the device with: app run ${app.name}`);
      return;
    }
    case 'new-rattle-app':
    case 'prove-rattle-app':
    case 'build-rattle-app': {
      const verb = command.split('-')[0];
      const name = required(values.name, '--name');
      const project = rattleProject(root, name, verb !== 'new');
      const result = spawnSync(pythonExecutable(root, ''), rattleArguments(root, verb, project), {
        cwd: root, shell: false, stdio: 'inherit',
      });
      if (result.error) {
        throw result.error;
      }
      if (result.status !== 0) {
        throw new Error(`${command} ${name} failed with exit status ${result.status}.`);
      }
      return;
    }
    case 'new-workflow': {
      const name = required(values.name, '--name');
      const out = path.resolve(expandHome(values.out || path.join(root, 'examples', 'nxworkflows', name)));
      const args = ['workflow', 'new', name, '--out', out];
      if (values.yaml) {
        args.push('--yaml');
      }
      if (values.assistant) {
        args.push('--assistant');
      }
      runNxdev(root, {}, args);
      console.log('Next: edit the steps, then run check-workflow. Nothing was deployed.');
      return;
    }
    case 'check-workflow': {
      const args = ['workflow', 'check', workflowFile(values)];
      if (values.device) {
        args.push('--device');
      }
      runNxdev(root, values.device ? values : {}, args);
      return;
    }
    case 'push-workflow':
      runNxdev(root, values, ['workflow', 'push', workflowFile(values)]);
      return;
    case 'run-workflow': {
      const name = required(values.name, '--name');
      const parameters = positionals.slice(1);
      const stray = parameters.find((parameter) => !/^[A-Za-z0-9_][A-Za-z0-9_-]*=/.test(parameter));
      if (stray !== undefined) {
        throw new Error(`Workflow inputs are written key=value: ${stray}`);
      }
      runNxdev(root, values, ['workflow', 'run', name, ...parameters]);
      return;
    }
    case 'new-package': {
      const name = required(values.name, '--name');
      const out = path.resolve(expandHome(values.out || path.join(root, 'examples', 'nxpackages', name)));
      const args = ['package', 'new', name, '--out', out];
      if (values.yaml) {
        args.push('--yaml');
      }
      runNxdev(root, {}, args);
      console.log('Next: edit the manifest, then run check-package. Nothing was deployed.');
      return;
    }
    case 'check-package': {
      const args = ['package', 'check', regularFile(values.file, '--file', 'Package file')];
      if (values.device) {
        args.push('--device');
      }
      runNxdev(root, values.device ? values : {}, args);
      return;
    }
    case 'sign-package': {
      const file = regularFile(values.file, '--file', 'Package file');
      const args = ['package', 'sign', file,
        '--key', regularFile(values.key, '--key', 'Signing key'),
        '--out', signedCopy(file, values.out).directory];
      if (values['mldsa-key']) {
        args.push('--mldsa-key', regularFile(values['mldsa-key'], '--mldsa-key', 'ML-DSA signing key'));
      }
      if (values['allow-classical']) {
        args.push('--allow-classical');
      }
      runNxdev(root, {}, args);
      console.log('No device upload was attempted.');
      return;
    }
    case 'push-package': {
      const file = regularFile(values.file, '--file', 'Package file');
      const args = ['package', 'push', file];
      const signed = values.signed
        ? regularFile(values.signed, '--signed', 'Signed package')
        : signedCopy(file).file;
      if (values.signed || fs.existsSync(signed)) {
        args.push('--signed', signed);
      }
      // 3 = uploaded, an Admin still has to confirm on the device.
      runNxdev(root, values, args, [0, 3]);
      return;
    }
    default:
      throw new Error(`Unknown command: ${command}\n\n${USAGE}`);
  }
}

if (require.main === module) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(`nexusai-os: ${error.message}`);
    process.exitCode = 1;
  }
}

module.exports = { executable, main };
