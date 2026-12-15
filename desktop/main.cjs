'use strict';

const { app, BrowserWindow, dialog } = require('electron');
const { spawn } = require('child_process');
const path = require('path');

const REPO_ROOT = path.resolve(__dirname, '..');
const IMAGER_SCRIPT = path.join(REPO_ROOT, 'tools', 'nexusai_imager.py');
const PYTHON_ENV = process.env.NEXUSAI_PYTHON || '';
const BACKEND_HOST = process.env.NEXUSAI_IMAGER_HOST || '127.0.0.1';

let backendProcess = null;
let mainWindow = null;
let backendUrl = '';

function pythonCandidates() {
  const candidates = [];
  if (PYTHON_ENV) {
    candidates.push({ command: PYTHON_ENV, args: [] });
    return candidates;
  }

  if (process.platform === 'win32') {
    candidates.push({ command: 'py', args: ['-3'] });
    candidates.push({ command: 'python', args: [] });
    candidates.push({ command: 'python3', args: [] });
  } else {
    candidates.push({ command: 'python3', args: [] });
    candidates.push({ command: 'python', args: [] });
    candidates.push({ command: 'py', args: ['-3'] });
  }

  return candidates;
}

function createWindow(url) {
  backendUrl = url;
  mainWindow = new BrowserWindow({
    width: 1560,
    height: 980,
    minWidth: 1180,
    minHeight: 780,
    backgroundColor: '#08111c',
    autoHideMenuBar: true,
    title: 'NexusAI Imager',
    webPreferences: {
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
    },
  });

  mainWindow.loadURL(url);
  mainWindow.on('closed', () => {
    mainWindow = null;
  });
}

function showBackendError(error) {
  const errorWindow = new BrowserWindow({
    width: 900,
    height: 640,
    backgroundColor: '#08111c',
    autoHideMenuBar: true,
    title: 'NexusAI Imager - backend error',
    webPreferences: {
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
    },
  });

  const message = String(error && error.stack ? error.stack : error);
  const escaped = message.replace(/[&<>]/g, (ch) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' }[ch]));
  errorWindow.loadURL(`data:text/html;charset=utf-8,
    <html>
      <head>
        <meta charset="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <style>
          body { margin: 0; background: #08111c; color: #e9f1ff; font: 14px/1.6 ui-sans-serif, system-ui, sans-serif; }
          .wrap { max-width: 860px; margin: 0 auto; padding: 32px; }
          h1 { margin: 0 0 16px; font-size: 28px; }
          pre { white-space: pre-wrap; background: rgba(255,255,255,0.06); border: 1px solid rgba(255,255,255,0.12); padding: 16px; border-radius: 14px; }
          code { color: #6ee7b7; }
        </style>
      </head>
      <body>
        <div class="wrap">
          <h1>NexusAI Imager backend failed to start</h1>
          <p>The Electron shell is working, but the Python backend could not be launched.</p>
          <p>Set <code>NEXUSAI_PYTHON</code> to a Python 3 executable, or install Python 3 and retry.</p>
          <pre>${escaped}</pre>
        </div>
      </body>
    </html>`);
}

async function launchBackend() {
  for (const candidate of pythonCandidates()) {
    try {
      const child = spawn(
        candidate.command,
        [
          ...candidate.args,
          IMAGER_SCRIPT,
          '--host',
          BACKEND_HOST,
          '--port',
          '0',
          '--no-open',
        ],
        {
          cwd: REPO_ROOT,
          env: {
            ...process.env,
            PYTHONUNBUFFERED: '1',
          },
          stdio: ['ignore', 'pipe', 'pipe'],
        }
      );

      const url = await new Promise((resolve, reject) => {
        let buffer = '';
        let settled = false;
        const cleanup = () => {
          child.stdout.off('data', onStdout);
          child.stderr.off('data', onStderr);
          child.off('error', onError);
          child.off('exit', onExit);
        };

        const finish = (value, isError) => {
          if (settled) {
            return;
          }
          settled = true;
          cleanup();
          if (isError) {
            reject(value);
          } else {
            resolve(value);
          }
        };

        const onStdout = (chunk) => {
          buffer += chunk.toString('utf8');
          const match = buffer.match(/NexusAI Imager listening at (http:\/\/127\.0\.0\.1:(\d+)\/)/);
          if (match) {
            backendProcess = child;
            finish(match[1], false);
          }
        };

        const onStderr = (chunk) => {
          buffer += chunk.toString('utf8');
        };

        const onError = (error) => {
          finish(error, true);
        };

        const onExit = (code) => {
          if (!settled) {
            finish(new Error(`backend exited before becoming ready (code ${code})`), true);
          }
        };

        child.stdout.on('data', onStdout);
        child.stderr.on('data', onStderr);
        child.on('error', onError);
        child.on('exit', onExit);
      });

      return { child, url };
    } catch (error) {
      if (error && error.code === 'ENOENT') {
        continue;
      }
    }
  }

  throw new Error('No Python 3 launcher found. Set NEXUSAI_PYTHON to a Python 3 executable and retry.');
}

function shutdownBackend() {
  if (backendProcess && !backendProcess.killed) {
    backendProcess.kill();
  }
  backendProcess = null;
}

app.whenReady().then(async () => {
  try {
    const backend = await launchBackend();
    backendProcess = backend.child;
    backendUrl = backend.url;
    createWindow(backend.url);
  } catch (error) {
    showBackendError(error);
  }
});

app.on('window-all-closed', () => {
  if (process.platform !== 'darwin') {
    shutdownBackend();
    app.quit();
  }
});

app.on('before-quit', shutdownBackend);

app.on('activate', () => {
  if (BrowserWindow.getAllWindows().length === 0 && backendProcess && backendUrl) {
    createWindow(backendUrl);
  }
});
