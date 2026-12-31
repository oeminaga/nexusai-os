'use strict';

// "New App": assemble a MicroPython app project from the parts the
// repository already ships and hand it to the AI coding agent in the editor.
//
// Nothing here is a second catalog.  The parts are read from where the
// device data lives, so a template, library page or skill added to the
// repository shows up without a change to this file:
//
//   GUI templates   assets/gui_templates/<name>.py         ({{slot}} source)
//                   assets/gui_templates/defaults.json     (each slot's default
//                   as the kernel writes it; pinned to the kernel registry by
//                   the host test `template_defaults_file_matches_the_registry`)
//   libraries       docs/python_api/<module>.md            (reference page)
//   skills          .agents/nexusai/skills/<name>/SKILL.md (agent skill)
//
// The extension writes no app logic itself.  `main.py` starts as the chosen
// template with every slot at its default (the window the device itself
// would open, so the project runs before anyone edits it); the brief and
// the rules (`APP_BRIEF.md`, `AGENTS.md`, `CLAUDE.md`) tell the coder what to
// change.  `checkApp` is the gate the coder and the developer run before a
// deploy with `nxdev tool push`.

const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { profileMains, profileProblem } = require('./pyapp');

const APP_NAME = /^[a-z0-9_-]{1,24}$/;
const PART_NAME = /^[a-z0-9_-]{1,32}$/;
const TASK_MAX = 600;
// Reference pages that are not importable modules.
// The vision overlay template (2026-12-09): its apps carry the medical
// timing rules of the skill below in every assistant instruction file.
const VISION_TEMPLATE = 'vision_overlay';
const VISION_LAYERS = ['det', 'seg', 'txt'];
const VISION_SKILL = path.join('.agents', 'skills', 'nexusai-vision-gui', 'SKILL.md');
const NOT_LIBRARIES = new Set(['README', 'examples_demos', 'stdlib']);

function listing(directory) {
  try {
    return fs.readdirSync(directory, { withFileTypes: true });
  } catch {
    return [];
  }
}

function firstLine(file, pattern) {
  let text;
  try {
    text = fs.readFileSync(file, 'utf8');
  } catch {
    return '';
  }
  for (const line of text.split('\n')) {
    const match = pattern.exec(line);
    if (match) {
      return match[1].trim();
    }
  }
  return '';
}

function templateSlots(source) {
  const slots = [];
  for (const match of source.matchAll(/\{\{([a-z0-9_]+)\}\}/g)) {
    if (!slots.includes(match[1])) {
      slots.push(match[1]);
    }
  }
  return slots;
}

function templateDefaults(directory) {
  try {
    const parsed = JSON.parse(fs.readFileSync(path.join(directory, 'defaults.json'), 'utf8'));
    return parsed && typeof parsed === 'object' ? parsed : {};
  } catch {
    return {};
  }
}

function discoverTemplates(root) {
  const directory = path.join(root, 'assets', 'gui_templates');
  const defaults = templateDefaults(directory);
  return listing(directory)
    .filter((entry) => entry.isFile() && entry.name.endsWith('.py'))
    .map((entry) => {
      const name = entry.name.slice(0, -3);
      const file = path.join(directory, entry.name);
      const source = fs.readFileSync(file, 'utf8');
      return { name, file, source, slots: templateSlots(source), defaults: defaults[name] || {} };
    })
    .filter((template) => PART_NAME.test(template.name))
    .sort((a, b) => a.name.localeCompare(b.name));
}

function discoverLibraries(root) {
  const directory = path.join(root, 'docs', 'python_api');
  return listing(directory)
    .filter((entry) => entry.isFile() && entry.name.endsWith('.md'))
    .map((entry) => entry.name.slice(0, -3))
    .filter((name) => !NOT_LIBRARIES.has(name) && PART_NAME.test(name))
    .sort()
    .map((name) => ({ name, doc: `docs/python_api/${name}.md` }));
}

function discoverSkills(root) {
  const directory = path.join(root, '.agents', 'nexusai', 'skills');
  return listing(directory)
    .filter((entry) => entry.isDirectory() && PART_NAME.test(entry.name))
    .map((entry) => ({
      name: entry.name,
      description: firstLine(path.join(directory, entry.name, 'SKILL.md'), /^description:\s*(.+)$/),
    }))
    .filter((skill) => fs.existsSync(path.join(directory, skill.name, 'SKILL.md')))
    .sort((a, b) => a.name.localeCompare(b.name));
}

function discoverParts(root) {
  return {
    templates: discoverTemplates(root),
    libraries: discoverLibraries(root),
    skills: discoverSkills(root),
    // Where the parts were read: the vision rules are read from there too.
    root,
  };
}

function uniqueNames(values, label) {
  const names = Array.isArray(values) ? values : [];
  if (new Set(names).size !== names.length) {
    throw new Error(`${label} are listed twice.`);
  }
  return names;
}

function validateAppOptions(parts, options) {
  if (!APP_NAME.test(options.name || '')) {
    throw new Error('App name must match [a-z0-9_-]{1,24}.');
  }
  const task = String(options.task || '').replace(/\s+/g, ' ').trim();
  if (!task) {
    throw new Error('Say what the app should do.');
  }
  if (task.length > TASK_MAX) {
    throw new Error(`The description is longer than ${TASK_MAX} characters.`);
  }
  let template = null;
  if (options.template) {
    template = parts.templates.find((entry) => entry.name === options.template);
    if (!template) {
      throw new Error(`Unknown GUI template: ${options.template}`);
    }
  }
  const pick = (names, known, label) => uniqueNames(names, label).map((name) => {
    const found = known.find((entry) => entry.name === name);
    if (!found) {
      throw new Error(`Unknown ${label.toLowerCase().replace(/s$/, '')}: ${name}`);
    }
    return found;
  });
  const layers = uniqueNames(options.layers, 'Layers');
  for (const layer of layers) {
    if (!VISION_LAYERS.includes(layer)) {
      throw new Error(`Unknown AI layer: ${layer} (use det, seg or txt).`);
    }
  }
  if (layers.length && !(template && template.name === VISION_TEMPLATE)) {
    throw new Error(`Layers apply only to the ${VISION_TEMPLATE} template.`);
  }
  return {
    name: options.name,
    task,
    template,
    layers,
    libraries: pick(options.libraries, parts.libraries, 'Libraries'),
    skills: pick(options.skills, parts.skills, 'Skills'),
  };
}

function directoryOf(name) {
  return `examples/nxtools/${name}`;
}

// A template's file default is `/var/<file>.txt`; the app runs as a sandboxed
// tool, so its files belong in its own directory.
function sandboxPath(appName, text) {
  // An empty default means "do not save" (badge): keep it that way.
  if (!text) {
    return text;
  }
  const file = text.slice(text.lastIndexOf('/') + 1);
  return `/sandbox/${appName}/${file}`;
}

// Plain substitution of the kernel's own default texts: the same bytes
// `gui_templates::render_default` produces, apart from the file paths.  A
// slot with no recorded default keeps its placeholder, which `checkApp`
// then reports.
function renderTemplate(template, appName) {
  return template.source.replace(/\{\{([a-z0-9_]+)\}\}/g, (placeholder, slot) => {
    const entry = template.defaults[slot];
    if (!entry || typeof entry.text !== 'string') {
      return placeholder;
    }
    return entry.kind === 'path' ? sandboxPath(appName, entry.text) : entry.text;
  });
}

function startingSource(app) {
  if (app.template) {
    const source = renderTemplate(app.template, app.name);
    if (app.template.name !== VISION_TEMPLATE || !app.layers.length) {
      return source;
    }
    // Layer switches: the template's own default table, nothing else.
    const on = (layer) => (app.layers.includes(layer) ? '1' : '0');
    const table = "_D = {'det': '1', 'seg': '0', 'txt': '0',";
    if (!source.includes(table)) {
      throw new Error(`${VISION_TEMPLATE}: the layer defaults were not found in the template.`);
    }
    return source.replace(table, `_D = {'det': '${on('det')}', 'seg': '${on('seg')}', 'txt': '${on('txt')}',`);
  }
  const imports = app.libraries.map((library) => `import ${library.name}\n`).join('');
  return `# ${app.name}: ${app.task}\n${imports}`;
}

function bullet(items, render, none) {
  return items.length ? items.map((item) => `- ${render(item)}\n`).join('') : `${none}\n`;
}

function appBrief(app) {
  const directory = directoryOf(app.name);
  const slotLine = (slot) => {
    const entry = app.template.defaults[slot];
    if (!entry) {
      return `\`${slot}\` (still a \`{{${slot}}}\` placeholder: replace it)`;
    }
    const value = entry.kind === 'path' ? sandboxPath(app.name, entry.text) : entry.text;
    return `\`${slot}\` = \`${value}\``;
  };
  const template = app.template
    ? `\`main.py\` starts as the builtin GUI template \`${app.template.name}\` ` +
      `(\`assets/gui_templates/${app.template.name}.py\`) with every value at its default, so it already opens a window. ` +
      'Change the values and the code to do the task.\n' +
      (app.template.slots.length
        ? `\nValues the template was filled with:\n\n${bullet(app.template.slots, slotLine, '')}`
        : '')
    : 'No GUI template was chosen. `main.py` holds only the imports.\n';
  return `# ${app.name}\n\n` +
    `## Task\n\n${app.task}\n\n` +
    `## Starting point\n\n${template}\n` +
    '## Libraries\n\n' +
    'Device Python is MicroPython with the NexusAI shims. Import only these, plus what the template already imports; read the reference page before using a module.\n\n' +
    bullet(app.libraries, (library) => `\`${library.name}\`: \`${library.doc}\``, 'None chosen.') +
    '\n## Agent skills\n\n' +
    'Skills run on the device through the agent, not from `main.py`. Use them to check the device after a deploy:\n\n' +
    bullet(
      app.skills,
      (skill) => `\`agent skill run ${skill.name}\`${skill.description ? `: ${skill.description}` : ''}`,
      'None chosen.',
    ) +
    '\n## Check\n\n' +
    'Run this after every edit and before a deploy. It refuses a leftover placeholder, a syntax error and an import the brief does not list:\n\n' +
    '```bash\n' +
    `node tools/vscode-nexusai/src/cli.js check-app --name ${app.name}\n` +
    '```\n' +
    '\n## Deploy\n\n' +
    'After the developer has reviewed `main.py` and confirmed the target:\n\n' +
    '```bash\n' +
    `python3 tools/nxdev.py tool push ${app.name} ${directory}/ --run\n` +
    '```\n';
}

function appAgentRules(app) {
  return `# ${app.name}: NexusAI OS app project\n\n` +
    'This directory holds one MicroPython app for NexusAI OS. It was assembled\n' +
    'in the editor from a GUI template, libraries and agent skills; the\n' +
    'assembly is in `APP_BRIEF.md`.\n\n' +
    'Instructions for an AI coding assistant working here:\n\n' +
    '- Read `APP_BRIEF.md` first. Write the app in `main.py` and nowhere else\n' +
    '  unless the developer asks.\n' +
    '- The device runs MicroPython, not CPython. Use only the modules listed in\n' +
    '  the brief and read their reference page under `docs/python_api/` before\n' +
    '  calling them. Never invent a function or a widget.\n' +
    '- The built-in modules hold less than in CPython; `docs/python_api/stdlib.md`\n' +
    '  lists what is there. The host check cannot see a missing function; only a\n' +
    '  run on the device can, so run the app before you call it done.\n' +
    '- A window is an NXUI document; the reference is `docs/gui/nxui.md`. Keep\n' +
    '  the structure of the template unless the task needs something else.\n' +
    '- `main.py` must not contain a `{{slot}}` placeholder when you are done.\n' +
    `- The app runs as a sandboxed tool. Files it writes go under\n` +
    `  \`/sandbox/${app.name}/\`, where the starting \`main.py\` already points.\n` +
    '  The sandbox rules are in\n' +
    '  `docs/development/APP_DEVELOPMENT.md`.\n' +
    '- Check the app on this machine after every edit:\n\n' +
    '  ```bash\n' +
    `  node tools/vscode-nexusai/src/cli.js check-app --name ${app.name}\n` +
    '  ```\n\n' +
    '  It finds leftover placeholders, syntax errors and imports the brief does\n' +
    '  not list. It does not prove the app runs on the device. To use another\n' +
    '  documented module, add it to `libraries` in `nexusai-app.json` first.\n' +
    '- What the device does when the app closes, crashes or hangs, and the state\n' +
    '  it keeps, goes into `app.profile`: `docs/development/app-profile.md`.\n' +
    '- Work that runs beside the window can be a main of its own:\n' +
    `  \`node tools/vscode-nexusai/src/cli.js add-app-main --name ${app.name} --module <module>\`.\n` +
    '  `main.py` then only prepares; the window moves into a main too\n' +
    '  (`await app.run_async()`). They take turns on one core.\n' +
    '- `records` and `results` (patient data) work only in a signed app that an\n' +
    '  Admin approved: `docs/development/app-medical-access.md`. Never print,\n' +
    '  log or save patient data.\n' +
    '- A Bluetooth sensor: `docs/development/bluetooth-python.md`. The app may\n' +
    '  switch the radio on and pair; show the six digits to a person before\n' +
    '  `dev.confirm(True)`. A signed app needs the right `bluetooth`, and\n' +
    '  `bluetooth-manage` for the switch and pairing. Joining Wi-Fi\n' +
    '  (`docs/python_api/wlan.md`) needs `wifi`. A site\'s policy can refuse\n' +
    '  each of these: show the refusal, do not retry around it. Never put a\n' +
    '  Wi-Fi password in the source, a log or a prompt for a model.\n' +
    '- People sign in with their organisation\'s account through `sso`\n' +
    '  (`docs/python_api/sso.md`). Never build a password field for such an\n' +
    '  account, and never save or print a token.\n' +
    '- PDF, HTML, Word and PowerPoint files are read with `pdf` and `doc`.\n' +
    '  They have no OCR; say so when a page is a scan.\n' +
    '- Deploy with the command in the brief only after the developer confirmed\n' +
    '  the target host. Never use `--insecure` unless the developer asks for it\n' +
    '  on an isolated lab device, and never read or print private-key contents.\n' +
    '- Report what was checked and what was deployed. A host or QEMU result is\n' +
    '  not a physical-board result.\n';
}

// The skill body is the one source of the vision rules: the three
// instruction files carry it verbatim, the skill file carries it too.
function visionRules(root) {
  let text;
  try {
    text = fs.readFileSync(path.join(root, VISION_SKILL), 'utf8');
  } catch {
    throw new Error(`The ${VISION_TEMPLATE} template needs ${VISION_SKILL}, which was not found.`);
  }
  return text.replace(/^---\n[\s\S]*?\n---\n/, '').trim();
}

function appInstructions(app, root) {
  const rules = appAgentRules(app);
  if (!(app.template && app.template.name === VISION_TEMPLATE)) {
    return rules;
  }
  return `${rules}\n${visionRules(root)}\n`;
}

function appClaudeRules(app) {
  return `# ${app.name}\n\n` +
    'Read and follow `AGENTS.md` in this directory. It holds the rules for\n' +
    'writing, checking and deploying this app; the task is in `APP_BRIEF.md`.\n';
}

function coderPrompt(app) {
  const directory = directoryOf(app.name);
  return `Read ${directory}/AGENTS.md and ${directory}/APP_BRIEF.md, then change ${directory}/main.py to do the task and run the check the brief names.`;
}

function scaffoldApp(root, parts, input) {
  const app = validateAppOptions(parts, input);
  const destination = path.join(root, 'examples', 'nxtools', app.name);
  if (fs.existsSync(destination)) {
    throw new Error(`App project already exists: ${destination}`);
  }
  const metadata = {
    name: app.name,
    task: app.task,
    template: app.template ? app.template.name : null,
    libraries: app.libraries.map((library) => library.name),
    skills: app.skills.map((skill) => skill.name),
  };
  const vision = Boolean(app.template && app.template.name === VISION_TEMPLATE);
  if (vision) {
    metadata.layers = app.layers.length ? app.layers : ['det'];
  }
  const instructions = appInstructions(app, parts.root);
  const files = {
    'main.py': startingSource(app),
    'APP_BRIEF.md': appBrief(app),
    'AGENTS.md': instructions,
    // A vision app carries the full text in all three files (the same
    // words for Claude Code, Codex and Copilot); other apps keep the pointer.
    'CLAUDE.md': vision ? instructions : appClaudeRules(app),
    '.github/copilot-instructions.md': instructions,
    'nexusai-app.json': `${JSON.stringify(metadata, null, 2)}\n`,
  };
  fs.mkdirSync(path.dirname(destination), { recursive: true });
  let created = false;
  try {
    fs.mkdirSync(destination, { recursive: false });
    created = true;
    for (const [file, content] of Object.entries(files)) {
      fs.mkdirSync(path.dirname(path.join(destination, file)), { recursive: true });
      fs.writeFileSync(path.join(destination, file), content, { flag: 'wx' });
    }
  } catch (error) {
    if (created) {
      fs.rmSync(destination, { recursive: true, force: true });
    }
    throw error;
  }
  return { ...metadata, path: destination, prompt: coderPrompt(app) };
}

// Modules the device interpreter has without a reference page of their own.
const BUILTIN_MODULES = new Set([
  '_os', '_gui', 'array', 'binascii', 'collections', 'gc', 'io', 'json', 'math', 'random', 're', 'struct', 'sys',
]);

function importedModules(source) {
  const modules = [];
  for (const line of source.split('\n')) {
    const match = /^\s*(?:import\s+([A-Za-z_][\w.]*(?:\s*,\s*[A-Za-z_][\w.]*)*)|from\s+([A-Za-z_][\w.]*)\s+import\b)/.exec(line);
    if (!match) {
      continue;
    }
    for (const name of (match[1] || match[2]).split(',')) {
      const top = name.trim().split('.')[0];
      if (top && !modules.includes(top)) {
        modules.push(top);
      }
    }
  }
  return modules;
}

// The gate before a deploy.  Returns the list of problems (empty = pass).
// `python` is the interpreter used for the syntax check; with none the
// check says so instead of passing silently.
function checkApp(root, parts, name, python) {
  if (!APP_NAME.test(name || '')) {
    throw new Error('App name must match [a-z0-9_-]{1,24}.');
  }
  const directory = path.join(root, 'examples', 'nxtools', name);
  const mainFile = path.join(directory, 'main.py');
  if (!fs.existsSync(mainFile)) {
    throw new Error(`No app project at ${directory} (main.py is missing).`);
  }
  let metadata;
  try {
    metadata = JSON.parse(fs.readFileSync(path.join(directory, 'nexusai-app.json'), 'utf8'));
  } catch {
    throw new Error(`${directory}/nexusai-app.json is missing or not JSON.`);
  }
  const problems = [];
  const template = parts.templates.find((entry) => entry.name === metadata.template);
  const allowed = new Set([
    ...BUILTIN_MODULES,
    ...(Array.isArray(metadata.libraries) ? metadata.libraries : []),
    ...(template ? importedModules(template.source) : []),
  ]);
  const documented = new Set(parts.libraries.map((library) => library.name));
  const local = new Set(listing(directory)
    .filter((entry) => entry.isFile() && entry.name.endsWith('.py'))
    .map((entry) => entry.name.slice(0, -3)));
  // main.py and the file of every `main` line in app.profile; a line without
  // a file is named by the profile check below.
  const mains = [...new Set(profileMains(directory))].filter((module) => local.has(module));
  const files = ['main.py', ...mains.map((module) => `${module}.py`)];
  for (const file of files) {
    const source = fs.readFileSync(path.join(directory, file), 'utf8');
    source.split('\n').forEach((line, index) => {
      const slot = /\{\{[a-z0-9_]+\}\}/.exec(line);
      if (slot) {
        problems.push(`${file}:${index + 1}: placeholder ${slot[0]} was not replaced`);
      }
    });
    for (const module of importedModules(source)) {
      // Several mains cannot be written without asyncio.
      if (allowed.has(module) || local.has(module) || (module === 'asyncio' && mains.length)) {
        continue;
      }
      problems.push(documented.has(module)
        ? `${file} imports ${module}, which the brief does not list: add it to "libraries" in nexusai-app.json`
        : `${file} imports ${module}, which has no reference page under docs/python_api/`);
    }
  }
  if (!python) {
    problems.push('no Python interpreter was found for the syntax check');
  } else {
    // -I: isolated mode, so nothing in the project directory is imported.
    // The NXUI documents in `ui.load('...')` are checked with the
    // repository's host mirror of the device parser when it is there.
    const nxui = path.join(root, 'tools', 'nxui_check.py');
    for (const file of files) {
      const args = ['-I', path.join(__dirname, 'app_check.py'), path.join(directory, file)];
      if (fs.existsSync(nxui)) {
        args.push(nxui);
      }
      if (file !== 'main.py') {
        args.push('--entry');
      } else if (mains.length) {
        args.push('--setup');
      }
      const result = spawnSync(python, args, { encoding: 'utf8' });
      if (result.error) {
        problems.push(`the syntax check could not run: ${result.error.message}`);
      } else if (result.status !== 0) {
        const lines = (result.stdout || '').trim().split('\n').filter(Boolean);
        problems.push(...(lines.length ? lines : [(result.stderr || 'the syntax check failed').trim()]));
      }
    }
    const profile = profileProblem(root, directory, python);
    if (profile) {
      problems.push(profile);
    }
  }
  return problems;
}

module.exports = {
  APP_NAME,
  checkApp,
  importedModules,
  renderTemplate,
  appBrief,
  coderPrompt,
  discoverParts,
  scaffoldApp,
  templateSlots,
  validateAppOptions,
};
