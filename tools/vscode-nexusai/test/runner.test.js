'use strict';

const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const test = require('node:test');
const { ProcessRunner, displayArgument } = require('../src/runner');

function output() {
  return {
    text: '',
    append(value) { this.text += value; },
    appendLine(value) { this.text += `${value}\n`; },
    show() {},
  };
}

function fakeSpawn(code, stdout = '', stderr = '') {
  const calls = [];
  const spawn = (command, args, options) => {
    const child = new EventEmitter();
    child.stdout = new EventEmitter();
    child.stderr = new EventEmitter();
    child.kill = () => true;
    calls.push({ command, args, options, child });
    process.nextTick(() => {
      if (stdout) child.stdout.emit('data', Buffer.from(stdout));
      if (stderr) child.stderr.emit('data', Buffer.from(stderr));
      child.emit('close', code, null);
    });
    return child;
  };
  return { calls, spawn };
}

test('ProcessRunner uses direct argument execution and forwards output', async () => {
  const log = output();
  const fake = fakeSpawn(0, 'built\n', 'warning\n');
  const runner = new ProcessRunner(log, fake.spawn);
  await runner.checked('make', ['build', 'NAME=two words'], { cwd: '/tmp', label: 'Build' });
  assert.equal(fake.calls.length, 1);
  assert.equal(fake.calls[0].command, 'make');
  assert.deepEqual(fake.calls[0].args, ['build', 'NAME=two words']);
  assert.equal(fake.calls[0].options.shell, false);
  assert.equal(fake.calls[0].options.cwd, '/tmp');
  assert.match(log.text, /built\n/);
  assert.match(log.text, /warning\n/);
  assert.match(log.text, /exited with status 0/);
});

test('ProcessRunner rejects a failed command with its exit status', async () => {
  const log = output();
  const fake = fakeSpawn(7, '', 'failed\n');
  const runner = new ProcessRunner(log, fake.spawn);
  await assert.rejects(runner.run('tool', [], { label: 'Failure' }), /exit status 7/);
});

test('ProcessRunner reports process start failures once', async () => {
  const log = output();
  const spawn = () => {
    const child = new EventEmitter();
    child.stdout = new EventEmitter();
    child.stderr = new EventEmitter();
    process.nextTick(() => child.emit('error', new Error('not found')));
    return child;
  };
  const runner = new ProcessRunner(log, spawn);
  await assert.rejects(runner.run('missing', []), /not found/);
});

test('displayArgument quotes values for logs without constructing a shell command', () => {
  assert.equal(displayArgument('simple-value'), 'simple-value');
  assert.equal(displayArgument('two words'), '"two words"');
  assert.equal(displayArgument('$(bad)'), '"$(bad)"');
});
