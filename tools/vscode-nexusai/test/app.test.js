'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const { spawnSync } = require('node:child_process');
const {
  appBrief,
  checkApp,
  importedModules,
  renderTemplate,
  discoverParts,
  scaffoldApp,
  templateSlots,
  validateAppOptions,
} = require('../src/app');

const REPO = path.join(__dirname, '..', '..', '..');
const CLI = path.join(__dirname, '..', 'src', 'cli.js');

function fixtureRoot(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-app-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const write = (file, text) => {
    fs.mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
    fs.writeFileSync(path.join(root, file), text);
  };
  write('assets/gui_templates/counter.py', "import ui\n_PATH = '{{save_path}}'\n# {{title}} {{title}}\n");
  write('assets/gui_templates/defaults.json', JSON.stringify({
    counter: { save_path: { kind: 'path', text: '/var/counter.txt' }, title: { kind: 'text', text: 'Counter' } },
  }));
  write('assets/gui_templates/bare.py', 'import ui\n# {{title}}\n');
  // What cli.js needs to accept the fixture as a repository root.
  write('Makefile', 'build:\n');
  write('Cargo.toml', '[package]\n');
  write('tools/nxdev.py', '# fixture\n');
  write('assets/gui_templates/notes.txt', 'not a template');
  write('docs/python_api/README.md', '# index');
  write('docs/python_api/barcode.md', '# barcode');
  write('docs/python_api/ui.md', '# ui');
  write('.agents/nexusai/skills/daily-check/SKILL.md', '---\nname: daily-check\ndescription: Routine self-check\n---\n');
  write('.agents/nexusai/skills/empty/notes.md', 'no SKILL.md here');
  return root;
}

test('parts are read from the repository, not from a list in the extension', (t) => {
  const parts = discoverParts(fixtureRoot(t));
  assert.deepEqual(parts.templates.map((entry) => [entry.name, entry.slots]), [
    ['bare', ['title']],
    ['counter', ['save_path', 'title']],
  ]);
  assert.deepEqual(parts.libraries.map((entry) => entry.name), ['barcode', 'ui']);
  assert.deepEqual(parts.skills, [{ name: 'daily-check', description: 'Routine self-check' }]);
  assert.deepEqual(templateSlots('{{a}} {{b}} {{a}} {{ Not }}'), ['a', 'b']);
});

test('the real repository offers templates, libraries and skills', () => {
  const parts = discoverParts(REPO);
  assert.ok(parts.templates.some((entry) => entry.name === 'badge'));
  assert.ok(parts.libraries.some((entry) => entry.name === 'ui'));
  assert.ok(!parts.libraries.some((entry) => entry.name === 'README'));
  assert.ok(parts.skills.some((entry) => entry.name === 'daily-check'));
});

test('an app project carries the template, the brief and the assistant rules', (t) => {
  const root = fixtureRoot(t);
  const project = scaffoldApp(root, discoverParts(root), {
    name: 'car-count',
    task: '  count cars\n passing by ',
    template: 'counter',
    libraries: ['ui', 'barcode'],
    skills: ['daily-check'],
  });
  const read = (file) => fs.readFileSync(path.join(project.path, file), 'utf8');
  assert.equal(project.path, path.join(root, 'examples', 'nxtools', 'car-count'));
  // The template at the kernel's defaults, with the file inside the sandbox.
  assert.equal(read('main.py'), "import ui\n_PATH = '/sandbox/car-count/counter.txt'\n# Counter Counter\n");
  const brief = read('APP_BRIEF.md');
  assert.match(brief, /## Task\n\ncount cars passing by\n/);
  assert.match(brief, /- `save_path` = `\/sandbox\/car-count\/counter\.txt`\n- `title` = `Counter`/);
  assert.match(brief, /cli\.js check-app --name car-count/);
  assert.match(brief, /- `barcode`: `docs\/python_api\/barcode\.md`/);
  assert.match(brief, /`agent skill run daily-check`: Routine self-check/);
  assert.match(brief, /tool push car-count examples\/nxtools\/car-count\/ --run/);
  assert.match(read('AGENTS.md'), /\/sandbox\/car-count\//);
  assert.match(read('CLAUDE.md'), /AGENTS\.md/);
  assert.equal(read('.github/copilot-instructions.md'), read('AGENTS.md'));
  assert.deepEqual(JSON.parse(read('nexusai-app.json')), {
    name: 'car-count',
    task: 'count cars passing by',
    template: 'counter',
    libraries: ['ui', 'barcode'],
    skills: ['daily-check'],
  });
  assert.equal(
    project.prompt,
    'Read examples/nxtools/car-count/AGENTS.md and examples/nxtools/car-count/APP_BRIEF.md, then change examples/nxtools/car-count/main.py to do the task and run the check the brief names.',
  );
  assert.throws(
    () => scaffoldApp(root, discoverParts(root), { name: 'car-count', task: 'again' }),
    /already exists/,
  );
});

test('an app with no template starts from its imports', (t) => {
  const root = fixtureRoot(t);
  const project = scaffoldApp(root, discoverParts(root), { name: 'bare', task: 'show a code', libraries: ['barcode'] });
  assert.equal(fs.readFileSync(path.join(project.path, 'main.py'), 'utf8'), '# bare: show a code\nimport barcode\n');
  assert.match(appBrief(validateAppOptions(discoverParts(root), { name: 'bare', task: 'x' })), /None chosen\./);
});

test('unknown parts and bad names are refused before anything is written', (t) => {
  const root = fixtureRoot(t);
  const parts = discoverParts(root);
  const base = { name: 'ok', task: 'do it' };
  assert.throws(() => validateAppOptions(parts, { ...base, name: '../x' }), /App name/);
  assert.throws(() => validateAppOptions(parts, { ...base, task: '  ' }), /what the app should do/);
  assert.throws(() => validateAppOptions(parts, { ...base, task: 'x'.repeat(601) }), /longer than/);
  assert.throws(() => validateAppOptions(parts, { ...base, template: 'snake' }), /Unknown GUI template/);
  assert.throws(() => validateAppOptions(parts, { ...base, libraries: ['os'] }), /Unknown librarie/);
  assert.throws(() => validateAppOptions(parts, { ...base, skills: ['x'] }), /Unknown skill/);
  assert.throws(() => validateAppOptions(parts, { ...base, libraries: ['ui', 'ui'] }), /listed twice/);
  assert.ok(!fs.existsSync(path.join(root, 'examples')));
});

test('every real template renders with no placeholder left and valid syntax', () => {
  const parts = discoverParts(REPO);
  assert.ok(parts.templates.length >= 25);
  for (const template of parts.templates) {
    const source = renderTemplate(template, 'demo');
    assert.ok(!source.includes('{{'), `${template.name} keeps a placeholder`);
    assert.ok(!/['"]\/sandbox\/demo\/['"]/.test(source), `${template.name} saves to a directory`);
    assert.ok(!/['"]\/var\//.test(source) || !template.slots.includes('save_path'),
      `${template.name} still saves outside its sandbox`);
    const result = spawnSync('python3', ['-I', '-c', 'import ast,sys; ast.parse(sys.stdin.read())'],
      { input: source, encoding: 'utf8' });
    assert.equal(result.status, 0, `${template.name}: ${result.stderr}`);
  }
});

test('the check finds placeholders, syntax errors and imports outside the brief', (t) => {
  const root = fixtureRoot(t);
  const parts = discoverParts(root);
  const project = scaffoldApp(root, parts, { name: 'gate', task: 'x', template: 'counter', libraries: ['barcode'] });
  const main = path.join(project.path, 'main.py');
  assert.deepEqual(checkApp(root, parts, 'gate', 'python3'), []);
  fs.writeFileSync(path.join(project.path, 'helper.py'), 'VALUE = 1\n');
  fs.writeFileSync(main, 'import ui, barcode\nimport helper\nfrom json import dumps\n');
  assert.deepEqual(checkApp(root, parts, 'gate', 'python3'), []);
  fs.writeFileSync(main, "import ui\nimport requests\nimport numpy\nx = '{{title}}'\n");
  // ui is documented in the fixture but numpy and requests are not.
  assert.deepEqual(checkApp(root, parts, 'gate', 'python3'), [
    'main.py:4: placeholder {{title}} was not replaced',
    'main.py imports requests, which has no reference page under docs/python_api/',
    'main.py imports numpy, which has no reference page under docs/python_api/',
  ]);
  fs.writeFileSync(path.join(root, 'docs/python_api/numpy.md'), '# numpy');
  fs.writeFileSync(main, 'import numpy\ndef broken(:\n');
  const problems = checkApp(root, discoverParts(root), 'gate', 'python3');
  assert.match(problems[0], /imports numpy, which the brief does not list/);
  assert.match(problems[1], /^main\.py:2: /);
  assert.deepEqual(checkApp(root, parts, 'gate', ''), [
    'main.py imports numpy, which has no reference page under docs/python_api/',
    'no Python interpreter was found for the syntax check',
  ]);
  assert.throws(() => checkApp(root, parts, 'absent', 'python3'), /No app project/);
  assert.deepEqual(importedModules('import a.b, c\nfrom d.e import f\n  import g\n# import h\nx = "import i"\n'), ['a', 'c', 'd', 'g']);
});

test('a template slot with no recorded default is reported, not hidden', (t) => {
  const root = fixtureRoot(t);
  const parts = discoverParts(root);
  const project = scaffoldApp(root, parts, { name: 'gap', task: 'x', template: 'bare' });
  assert.match(fs.readFileSync(path.join(project.path, 'APP_BRIEF.md'), 'utf8'), /still a `\{\{title\}\}` placeholder/);
  assert.deepEqual(checkApp(root, parts, 'gap', 'python3'), ['main.py:2: placeholder {{title}} was not replaced']);
});

test('the CLI lists the parts, creates a project and checks it', (t) => {
  const root = fixtureRoot(t);
  const run = (...args) => spawnSync(process.execPath, [CLI, ...args, '--root', root], { encoding: 'utf8' });
  const parts = run('list-app-parts');
  assert.equal(parts.status, 0, parts.stderr);
  assert.match(parts.stdout, /counter {2}\(save_path, title\)/);
  assert.match(parts.stdout, /daily-check {2}Routine self-check/);
  const made = run('new-app', '--name', 'cli-app', '--task', 'count things', '--template', 'counter',
    '--lib', 'ui', '--lib', 'barcode', '--skill', 'daily-check');
  assert.equal(made.status, 0, made.stderr);
  assert.match(made.stdout, /Nothing was deployed\./);
  assert.deepEqual(JSON.parse(fs.readFileSync(path.join(root, 'examples/nxtools/cli-app/nexusai-app.json'), 'utf8')).libraries, ['ui', 'barcode']);
  const ok = run('check-app', '--name', 'cli-app');
  assert.equal(ok.status, 0, ok.stderr);
  assert.match(ok.stdout, /Not run on a device/);
  fs.appendFileSync(path.join(root, 'examples/nxtools/cli-app/main.py'), 'import socket\n');
  const bad = run('check-app', '--name', 'cli-app');
  assert.notEqual(bad.status, 0);
  assert.match(bad.stderr, /imports socket/);
  assert.notEqual(run('new-app', '--name', 'cli-app', '--task', 'again').status, 0);
  assert.notEqual(run('new-app', '--name', 'x', '--task', 'y', '--template', 'snake').status, 0);
});

test('NXUI documents in ui.load are checked with the device parser mirror', () => {
  const parts = discoverParts(REPO);
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-app-nxui-'));
  try {
    // Destination in a scratch root, checker from the real repository.
    fs.mkdirSync(path.join(root, 'tools'));
    fs.copyFileSync(path.join(REPO, 'tools', 'nxui_check.py'), path.join(root, 'tools', 'nxui_check.py'));
    for (const template of parts.templates) {
      const name = `t-${template.name.replace(/_/g, '-')}`;
      scaffoldApp(root, parts, { name, task: 'x', template: template.name });
      assert.deepEqual(checkApp(root, parts, name, 'python3'), [], template.name);
    }
    const main = path.join(root, 'examples', 'nxtools', 't-alert-box', 'main.py');
    fs.writeFileSync(main, "import ui\napp = ui.load(r\'\'\'\nwindow \"Door\"\n  blinker \"no such widget\"\n\'\'\')\napp.run()\n");
    const problems = checkApp(root, parts, 't-alert-box', 'python3');
    assert.equal(problems.length, 1);
    assert.match(problems[0], /^main\.py:4: NXUI /);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('a Vision overlay app carries the medical rules in all three assistant files and the check rejects a bad ai=', (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'nexusai-app-vision-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  fs.mkdirSync(path.join(root, 'tools'));
  fs.copyFileSync(path.join(REPO, 'tools', 'nxui_check.py'), path.join(root, 'tools', 'nxui_check.py'));
  const skill = path.join('.agents', 'skills', 'nexusai-vision-gui', 'SKILL.md');
  fs.mkdirSync(path.dirname(path.join(root, skill)), { recursive: true });
  fs.copyFileSync(path.join(REPO, skill), path.join(root, skill));
  const parts = discoverParts(REPO);
  const project = scaffoldApp(root, parts, {
    name: 'vis', task: 'show boxes', template: 'vision_overlay', layers: ['det', 'txt'],
  });
  const read = (file) => fs.readFileSync(path.join(project.path, file), 'utf8');
  assert.equal(read('CLAUDE.md'), read('AGENTS.md'));
  assert.equal(read('.github/copilot-instructions.md'), read('AGENTS.md'));
  for (const phrase of [/2 frame periods/, /500 ms/, /AI PAUSED/, /NO PICTURE/, /Generated text/,
    /Never log it/, /cannot start, stop or configure detection/, /check-app/]) {
    assert.match(read('AGENTS.md'), phrase);
  }
  assert.match(read('main.py'), /_D = \{'det': '1', 'seg': '0', 'txt': '1',/);
  assert.deepEqual(JSON.parse(read('nexusai-app.json')).layers, ['det', 'txt']);
  assert.deepEqual(checkApp(root, parts, 'vis', 'python3'), []);
  const doc = (ai) => `import ui\napp = ui.load('''\nwindow "V"\n  video #p src=detect ai="${ai}"\n''')\napp.run()\n`;
  fs.writeFileSync(path.join(project.path, 'main.py'), doc('det,seg'));
  assert.deepEqual(checkApp(root, parts, 'vis', 'python3'), []);
  fs.writeFileSync(path.join(project.path, 'main.py'), doc('det,boxes'));
  const problems = checkApp(root, parts, 'vis', 'python3');
  assert.equal(problems.length, 1);
  assert.match(problems[0], /^main\.py:4: NXUI ai-task/);
  // A bare document string and a .nxui file are checked too.
  fs.writeFileSync(path.join(project.path, 'main.py'), 'DOC = """window "V"\n  video #p ai=txt mask=0.4\n"""\n');
  assert.match(checkApp(root, parts, 'vis', 'python3')[0], /^main\.py:\d+: NXUI ai-mask/);
  fs.writeFileSync(path.join(project.path, 'main.py'), 'x = 1\n');
  fs.writeFileSync(path.join(project.path, 'v.nxui'), 'window "V"\n  video #p ai=bogus\n');
  assert.match(checkApp(root, parts, 'vis', 'python3')[0], /^v\.nxui:\d+: NXUI ai-task/);
  assert.throws(() => validateAppOptions(parts, { name: 'x', task: 'y', template: 'counter', layers: ['det'] }), /only to the vision_overlay/);
  assert.throws(() => validateAppOptions(parts, { name: 'x', task: 'y', template: 'vision_overlay', layers: ['rgb'] }), /Unknown AI layer/);
});
