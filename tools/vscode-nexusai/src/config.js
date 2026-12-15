'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const HOST_NAME = /^[A-Za-z0-9_.:-]+$/;
const USER_NAME = /^[A-Za-z0-9_.-]+$/;

function expandHome(value) {
  if (!value) {
    return '';
  }
  if (value === '~') {
    return os.homedir();
  }
  if (value.startsWith('~/') || value.startsWith('~\\')) {
    return path.join(os.homedir(), value.slice(2));
  }
  return value;
}

function workspaceRoot(folders) {
  for (const folder of folders || []) {
    const root = folder.uri ? folder.uri.fsPath : folder.fsPath;
    if (
      fs.existsSync(path.join(root, 'Makefile')) &&
      fs.existsSync(path.join(root, 'Cargo.toml')) &&
      fs.existsSync(path.join(root, 'tools', 'nxdev.py'))
    ) {
      return root;
    }
  }
  throw new Error('Open the NexusAI OS repository root in VS Code first.');
}

function pythonExecutable(root, configured) {
  if (configured) {
    return expandHome(configured);
  }
  const candidates = [
    path.join(root, '.venv', 'Scripts', 'python.exe'),
    path.join(root, '.venv', 'bin', 'python3'),
  ];
  const virtualenv = candidates.find((candidate) => fs.existsSync(candidate));
  return virtualenv || (process.platform === 'win32' ? 'python' : 'python3');
}

function deviceTarget(configuration) {
  const host = configuration.host || '127.0.0.1';
  const user = configuration.user || 'admin';
  const port = Number(configuration.port ?? 2222);
  const connectTimeout = Number(configuration.connectTimeout ?? 60);
  if (!HOST_NAME.test(host) || host.startsWith('-')) {
    throw new Error('The NexusAI device host name is invalid.');
  }
  if (!USER_NAME.test(user) || user.startsWith('-')) {
    throw new Error('The NexusAI device SSH user is invalid.');
  }
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    throw new Error('The NexusAI device SSH port must be in 1..65535.');
  }
  if (!Number.isInteger(connectTimeout) || connectTimeout < 1 || connectTimeout > 3600) {
    throw new Error('The SSH connection timeout must be in 1..3600 seconds.');
  }
  return {
    host,
    user,
    port,
    connectTimeout,
    identity: expandHome(configuration.identity),
    knownHosts: expandHome(configuration.knownHosts),
    insecure: configuration.insecure === true,
  };
}

function nxdevArguments(target, commandArguments) {
  const args = [
    '--host', target.host,
    '--port', String(target.port),
    '--user', target.user,
    '--connect-timeout', String(target.connectTimeout),
  ];
  if (target.identity) {
    args.push('--identity', target.identity);
  }
  if (target.knownHosts) {
    args.push('--known-hosts', target.knownHosts);
  }
  if (target.insecure) {
    args.push('--insecure');
  }
  return args.concat(commandArguments);
}

function hostTarget(rustcVersionOutput) {
  const match = /^host:\s*(\S+)$/m.exec(rustcVersionOutput);
  if (!match) {
    throw new Error('Could not detect the Rust host target from rustc -vV.');
  }
  return match[1];
}

module.exports = {
  deviceTarget,
  expandHome,
  hostTarget,
  nxdevArguments,
  pythonExecutable,
  workspaceRoot,
};
