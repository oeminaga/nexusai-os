'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const ROOT = path.resolve(__dirname, '..', '..', '..');
const CANONICAL = path.join(ROOT, '.agents', 'skills', 'nexusai-os-dev', 'SKILL.md');
const CLAUDE = path.join(ROOT, '.claude', 'skills', 'nexusai-os-dev', 'SKILL.md');
const KIMI = path.join(ROOT, 'integrations', 'kimi-code', 'nexusai-os');

function frontmatter(file, nameRequired = true) {
  const text = fs.readFileSync(file, 'utf8');
  const match = /^---\n([\s\S]*?)\n---\n/.exec(text);
  assert.ok(match, `missing frontmatter: ${file}`);
  if (nameRequired) {
    assert.match(match[1], /^name:\s*\S+/m);
  }
  assert.match(match[1], /^description:\s*\S+/m);
  return text;
}

test('Codex and Kimi canonical skill is complete and has no accidental positional expansion', () => {
  const skill = frontmatter(CANONICAL);
  assert.match(skill, /^name: nexusai-os-dev$/m);
  assert.match(skill, /tools\/vscode-nexusai\/src\/cli\.js/);
  assert.match(skill, /make test-nxdrv/);
  assert.match(skill, /fully privileged kernel code/);
  assert.match(skill, /strict|host-key-checked/);
  assert.doesNotMatch(skill, /\$[0-9]/, 'Kimi expands $0..$9 inside skill bodies');
  assert.ok(fs.existsSync(path.join(path.dirname(CANONICAL), 'agents', 'openai.yaml')));
});

test('Claude Code skill delegates to the same canonical workflow', () => {
  const skill = frontmatter(CLAUDE);
  assert.match(skill, /^name: nexusai-os-dev$/m);
  assert.match(skill, /\.agents\/skills\/nexusai-os-dev\/SKILL\.md/);
  assert.match(skill, /\$ARGUMENTS/);
});

test('Kimi plugin manifest and command prompts are present and grounded', () => {
  const manifest = JSON.parse(fs.readFileSync(path.join(KIMI, 'kimi.plugin.json'), 'utf8'));
  assert.equal(manifest.name, 'nexusai-os');
  assert.equal(manifest.commands, './commands/');
  frontmatter(path.join(KIMI, 'SKILL.md'));
  const commands = ['doctor', 'new-driver', 'build', 'test', 'deploy', 'status', 'rattle', 'new-app', 'models', 'medical', 'fleet'];
  assert.deepEqual(fs.readdirSync(path.join(KIMI, 'commands')).filter((file) => file.endsWith('.md')).sort(),
    [...commands].sort().map((name) => `${name}.md`));
  for (const command of commands) {
    const text = frontmatter(path.join(KIMI, 'commands', `${command}.md`), false);
    assert.match(text, /\$ARGUMENTS/);
    assert.match(text, /nexusai-os-dev\/SKILL\.md/);
  }
  const deploy = fs.readFileSync(path.join(KIMI, 'commands', 'deploy.md'), 'utf8');
  assert.match(deploy, /strict host-key checking/);
  assert.match(deploy, /Never read or print private-key contents/);
});

test('the VS Code package exports the same CLI for assistant hosts', () => {
  const manifest = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'package.json'), 'utf8'));
  const cli = manifest.bin['nexusai-os'];
  assert.equal(cli, './src/cli.js');
  assert.ok(fs.existsSync(path.join(__dirname, '..', cli)));
});

test('the workflow skill reaches Codex, Kimi and Claude Code the same way', () => {
  const canonical = path.join(ROOT, '.agents', 'skills', 'nexusai-workflow', 'SKILL.md');
  const skill = frontmatter(canonical);
  assert.match(skill, /^name: nexusai-workflow$/m);
  assert.match(skill, /check-workflow/);
  assert.match(skill, /WF\d\d|WFnn/);
  assert.match(skill, /unverified/);
  assert.match(skill, /confirm/i);
  assert.match(skill, /never invent|Never invent/);
  assert.match(skill, /check-package/);
  assert.match(skill, /PKnn/);
  assert.match(skill, /Never ask for, store\s+or send that sign-in/);
  assert.doesNotMatch(skill, /\$[0-9]/, 'Kimi expands $0..$9 inside skill bodies');
  assert.ok(fs.existsSync(path.join(path.dirname(canonical), 'agents', 'openai.yaml')));
  const claude = frontmatter(path.join(ROOT, '.claude', 'skills', 'nexusai-workflow', 'SKILL.md'));
  assert.match(claude, /^name: nexusai-workflow$/m);
  assert.match(claude, /\.agents\/skills\/nexusai-workflow\/SKILL\.md/);
  assert.match(claude, /\$ARGUMENTS/);
  assert.match(fs.readFileSync(CANONICAL, 'utf8'), /nexusai-workflow\/SKILL\.md/);
});

test('the Rattle skill reaches Codex, Kimi and Claude Code with the same rules', () => {
  const canonical = path.join(ROOT, '.agents', 'skills', 'nexusai-rattle', 'SKILL.md');
  const skill = frontmatter(canonical);
  assert.match(skill, /^name: nexusai-rattle$/m);
  for (const command of ['new-rattle-app', 'prove-rattle-app', 'build-rattle-app']) {
    assert.ok(skill.includes(command), command);
  }
  assert.match(skill, /Never weaken or remove a contract/);
  assert.match(skill, /Never call the app, the module or the device\s+"verified"/);
  assert.match(skill, /confirm the target host/);
  assert.doesNotMatch(skill, /\$[0-9]/, 'Kimi expands $0..$9 inside skill bodies');
  assert.ok(fs.existsSync(path.join(path.dirname(canonical), 'agents', 'openai.yaml')));
  const claude = frontmatter(path.join(ROOT, '.claude', 'skills', 'nexusai-rattle', 'SKILL.md'));
  assert.match(claude, /^name: nexusai-rattle$/m);
  assert.match(claude, /\.agents\/skills\/nexusai-rattle\/SKILL\.md/);
  assert.match(claude, /\$ARGUMENTS/);
  assert.match(fs.readFileSync(CANONICAL, 'utf8'), /nexusai-rattle\/SKILL\.md/);
});

test('the app skill reaches Codex, Kimi, Claude Code and Copilot with the same rules', () => {
  const canonical = path.join(ROOT, '.agents', 'skills', 'nexusai-app', 'SKILL.md');
  const skill = frontmatter(canonical);
  assert.match(skill, /^name: nexusai-app$/m);
  for (const command of ['list-app-parts', 'new-app', 'check-app', 'tool push', 'make app-build']) {
    assert.ok(skill.includes(command), command);
  }
  assert.match(skill, /Never invent a module, function, widget or attribute/);
  assert.match(skill, /confirm the target\s+host/);
  assert.doesNotMatch(skill, /\$[0-9]/, 'Kimi expands $0..$9 inside skill bodies');
  // Every repository file the skill sends an assistant to must exist.
  for (const [, file] of skill.matchAll(/`((?:docs|examples|\.agents|micropython_port)\/[^`<>\s]+)`/g)) {
    assert.ok(fs.existsSync(path.join(ROOT, file)), file);
  }
  assert.ok(fs.existsSync(path.join(path.dirname(canonical), 'agents', 'openai.yaml')));
  assert.match(fs.readFileSync(CANONICAL, 'utf8'), /nexusai-app\/SKILL\.md/);
  assert.match(fs.readFileSync(path.join(ROOT, '.github', 'copilot-instructions.md'), 'utf8'), /nexusai-app\/SKILL\.md/);
});

test('Claude Code has an entry for every device-development skill', () => {
  for (const name of ['nexusai-ai', 'nexusai-app', 'nexusai-driver', 'nexusai-fleet', 'nexusai-medical', 'nexusai-model-dev', 'nexusai-models',
    'nexusai-vision-gui', 'nxss-sensor']) {
    const claude = frontmatter(path.join(ROOT, '.claude', 'skills', name, 'SKILL.md'));
    assert.match(claude, new RegExp(`^name: ${name}$`, 'm'));
    assert.ok(claude.includes(`.agents/skills/${name}/SKILL.md`));
    assert.match(claude, /\$ARGUMENTS/);
  }
});

test('the driver skill reaches Codex, Kimi, Claude Code and Copilot with the same rules', () => {
  const canonical = path.join(ROOT, '.agents', 'skills', 'nexusai-driver', 'SKILL.md');
  const skill = frontmatter(canonical);
  assert.match(skill, /^name: nexusai-driver$/m);
  for (const command of ['new-driver', 'build-driver', 'sign-driver', 'driver push', 'make test-nxdrv']) {
    assert.ok(skill.includes(command), command);
  }
  assert.match(skill, /fully privileged kernel code, not a sandbox/);
  assert.match(skill, /Never guess them/);
  assert.match(skill, /never read, print, copy or commit the key/);
  assert.match(skill, /confirm the target host/);
  assert.doesNotMatch(skill, /\$[0-9]/, 'Kimi expands $0..$9 inside skill bodies');
  for (const [, file] of skill.matchAll(/`((?:docs|examples|include|src|\.agents)\/[^`<>\s]+)`/g)) {
    assert.ok(fs.existsSync(path.join(ROOT, file)), file);
  }
  assert.ok(fs.existsSync(path.join(path.dirname(canonical), 'agents', 'openai.yaml')));
  assert.match(fs.readFileSync(CANONICAL, 'utf8'), /nexusai-driver\/SKILL\.md/);
  assert.match(fs.readFileSync(path.join(ROOT, '.github', 'copilot-instructions.md'), 'utf8'), /nexusai-driver\/SKILL\.md/);
  assert.match(fs.readFileSync(path.join(KIMI, 'commands', 'new-driver.md'), 'utf8'), /nexusai-driver\/SKILL\.md/);
});

test('the model, AI, medical and fleet skills reach every assistant and name only things that exist', () => {
  const makefile = fs.readFileSync(path.join(ROOT, 'Makefile'), 'utf8');
  const copilot = fs.readFileSync(path.join(ROOT, '.github', 'copilot-instructions.md'), 'utf8');
  const kernelSkill = fs.readFileSync(CANONICAL, 'utf8');
  const rules = {
    'nexusai-models': [/Unload before opening another model/, /Never ask for a key/, /remote-first/],
    'nexusai-model-dev': [/can run code\s+when loaded/, /SELF-CHECK PASS/, /held-out/, /never read or print them/],
    'nexusai-ai': [/Treat an answer as untrusted text/, /Handle no model/, /text can leave the device/],
    'nexusai-medical': [/Never print, log or save patient data/, /Never send again after `"unknown"`/,
      /confirm the target host/, /Never ask for that sign-in/, /never\s+read or print them/],
    'nexusai-fleet': [/on its signature alone/, /no\s+proof that no patient depends on it/, /run them only on request/],
  };
  for (const [name, patterns] of Object.entries(rules)) {
    const canonical = path.join(ROOT, '.agents', 'skills', name, 'SKILL.md');
    const skill = frontmatter(canonical);
    assert.match(skill, new RegExp(`^name: ${name}$`, 'm'));
    for (const pattern of patterns) {
      assert.match(skill, pattern);
    }
    assert.doesNotMatch(skill, /\$[0-9]/, 'Kimi expands $0..$9 inside skill bodies');
    for (const [, file] of skill.matchAll(/`((?:docs|tools|examples|\.agents)\/[^`<>\s]+)`/g)) {
      assert.ok(fs.existsSync(path.join(ROOT, file)), `${name}: ${file}`);
    }
    for (const [, targets] of skill.matchAll(/(?:^|`)make ((?:[a-z][a-z0-9-]+ ?)+)(?=$|`| [A-Z])/gm)) {
      for (const target of targets.trim().split(' ').filter((word) => word !== 'help')) {
        assert.match(makefile, new RegExp(`^${target}:`, 'm'), `${name}: make ${target}`);
      }
    }
    assert.ok(fs.existsSync(path.join(path.dirname(canonical), 'agents', 'openai.yaml')));
    assert.ok(copilot.includes(`${name}/SKILL.md`));
    assert.ok(kernelSkill.includes(`${name}/SKILL.md`));
  }
});
