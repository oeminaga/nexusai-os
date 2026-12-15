'use strict';

const { spawn } = require('node:child_process');

function displayArgument(argument) {
  const text = String(argument);
  return /^[A-Za-z0-9_./:=+,-]+$/.test(text) ? text : JSON.stringify(text);
}

class ProcessRunner {
  constructor(output, spawnProcess = spawn) {
    this.output = output;
    this.spawnProcess = spawnProcess;
  }

  run(command, args, options = {}) {
    const cwd = options.cwd || process.cwd();
    const label = options.label || pathLabel(command);
    this.output.appendLine(`\n[NexusAI] ${label}`);
    this.output.appendLine(`[cwd] ${cwd}`);
    this.output.appendLine(`$ ${[command, ...args].map(displayArgument).join(' ')}`);
    this.output.show(true);

    return new Promise((resolve, reject) => {
      let child;
      try {
        child = this.spawnProcess(command, args, {
          cwd,
          env: { ...process.env, ...(options.env || {}) },
          shell: false,
          stdio: ['ignore', 'pipe', 'pipe'],
        });
      } catch (error) {
        reject(error);
        return;
      }

      let settled = false;
      const finish = (callback, value) => {
        if (!settled) {
          settled = true;
          callback(value);
        }
      };
      child.stdout.on('data', (data) => this.output.append(data.toString()));
      child.stderr.on('data', (data) => this.output.append(data.toString()));
      child.on('error', (error) => {
        this.output.appendLine(`\n[NexusAI] Could not start ${command}: ${error.message}`);
        finish(reject, error);
      });
      child.on('close', (code, signal) => {
        if (signal) {
          this.output.appendLine(`\n[NexusAI] ${label} stopped by ${signal}.`);
          finish(reject, new Error(`${label} stopped by ${signal}.`));
          return;
        }
        this.output.appendLine(`\n[NexusAI] ${label} exited with status ${code}.`);
        if (code === 0) {
          finish(resolve, 0);
        } else {
          finish(reject, new Error(`${label} failed with exit status ${code}. See NexusAI OS output.`));
        }
      });

      if (options.cancellationToken) {
        options.cancellationToken.onCancellationRequested(() => {
          child.kill('SIGTERM');
        });
      }
    });
  }

  async checked(command, args, options = {}) {
    return this.run(command, args, options);
  }
}

function pathLabel(command) {
  return String(command).split(/[\\/]/).pop();
}

module.exports = {
  ProcessRunner,
  displayArgument,
};
