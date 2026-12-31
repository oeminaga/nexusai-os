'use strict';

const { execFile } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { promisify } = require('node:util');
const vscode = require('vscode');
const {
  deviceTarget,
  expandHome,
  hostTarget,
  nxdevArguments,
  pythonExecutable,
  workspaceRoot,
} = require('./config');
const { APP_NAME, checkApp, discoverParts, scaffoldApp } = require('./app');
const { RATTLE_NAME, discoverRattle, rattleArguments, rattleProject } = require('./rattle');
const { discoverDrivers, makeArguments } = require('./projects');
const {
  addMain, currentManifest, discoverPyApps, pushArguments, pyApp, signArguments, writeProfile,
} = require('./pyapp');
const { ProcessRunner } = require('./runner');
const { parseInteger, scaffoldDriver } = require('./scaffold');
const { isPackageFile, isWorkflowFile, refusal } = require('./workflow');

const execFileAsync = promisify(execFile);
const DRIVER_NAME = /^[a-z0-9_-]{1,24}$/;
const BUS_NAME = /^[a-z0-9_-]{1,8}$/;

function activate(context) {
  const output = vscode.window.createOutputChannel('NexusAI OS');
  const runner = new ProcessRunner(output);
  context.subscriptions.push(output);

  function root() {
    return workspaceRoot(vscode.workspace.workspaceFolders);
  }

  function settings(rootPath) {
    const config = vscode.workspace.getConfiguration('nexusai', vscode.Uri.file(rootPath));
    return {
      makePath: config.get('makePath', 'make'),
      cargoPath: config.get('cargoPath', 'cargo'),
      rustcPath: config.get('rustcPath', 'rustc'),
      pythonPath: config.get('pythonPath', ''),
      signingKey: config.get('driver.signingKey', ''),
      runAfterDeploy: config.get('driver.runAfterDeploy', false),
      device: {
        host: config.get('device.host', '127.0.0.1'),
        port: config.get('device.port', 2222),
        user: config.get('device.user', 'admin'),
        identity: config.get('device.identity', ''),
        knownHosts: config.get('device.knownHosts', ''),
        connectTimeout: config.get('device.connectTimeout', 60),
        insecure: config.get('device.insecure', false),
      },
    };
  }

  async function runProcess(command, args, options) {
    await vscode.window.withProgress({
      location: vscode.ProgressLocation.Notification,
      title: options.label,
      cancellable: true,
    }, (_progress, cancellationToken) => runner.checked(command, args, {
      ...options,
      cancellationToken,
    }));
  }

  async function runMake(args, label) {
    const rootPath = root();
    await runProcess(settings(rootPath).makePath, args, { cwd: rootPath, label });
  }

  function nxdevInvocation(rootPath, commandArguments) {
    const configuration = settings(rootPath);
    const target = deviceTarget(configuration.device);
    return {
      command: pythonExecutable(rootPath, configuration.pythonPath),
      args: [
        path.join(rootPath, 'tools', 'nxdev.py'),
        ...nxdevArguments(target, commandArguments),
      ],
      target,
    };
  }

  async function runNxdev(commandArguments, label) {
    const rootPath = root();
    const invocation = nxdevInvocation(rootPath, commandArguments);
    await runProcess(invocation.command, invocation.args, {
      cwd: rootPath,
      label,
    });
  }

  function openNxdevTerminal(commandArguments, name) {
    const rootPath = root();
    const invocation = nxdevInvocation(rootPath, commandArguments);
    const terminal = vscode.window.createTerminal({
      name,
      cwd: rootPath,
      shellPath: invocation.command,
      shellArgs: invocation.args,
    });
    terminal.show();
  }

  async function newDriver() {
    const rootPath = root();
    const kind = await vscode.window.showQuickPick([
      {
        id: 'el0-i2c',
        label: 'EL0 I2C probe',
        description: 'Sandboxed, one-shot, kernel-mediated I2C access',
      },
      {
        id: 'native-el1',
        label: 'Native EL1 resident/IRQ module',
        description: 'Fully privileged kernel code; review required',
      },
    ], { title: 'NexusAI driver execution model' });
    if (!kind) {
      return;
    }
    const language = await vscode.window.showQuickPick([
      { id: 'c', label: 'C', description: 'Freestanding C with the stable driver ABI' },
      { id: 'rust', label: 'Rust', description: 'no_std Rust with the same driver ABI and package format' },
    ], { title: 'NexusAI driver language' });
    if (!language) {
      return;
    }
    const name = await vscode.window.showInputBox({
      title: 'Driver package name',
      prompt: 'Lowercase letters, digits, underscore and hyphen; 24 characters maximum',
      value: kind.id === 'el0-i2c' ? 'my-probe' : 'my-native-driver',
      validateInput: (value) => DRIVER_NAME.test(value) ? undefined : 'Must match [a-z0-9_-]{1,24}',
    });
    if (name === undefined) {
      return;
    }
    const native = kind.id === 'native-el1';
    const bus = native ? 'gic' : await vscode.window.showInputBox({
      title: 'I2C bus',
      prompt: 'Use virtual0 for the QEMU fixture or an enabled header bus such as i2c1',
      value: 'virtual0',
      validateInput: (value) => BUS_NAME.test(value) ? undefined : 'Must match [a-z0-9_-]{1,8}',
    });
    if (bus === undefined) {
      return;
    }
    const addressText = await vscode.window.showInputBox({
      title: native ? 'GIC interrupt ID' : '7-bit I2C address',
      value: native ? '27' : '0x48',
      validateInput: (value) => {
        try {
          const address = parseInteger(value);
          return address >= 0 && address <= (native ? 1019 : 0x7f)
            ? undefined
            : `Enter an integer in 0..${native ? 1019 : 0x7f}`;
        } catch {
          return 'Enter a decimal or 0x-prefixed hexadecimal integer';
        }
      },
    });
    if (addressText === undefined) {
      return;
    }
    const scriptText = await vscode.window.showInputBox({
      title: 'Signed script ID',
      value: native ? '45' : '40',
      validateInput: (value) => /^[0-9]+$/.test(value) && Number(value) >= 32 && Number(value) <= 63
        ? undefined
        : 'Enter an integer in 32..63',
    });
    if (scriptText === undefined) {
      return;
    }
    const versionText = await vscode.window.showInputBox({
      title: 'Initial NSMF manifest version',
      value: '1',
      validateInput: (value) => /^[0-9]+$/.test(value) && Number(value) >= 1 && Number(value) <= 0xffffffff
        ? undefined
        : 'Enter an integer in 1..4294967295',
    });
    if (versionText === undefined) {
      return;
    }
    let mode = { resident: true, irq: true };
    if (native) {
      const selectedMode = await vscode.window.showQuickPick([
        { id: 'both', label: 'Resident poll and IRQ', resident: true, irq: true },
        { id: 'resident', label: 'Resident poll only', resident: true, irq: false },
        { id: 'irq', label: 'IRQ only', resident: false, irq: true },
      ], { title: 'Native module lifecycle' });
      if (!selectedMode) {
        return;
      }
      mode = selectedMode;
      const confirmed = await vscode.window.showWarningMessage(
        'Native EL1 modules are fully privileged and can corrupt or hang the kernel. Load only reviewed code signed through the operator driver-key process.',
        { modal: true },
        'Create Native Driver',
      );
      if (confirmed !== 'Create Native Driver') {
        return;
      }
    }
    const project = scaffoldDriver(rootPath, path.join(context.extensionPath, 'templates'), {
      name,
      kind: kind.id,
      bus,
      address: parseInteger(addressText),
      scriptId: Number(scriptText),
      version: Number(versionText),
      resident: mode.resident,
      irq: mode.irq,
      language: language.id,
    });
    const document = await vscode.workspace.openTextDocument(
      path.join(project.path, language.id === 'rust' ? 'driver.rs' : 'driver.c'),
    );
    await vscode.window.showTextDocument(document);
    vscode.window.showInformationMessage(`Created NexusAI driver ${name} in ${project.path}.`);
  }

  async function selectDriver(title) {
    const projects = discoverDrivers(root());
    if (projects.length === 0) {
      throw new Error('No driver projects found. Run NexusAI OS: New Driver Project first.');
    }
    const selected = await vscode.window.showQuickPick(projects.map((project) => ({
      label: project.name,
      description: project.kind,
      detail: project.path,
      project,
    })), { title });
    return selected ? selected.project : undefined;
  }

  async function buildDriver() {
    const project = await selectDriver('Build a NexusAI driver package');
    if (!project) {
      return;
    }
    await runMake([...makeArguments(project), 'package'], `Build driver ${project.name}`);
  }

  async function deployDriver() {
    const rootPath = root();
    const project = await selectDriver('Build, sign and deploy a NexusAI driver');
    if (!project) {
      return;
    }
    const configuration = settings(rootPath);
    let signingKey = expandHome(configuration.signingKey);
    if (!signingKey) {
      const selected = await vscode.window.showOpenDialog({
        canSelectFiles: true,
        canSelectFolders: false,
        canSelectMany: false,
        title: 'Select the operator Ed25519 driver signing key',
        openLabel: 'Use Signing Key',
      });
      if (!selected || selected.length === 0) {
        return;
      }
      signingKey = selected[0].fsPath;
    }
    if (!fs.existsSync(signingKey) || !fs.statSync(signingKey).isFile()) {
      throw new Error(`Driver signing key is not a regular file: ${signingKey}`);
    }
    const target = deviceTarget(configuration.device);
    const nativeWarning = project.kind === 'native-el1'
      ? ' This native module will run with full kernel privileges.'
      : '';
    const confirmation = await vscode.window.showWarningMessage(
      `Build, sign and install ${project.name} on ${target.host}:${target.port}?${nativeWarning}`,
      { modal: true },
      'Build, Sign and Deploy',
    );
    if (confirmation !== 'Build, Sign and Deploy') {
      return;
    }
    await runMake([...makeArguments(project), 'package'], `Build driver ${project.name}`);
    await runMake([...makeArguments(project, signingKey), 'sign'], `Sign driver ${project.name}`);
    const args = [
      'driver', 'push', project.name, project.packagePath,
      '--manifest', project.manifestPath,
    ];
    if (configuration.runAfterDeploy) {
      args.push('--run');
    }
    await runNxdev(args, `Deploy driver ${project.name}`);
  }

  async function deployPython() {
    let source;
    const active = vscode.window.activeTextEditor;
    if (active && active.document.uri.scheme === 'file' && active.document.languageId === 'python') {
      source = active.document.uri.fsPath;
    } else {
      const selected = await vscode.window.showOpenDialog({
        canSelectFiles: true,
        canSelectFolders: true,
        canSelectMany: false,
        title: 'Select a MicroPython file or a directory containing main.py',
        filters: { Python: ['py'] },
      });
      if (!selected || selected.length === 0) {
        return;
      }
      source = selected[0].fsPath;
    }
    const defaultName = path.basename(source, '.py').toLowerCase().replace(/[^a-z0-9_-]/g, '-').slice(0, 24) || 'tool';
    const name = await vscode.window.showInputBox({
      title: 'Sandboxed tool name',
      value: defaultName,
      validateInput: (value) => DRIVER_NAME.test(value) ? undefined : 'Must match [a-z0-9_-]{1,24}',
    });
    if (name === undefined) {
      return;
    }
    await runNxdev(['tool', 'push', name, source, '--run'], `Deploy MicroPython tool ${name}`);
  }

  // New App: the developer says what the app should do and picks a GUI
  // template, libraries and agent skills; the extension writes the brief and
  // the assistant rules, and the AI coding agent in the editor writes the
  // code.  No code is generated here and nothing is deployed.
  async function newApp() {
    const rootPath = root();
    const parts = discoverParts(rootPath);
    const name = await vscode.window.showInputBox({
      title: 'New app (1/5): name',
      prompt: 'Lowercase letters, digits, - and _ (the project folder and the name on the device)',
      validateInput: (value) => {
        if (!APP_NAME.test(value)) {
          return 'Must match [a-z0-9_-]{1,24}';
        }
        return fs.existsSync(path.join(rootPath, 'examples', 'nxtools', value))
          ? 'An app project with this name already exists'
          : undefined;
      },
    });
    if (name === undefined) {
      return;
    }
    const task = await vscode.window.showInputBox({
      title: 'New app (2/5): what should the app do?',
      prompt: 'One or two sentences. The AI coder gets this text.',
      placeHolder: 'check in visitors with a name field and show a QR code',
      validateInput: (value) => value.trim() ? undefined : 'Say what the app should do',
    });
    if (task === undefined) {
      return;
    }
    const template = await vscode.window.showQuickPick([
      { id: '', label: 'No template', description: 'Start from the imports only' },
      ...parts.templates.map((entry) => ({
        id: entry.name,
        label: entry.name,
        description: entry.slots.join(', '),
      })),
    ], { title: 'New app (3/5): GUI template to start from', matchOnDescription: true });
    if (!template) {
      return;
    }
    let layers = [];
    if (template.id === 'vision_overlay') {
      const picked = await vscode.window.showQuickPick([
        { label: 'det', description: 'boxes', picked: true },
        { label: 'seg', description: 'segmentation mask' },
        { label: 'txt', description: 'generated text' },
      ], { title: 'Vision overlay: AI layers shown at the start (the detector itself is started at the console)', canPickMany: true });
      if (!picked) {
        return;
      }
      layers = picked.map((entry) => entry.label);
    }
    const libraries = await vscode.window.showQuickPick(
      parts.libraries.map((entry) => ({ label: entry.name, description: entry.doc })),
      { title: 'New app (4/5): Python libraries the app may import', canPickMany: true },
    );
    if (!libraries) {
      return;
    }
    const skills = await vscode.window.showQuickPick(
      parts.skills.map((entry) => ({ label: entry.name, description: entry.description })),
      {
        title: 'New app (5/5): agent skills to check the device with',
        canPickMany: true,
        matchOnDescription: true,
      },
    );
    if (!skills) {
      return;
    }
    const project = scaffoldApp(rootPath, parts, {
      name,
      task,
      template: template.id,
      layers,
      libraries: libraries.map((entry) => entry.label),
      skills: skills.map((entry) => entry.label),
    });
    output.appendLine(`[NexusAI] App project ${project.name}: ${project.path}`);
    const brief = await vscode.workspace.openTextDocument(path.join(project.path, 'APP_BRIEF.md'));
    await vscode.window.showTextDocument(brief, { preview: false });
    await vscode.env.clipboard.writeText(project.prompt);
    vscode.window.showInformationMessage(
      `App project ${project.name} is ready. The prompt for the AI coder is on the clipboard: paste it into Claude Code or another coding agent.`,
    );
  }

  async function checkAppProject() {
    const rootPath = root();
    const directory = path.join(rootPath, 'examples', 'nxtools');
    let names = [];
    try {
      names = fs.readdirSync(directory, { withFileTypes: true })
        .filter((entry) => entry.isDirectory() && fs.existsSync(path.join(directory, entry.name, 'nexusai-app.json')))
        .map((entry) => entry.name)
        .sort();
    } catch {
      // No app project yet: reported below.
    }
    if (names.length === 0) {
      throw new Error('No app project in examples/nxtools. Create one with "New App".');
    }
    const active = vscode.window.activeTextEditor;
    const open = active ? path.relative(directory, active.document.uri.fsPath).split(path.sep)[0] : '';
    const name = names.includes(open) ? open : await vscode.window.showQuickPick(names, { title: 'Check app project' });
    if (!name) {
      return;
    }
    const problems = checkApp(rootPath, discoverParts(rootPath), name,
      pythonExecutable(rootPath, settings(rootPath).pythonPath));
    output.appendLine(`\n[NexusAI] Check app ${name}`);
    for (const problem of problems) {
      output.appendLine(`  ${problem}`);
    }
    if (problems.length) {
      output.show(true);
      throw new Error(`${name}: ${problems.length} problem${problems.length === 1 ? '' : 's'} found (see the NexusAI OS output).`);
    }
    output.appendLine('  passed (placeholders, syntax, NXUI documents, imports, app.profile); not run on a device');
    vscode.window.showInformationMessage(`${name} passed the app check. It was not run on a device.`);
  }

  // Python apps with an app.profile or a signature (src/pyapp.js).
  async function selectPyApp(rootPath, title) {
    const names = discoverPyApps(rootPath);
    if (names.length === 0) {
      throw new Error('No app in examples/nxtools. Create one with "New App".');
    }
    const active = vscode.window.activeTextEditor;
    const open = active
      ? path.relative(path.join(rootPath, 'examples', 'nxtools'), active.document.uri.fsPath).split(path.sep)[0]
      : '';
    const name = names.includes(open) ? open : await vscode.window.showQuickPick(names, { title });
    return name ? pyApp(rootPath, name) : undefined;
  }

  // The signature and the digest are made from the files on disk.
  async function saveFolder(directory) {
    for (const document of vscode.workspace.textDocuments) {
      if (document.isDirty && document.uri.scheme === 'file'
        && document.uri.fsPath.startsWith(directory + path.sep) && !await document.save()) {
        throw new Error(`Could not save ${document.uri.fsPath}.`);
      }
    }
  }

  async function openFile(...parts) {
    const document = await vscode.workspace.openTextDocument(path.join(...parts));
    await vscode.window.showTextDocument(document, { preview: false });
  }

  async function newAppProfile() {
    const app = await selectPyApp(root(), 'Add an app.profile to');
    if (app) {
      await openFile(writeProfile(app));
    }
  }

  async function addAppMain() {
    const rootPath = root();
    const app = await selectPyApp(rootPath, 'Add a main to');
    if (!app) {
      return;
    }
    const module = await vscode.window.showInputBox({
      title: `New main of ${app.name}`,
      prompt: 'Module name, for example logger: logger.py with `async def main()`. The mains take turns on one core.',
    });
    if (module === undefined) {
      return;
    }
    const rule = await vscode.window.showQuickPick([
      { label: 'The app ends', description: 'on-exit or on-crash decides what follows', rule: 'app' },
      { label: 'It starts again', description: 'after 5 seconds, up to 60 if it keeps ending', rule: 'restart' },
      { label: 'It stays ended', description: 'the other mains go on', rule: 'stop' },
    ], { title: `When ${module} ends` });
    if (!rule) {
      return;
    }
    await saveFolder(app.path);
    const added = addMain(rootPath, app, module.trim(), rule.rule,
      pythonExecutable(rootPath, settings(rootPath).pythonPath));
    await openFile(added.file);
    vscode.window.showInformationMessage(
      `${path.basename(added.file)} is a main of ${app.name}. main.py runs first and must end: move its window loop into a main.`,
    );
  }

  async function signApp() {
    const rootPath = root();
    const app = await selectPyApp(rootPath, 'Sign a Python app');
    if (!app) {
      return;
    }
    const caps = await vscode.window.showInputBox({
      title: `Rights of ${app.name}`,
      prompt: 'Comma-separated; the app gets these and no others. Without audit-write it prints nothing. Bluetooth: bluetooth, and bluetooth-manage to switch and pair. Wi-Fi: wifi. See the medical access guide for records-ask and results-send.',
      value: 'fs-read,audit-write',
    });
    if (caps === undefined) {
      return;
    }
    const scriptId = await vscode.window.showInputBox({
      title: 'Script id (32..63)',
      prompt: 'Unique on the device; Wasm apps and drivers use the same numbers',
      value: '40',
    });
    if (scriptId === undefined) {
      return;
    }
    const version = await vscode.window.showInputBox({
      title: 'Version of the manifest',
      prompt: 'A whole number, higher than the last one signed for this app',
    });
    if (version === undefined) {
      return;
    }
    const key = await pickKey('Sandbox signing key (Ed25519, .pem)');
    if (!key) {
      return;
    }
    const mldsaKey = await pickKey('Sandbox signing key, ML-DSA-65 part');
    if (!mldsaKey) {
      return;
    }
    const args = signArguments(rootPath, app, { key, mldsaKey, scriptId, version, caps });
    await saveFolder(app.path);
    fs.mkdirSync(path.dirname(app.manifest), { recursive: true });
    await runProcess(pythonExecutable(rootPath, settings(rootPath).pythonPath), args, {
      cwd: rootPath, label: `Sign app ${app.name}`,
    });
    vscode.window.showInformationMessage(`${app.name} signed. Nothing was uploaded.`);
  }

  async function deployApp() {
    const rootPath = root();
    const app = await selectPyApp(rootPath, 'Deploy a Python app');
    if (!app) {
      return;
    }
    await saveFolder(app.path);
    const manifest = currentManifest(rootPath, app, pythonExecutable(rootPath, settings(rootPath).pythonPath));
    const target = deviceTarget(settings(rootPath).device);
    const confirmation = await vscode.window.showWarningMessage(
      `Upload ${app.name} to ${target.host}:${target.port} ${manifest ? 'with its signed manifest' : 'without a manifest (unsigned)'}? It is not started.`,
      { modal: true },
      'Upload',
    );
    if (confirmation !== 'Upload') {
      return;
    }
    try {
      await runNxdev(pushArguments(app, manifest), `Deploy app ${app.name}`);
    } catch (error) {
      // nxdev exits 3 when the upload worked but old code blocks a signed app.
      output.show(true);
      throw error;
    }
    vscode.window.showInformationMessage(`${app.name} uploaded. Start it on the device with: app run ${app.name}`);
  }

  async function runRattle(rootPath, verb, project, label) {
    await runProcess(pythonExecutable(rootPath, settings(rootPath).pythonPath),
      rattleArguments(rootPath, verb, project), { cwd: rootPath, label });
  }

  async function selectRattle(rootPath, title) {
    const names = discoverRattle(rootPath);
    if (names.length === 0) {
      throw new Error('No Rattle app in examples/rattleapps. Create one with "New Rattle App".');
    }
    const active = vscode.window.activeTextEditor;
    const open = active
      ? path.relative(path.join(rootPath, 'examples', 'rattleapps'), active.document.uri.fsPath).split(path.sep)[0]
      : '';
    const name = names.includes(open) ? open : await vscode.window.showQuickPick(names, { title });
    return name ? rattleProject(rootPath, name) : undefined;
  }

  async function newRattle() {
    const rootPath = root();
    const name = await vscode.window.showInputBox({
      title: 'Rattle app name (experimental)',
      prompt: 'Lowercase letters, digits, - and _ (the folder and the name on the device)',
      validateInput: (value) => RATTLE_NAME.test(value) ? undefined : 'Must match [a-z0-9_-]{1,24}',
    });
    if (name === undefined) {
      return;
    }
    const project = rattleProject(rootPath, name, false);
    await runRattle(rootPath, 'new', project, `New Rattle app ${name}`);
    const document = await vscode.workspace.openTextDocument(project.source);
    await vscode.window.showTextDocument(document, { preview: false });
  }

  // The checker reads the files on disk, so unsaved edits would give an
  // answer about older text.
  async function saveRattle(project) {
    for (const document of vscode.workspace.textDocuments) {
      if (document.isDirty && document.uri.scheme === 'file'
        && document.uri.fsPath.startsWith(project.path + path.sep) && !await document.save()) {
        throw new Error(`Could not save ${document.uri.fsPath}.`);
      }
    }
  }

  async function proveRattle() {
    const rootPath = root();
    const project = await selectRattle(rootPath, 'Check the proofs of a Rattle app');
    if (!project) {
      return;
    }
    await saveRattle(project);
    await runRattle(rootPath, 'prove', project, `Check Rattle proofs ${project.name}`);
    output.show(true);
    vscode.window.showInformationMessage(
      `${project.name}: source proofs checked. The output lists what was shown; the module on the device is not covered.`,
    );
  }

  async function buildRattle() {
    const rootPath = root();
    const project = await selectRattle(rootPath, 'Build a Rattle app');
    if (!project) {
      return;
    }
    await saveRattle(project);
    await runRattle(rootPath, 'build', project, `Build Rattle app ${project.name}`);
    vscode.window.showInformationMessage(`${project.name}: built ${path.relative(rootPath, project.module)}.`);
  }

  async function deployRattle() {
    const rootPath = root();
    const project = await selectRattle(rootPath, 'Build and deploy a Rattle app');
    if (!project) {
      return;
    }
    const target = deviceTarget(settings(rootPath).device);
    const confirmation = await vscode.window.showWarningMessage(
      `Build ${project.name} and run it on ${target.host}:${target.port}? Rattle apps are experimental.`,
      { modal: true },
      'Build and Deploy',
    );
    if (confirmation !== 'Build and Deploy') {
      return;
    }
    await saveRattle(project);
    await runRattle(rootPath, 'build', project, `Build Rattle app ${project.name}`);
    await runNxdev(['app', 'push', project.name, project.module, '--run'], `Deploy Rattle app ${project.name}`);
  }

  async function openRattleGuide() {
    const document = await vscode.workspace.openTextDocument(
      path.join(root(), 'docs', 'development', 'rattle-apps.md'),
    );
    await vscode.window.showTextDocument(document, { preview: false });
  }

  async function testHost() {
    const rootPath = root();
    const configuration = settings(rootPath);
    const { stdout } = await execFileAsync(configuration.rustcPath, ['-vV'], { cwd: rootPath });
    const target = hostTarget(stdout);
    await runProcess(configuration.cargoPath, ['test', '--locked', '--target', target, '--tests'], {
      cwd: rootPath,
      label: 'NexusAI host test suite',
    });
  }

  async function execDeviceCommand() {
    const line = await vscode.window.showInputBox({
      title: 'NexusAI device console command',
      prompt: 'Example: driver pnp status',
    });
    if (line === undefined) {
      return;
    }
    await runNxdev(['exec', '--', line], `Device command: ${line}`);
  }

  // Workflow files (docs/development/workflows.md). Every rule is applied by
  // tools/nxdev.py; the extension only collects the inputs and confirms.
  async function selectWorkflowFile(title) {
    const active = vscode.window.activeTextEditor;
    if (active && active.document.uri.scheme === 'file' && isWorkflowFile(active.document.uri.fsPath)) {
      if (active.document.isDirty) {
        await active.document.save();
      }
      return active.document.uri.fsPath;
    }
    const selected = await vscode.window.showOpenDialog({
      canSelectFiles: true,
      canSelectFolders: false,
      canSelectMany: false,
      title,
      filters: { 'NexusAI workflow': ['json', 'yaml', 'yml'] },
    });
    if (!selected || selected.length === 0) {
      return undefined;
    }
    if (!isWorkflowFile(selected[0].fsPath)) {
      throw new Error('A workflow file is named <name>.workflow.json or <name>.workflow.yaml.');
    }
    return selected[0].fsPath;
  }

  async function newWorkflow() {
    const rootPath = root();
    const name = await vscode.window.showInputBox({
      title: 'Workflow name',
      prompt: 'Lowercase letters, digits, - and _ (the file name and the name on the device)',
      validateInput: (value) => DRIVER_NAME.test(value) ? undefined : 'Must match [a-z0-9_-]{1,24}',
    });
    if (name === undefined) {
      return;
    }
    const form = await vscode.window.showQuickPick([
      { id: 'yaml', label: 'YAML', description: 'Converted to JSON on this machine before upload' },
      { id: 'json', label: 'JSON', description: 'The form the device reads' },
    ], { title: 'Workflow file format' });
    if (!form) {
      return;
    }
    const directory = path.join(rootPath, 'examples', 'nxworkflows', name);
    const args = ['workflow', 'new', name, '--out', directory];
    if (form.id === 'yaml') {
      args.push('--yaml');
    }
    await runNxdev(args, `New workflow ${name}`);
    const document = await vscode.workspace.openTextDocument(
      path.join(directory, `${name}.workflow.${form.id}`),
    );
    await vscode.window.showTextDocument(document, { preview: false });
  }

  async function checkWorkflow() {
    const file = await selectWorkflowFile('Check a NexusAI workflow file');
    if (!file) {
      return;
    }
    await runNxdev(['workflow', 'check', file], `Check workflow ${path.basename(file)}`);
    vscode.window.showInformationMessage(`${path.basename(file)}: workflow file is valid.`);
  }

  async function deployWorkflow() {
    const rootPath = root();
    const file = await selectWorkflowFile('Check and deploy a NexusAI workflow file');
    if (!file) {
      return;
    }
    const target = deviceTarget(settings(rootPath).device);
    const confirmation = await vscode.window.showWarningMessage(
      `Install ${path.basename(file)} on ${target.host}:${target.port}? The device lists its publisher as unverified.`,
      { modal: true },
      'Check and Deploy',
    );
    if (confirmation !== 'Check and Deploy') {
      return;
    }
    await runNxdev(['workflow', 'push', file], `Deploy workflow ${path.basename(file)}`);
  }

  async function runWorkflow() {
    const name = await vscode.window.showInputBox({
      title: 'Run an installed workflow',
      prompt: 'Workflow name',
      validateInput: (value) => DRIVER_NAME.test(value) ? undefined : 'Must match [a-z0-9_-]{1,24}',
    });
    if (name === undefined) {
      return;
    }
    const inputs = await vscode.window.showInputBox({
      title: `Inputs for ${name}`,
      prompt: 'key=value pairs separated by spaces; leave empty for none',
    });
    if (inputs === undefined) {
      return;
    }
    const parameters = inputs.split(/\s+/).filter(Boolean);
    const stray = parameters.find((parameter) => !/^[A-Za-z0-9_][A-Za-z0-9_-]*=/.test(parameter));
    if (stray !== undefined) {
      throw new Error(`Workflow inputs are written key=value: ${stray}`);
    }
    const target = deviceTarget(settings(root()).device);
    const confirmation = await vscode.window.showWarningMessage(
      `Run ${name} on ${target.host}:${target.port}? Its steps run on the device.`,
      { modal: true },
      'Run',
    );
    if (confirmation !== 'Run') {
      return;
    }
    await runNxdev(['workflow', 'run', name, ...parameters], `Run workflow ${name}`);
  }

  // Packages (docs/development/packages.md). Same division of work: every
  // rule is tools/nxdev.py's. The extension never asks for a device sign-in
  // and never reads a key file; keys are passed on by path.
  async function selectPackageFile(title) {
    const active = vscode.window.activeTextEditor;
    if (active && active.document.uri.scheme === 'file' && isPackageFile(active.document.uri.fsPath)) {
      if (active.document.isDirty) {
        await active.document.save();
      }
      return active.document.uri.fsPath;
    }
    const selected = await vscode.window.showOpenDialog({
      canSelectFiles: true,
      canSelectFolders: false,
      canSelectMany: false,
      title,
      filters: { 'NexusAI package': ['json', 'yaml', 'yml'] },
    });
    if (!selected || selected.length === 0) {
      return undefined;
    }
    if (!isPackageFile(selected[0].fsPath)) {
      throw new Error('A package manifest is named <name>.nxpackage.json or <name>.nxpackage.yaml.');
    }
    return selected[0].fsPath;
  }

  function signedPackageCopy(file) {
    const name = path.basename(file).replace(/\.nxpackage\.(json|yaml|yml)$/, '');
    const directory = path.join(path.dirname(file), 'signed');
    return { directory, file: path.join(directory, `${name}.json`) };
  }

  async function newPackage() {
    const rootPath = root();
    const name = await vscode.window.showInputBox({
      title: 'Package name',
      prompt: 'Lowercase letters, digits, - and _ (the file name and the name on the device)',
      validateInput: (value) => DRIVER_NAME.test(value) ? undefined : 'Must match [a-z0-9_-]{1,24}',
    });
    if (name === undefined) {
      return;
    }
    const form = await vscode.window.showQuickPick([
      { id: 'yaml', label: 'YAML', description: 'Converted to JSON on this machine before upload' },
      { id: 'json', label: 'JSON', description: 'The form the device reads' },
    ], { title: 'Package manifest format' });
    if (!form) {
      return;
    }
    const directory = path.join(rootPath, 'examples', 'nxpackages', name);
    const args = ['package', 'new', name, '--out', directory];
    if (form.id === 'yaml') {
      args.push('--yaml');
    }
    await runNxdev(args, `New package ${name}`);
    const document = await vscode.workspace.openTextDocument(
      path.join(directory, `${name}.nxpackage.${form.id}`),
    );
    await vscode.window.showTextDocument(document, { preview: false });
  }

  async function checkPackage() {
    const file = await selectPackageFile('Check a NexusAI package manifest');
    if (!file) {
      return;
    }
    await runNxdev(['package', 'check', file], `Check package ${path.basename(file)}`);
    vscode.window.showInformationMessage(`${path.basename(file)}: package manifest is valid.`);
  }

  async function pickKey(title) {
    const selected = await vscode.window.showOpenDialog({
      canSelectFiles: true,
      canSelectFolders: false,
      canSelectMany: false,
      title,
    });
    return selected && selected.length > 0 ? selected[0].fsPath : undefined;
  }

  async function signPackage() {
    const file = await selectPackageFile('Sign a NexusAI package manifest');
    if (!file) {
      return;
    }
    const key = await pickKey('Device config-signing key (Ed25519, .pem)');
    if (!key) {
      return;
    }
    const mldsa = await pickKey('Device config-signing key, ML-DSA-65 part');
    if (!mldsa) {
      vscode.window.showWarningMessage(
        'Not signed: both key parts are needed. A lab image built with NEXUSAI_ALLOW_CLASSICAL=1 is signed from the command line (sign-package --allow-classical).',
      );
      return;
    }
    await runNxdev(
      ['package', 'sign', file, '--key', key, '--mldsa-key', mldsa, '--out', signedPackageCopy(file).directory],
      `Sign package ${path.basename(file)}`,
    );
    vscode.window.showInformationMessage('Package signed. Nothing was uploaded.');
  }

  async function deployPackage() {
    const rootPath = root();
    const file = await selectPackageFile('Check and upload a NexusAI package');
    if (!file) {
      return;
    }
    const target = deviceTarget(settings(rootPath).device);
    const confirmation = await vscode.window.showWarningMessage(
      `Upload ${path.basename(file)} to ${target.host}:${target.port}? A package that adds tools, prompts, policies or agents is installed only after an Admin confirms on the device. The device lists its publisher as unverified.`,
      { modal: true },
      'Check and Upload',
    );
    if (confirmation !== 'Check and Upload') {
      return;
    }
    const args = ['package', 'push', file];
    const signed = signedPackageCopy(file).file;
    if (fs.existsSync(signed)) {
      args.push('--signed', signed);
    }
    try {
      await runNxdev(args, `Upload package ${path.basename(file)}`);
    } catch (error) {
      // nxdev exits 3 when the upload worked and the device waits for an
      // Admin; the output panel shows the line to type there.
      vscode.window.showWarningMessage(
        `${path.basename(file)} is not installed. If the output says "uploaded, NOT installed", an Admin confirms it on the device console.`,
      );
      throw error;
    }
  }

  async function openPackageGuide() {
    const document = await vscode.workspace.openTextDocument(
      path.join(root(), 'docs', 'development', 'packages.md'),
    );
    await vscode.window.showTextDocument(document, { preview: true });
  }

  async function openWorkflowGuide() {
    const document = await vscode.workspace.openTextDocument(
      path.join(root(), 'docs', 'development', 'workflows.md'),
    );
    await vscode.window.showTextDocument(document, { preview: false });
  }

  // Check on save: one diagnostic carrying the device's refusal code. The
  // check is offline (tools against the repository seed) and never deploys.
  const workflowDiagnostics = vscode.languages.createDiagnosticCollection('nexusai-workflow');
  context.subscriptions.push(workflowDiagnostics);
  async function diagnoseWorkflow(document) {
    const kind = isWorkflowFile(document.uri.fsPath) ? 'workflow'
      : isPackageFile(document.uri.fsPath) ? 'package' : undefined;
    if (document.uri.scheme !== 'file' || !kind) {
      return;
    }
    // The check runs the workspace's own Python tools: never in a workspace
    // the user has not trusted (package.json capabilities.untrustedWorkspaces).
    if (!vscode.workspace.isTrusted) {
      return;
    }
    let rootPath;
    try {
      rootPath = root();
    } catch {
      return;
    }
    const python = pythonExecutable(rootPath, settings(rootPath).pythonPath);
    try {
      await execFileAsync(python, [
        path.join(rootPath, 'tools', 'nxdev.py'), kind, 'check', document.uri.fsPath,
      ], { cwd: rootPath });
      workflowDiagnostics.delete(document.uri);
    } catch (error) {
      const refused = refusal(String(error.stderr || ''));
      if (!refused) {
        workflowDiagnostics.delete(document.uri);
        return;
      }
      const diagnostic = new vscode.Diagnostic(
        new vscode.Range(0, 0, 0, 1),
        `${refused.code}: ${refused.message}`,
        vscode.DiagnosticSeverity.Error,
      );
      diagnostic.source = `nxdev ${kind} check`;
      diagnostic.code = refused.code;
      workflowDiagnostics.set(document.uri, [diagnostic]);
    }
  }
  context.subscriptions.push(vscode.workspace.onDidSaveTextDocument(diagnoseWorkflow));
  context.subscriptions.push(vscode.workspace.onDidOpenTextDocument(diagnoseWorkflow));
  context.subscriptions.push(vscode.workspace.onDidCloseTextDocument(
    (document) => workflowDiagnostics.delete(document.uri),
  ));

  async function openDriverGuide() {
    const document = await vscode.workspace.openTextDocument(
      path.join(root(), 'docs', 'development', 'loadable-drivers.md'),
    );
    await vscode.window.showTextDocument(document, { preview: false });
  }

  const commands = {
    'nexusai.build': () => runMake(['build'], 'Build NexusAI kernel'),
    'nexusai.run': () => {
      const rootPath = root();
      const terminal = vscode.window.createTerminal({
        name: 'NexusAI QEMU',
        cwd: rootPath,
        shellPath: settings(rootPath).makePath,
        shellArgs: ['run'],
      });
      terminal.show();
    },
    'nexusai.runHvf': () => {
      const rootPath = root();
      const terminal = vscode.window.createTerminal({
        name: 'NexusAI QEMU HVF',
        cwd: rootPath,
        shellPath: settings(rootPath).makePath,
        shellArgs: ['run-hvf'],
      });
      terminal.show();
    },
    'nexusai.testHost': testHost,
    'nexusai.testCli': () => runMake(['test-cli'], 'NexusAI QEMU CLI tests'),
    'nexusai.driver.new': newDriver,
    'nexusai.driver.build': buildDriver,
    'nexusai.driver.deploy': deployDriver,
    'nexusai.driver.test': () => runMake(['test-nxdrv'], 'NexusAI driver host tests'),
    'nexusai.driver.list': () => runNxdev(['driver', 'list'], 'List device drivers'),
    'nexusai.app.new': newApp,
    'nexusai.app.check': checkAppProject,
    'nexusai.app.profile': newAppProfile,
    'nexusai.app.addMain': addAppMain,
    'nexusai.app.sign': signApp,
    'nexusai.app.deploy': deployApp,
    'nexusai.docs.appProfile': () => openFile(root(), 'docs', 'development', 'app-profile.md'),
    'nexusai.docs.appMedical': () => openFile(root(), 'docs', 'development', 'app-medical-access.md'),
    'nexusai.docs.mdm': () => openFile(root(), 'docs', 'development', 'mdm.md'),
    'nexusai.docs.bluetooth': () => openFile(root(), 'docs', 'development', 'bluetooth-python.md'),
    'nexusai.docs.sso': () => openFile(root(), 'docs', 'python_api', 'sso.md'),
    'nexusai.python.deploy': deployPython,
    'nexusai.rattle.new': newRattle,
    'nexusai.rattle.prove': proveRattle,
    'nexusai.rattle.build': buildRattle,
    'nexusai.rattle.deploy': deployRattle,
    'nexusai.docs.rattle': openRattleGuide,
    'nexusai.device.status': () => runNxdev(['status'], 'NexusAI device status'),
    'nexusai.device.console': () => openNxdevTerminal(['shell'], 'NexusAI Device Console'),
    'nexusai.device.exec': execDeviceCommand,
    'nexusai.workflow.new': newWorkflow,
    'nexusai.workflow.check': checkWorkflow,
    'nexusai.workflow.deploy': deployWorkflow,
    'nexusai.workflow.run': runWorkflow,
    'nexusai.docs.workflows': openWorkflowGuide,
    'nexusai.package.new': newPackage,
    'nexusai.package.check': checkPackage,
    'nexusai.package.sign': signPackage,
    'nexusai.package.deploy': deployPackage,
    'nexusai.docs.packages': openPackageGuide,
    'nexusai.docs.drivers': openDriverGuide,
  };
  for (const [command, handler] of Object.entries(commands)) {
    context.subscriptions.push(vscode.commands.registerCommand(command, async () => {
      try {
        await handler();
      } catch (error) {
        output.appendLine(`\n[NexusAI] ${error.message}`);
        vscode.window.showErrorMessage(error.message);
      }
    }));
  }

  const provider = new WorkflowProvider();
  context.subscriptions.push(vscode.window.registerTreeDataProvider('nexusai.workflow', provider));
  context.subscriptions.push(vscode.tasks.registerTaskProvider('nexusai', new NexusTaskProvider()));

  try {
    const rootPath = root();
    const status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 100);
    status.text = '$(circuit-board) NexusAI OS';
    status.tooltip = 'Show NexusAI device status';
    status.command = 'nexusai.device.status';
    status.show();
    context.subscriptions.push(status);
    output.appendLine(`NexusAI OS tools activated for ${rootPath}.`);
  } catch {
    // Commands provide the same explanation if invoked outside a NexusAI workspace.
  }
}

class WorkflowProvider {
  getTreeItem(item) {
    return item;
  }

  getChildren(item) {
    if (item) {
      return item.children || [];
    }
    return [
      group('Kernel', [
        action('Build Kernel', 'nexusai.build', 'tools'),
        action('Run in QEMU', 'nexusai.run', 'play'),
        action('Run in QEMU (Apple HVF)', 'nexusai.runHvf', 'play'),
        action('Run All Host Tests', 'nexusai.testHost', 'beaker'),
        action('Run QEMU CLI Tests', 'nexusai.testCli', 'beaker'),
      ]),
      group('Drivers', [
        action('New Driver Project', 'nexusai.driver.new', 'new-file'),
        action('Build Driver Package', 'nexusai.driver.build', 'package'),
        action('Build, Sign and Deploy Driver', 'nexusai.driver.deploy', 'cloud-upload'),
        action('Test Driver Toolchain', 'nexusai.driver.test', 'beaker'),
        action('List Device Drivers', 'nexusai.driver.list', 'list-flat'),
        action('Driver Development Guide', 'nexusai.docs.drivers', 'book'),
      ]),
      group('Agent Workflows', [
        action('New Workflow File', 'nexusai.workflow.new', 'new-file'),
        action('Check Workflow File', 'nexusai.workflow.check', 'check'),
        action('Check and Deploy Workflow File', 'nexusai.workflow.deploy', 'cloud-upload'),
        action('Run Installed Workflow', 'nexusai.workflow.run', 'play'),
        action('Workflow Guide', 'nexusai.docs.workflows', 'book'),
        action('New Package Manifest', 'nexusai.package.new', 'new-file'),
        action('Check Package Manifest', 'nexusai.package.check', 'check'),
        action('Sign Package (no upload)', 'nexusai.package.sign', 'key'),
        action('Check and Upload Package', 'nexusai.package.deploy', 'cloud-upload'),
        action('Package Guide', 'nexusai.docs.packages', 'book'),
      ]),
      group('Rattle Apps (experimental)', [
        action('New Rattle App', 'nexusai.rattle.new', 'new-file'),
        action('Check Rattle Proofs', 'nexusai.rattle.prove', 'verified'),
        action('Build Rattle App', 'nexusai.rattle.build', 'package'),
        action('Build, Deploy and Run Rattle App', 'nexusai.rattle.deploy', 'cloud-upload'),
        action('Rattle Guide', 'nexusai.docs.rattle', 'book'),
      ]),
      group('Device and Apps', [
        action('New App (template + libraries + skills)', 'nexusai.app.new', 'new-file'),
        action('Check App Project', 'nexusai.app.check', 'check'),
        action('Deploy and Run MicroPython Tool', 'nexusai.python.deploy', 'cloud-upload'),
        action('Add app.profile', 'nexusai.app.profile', 'new-file'),
        action('Add a Main (runs side by side)', 'nexusai.app.addMain', 'add'),
        action('Sign Python App (no upload)', 'nexusai.app.sign', 'key'),
        action('Deploy Python App', 'nexusai.app.deploy', 'cloud-upload'),
        action('app.profile Guide', 'nexusai.docs.appProfile', 'book'),
        action('Medical Access Guide', 'nexusai.docs.appMedical', 'book'),
        action('Bluetooth in Apps Guide', 'nexusai.docs.bluetooth', 'book'),
        action('App Sign-In (SSO) Guide', 'nexusai.docs.sso', 'book'),
        action('Device Management Guide', 'nexusai.docs.mdm', 'book'),
        action('Show Device Status', 'nexusai.device.status', 'pulse'),
        action('Open Device Console', 'nexusai.device.console', 'terminal'),
        action('Run Device Command', 'nexusai.device.exec', 'terminal'),
      ]),
    ];
  }
}

function group(label, children) {
  const item = new vscode.TreeItem(label, vscode.TreeItemCollapsibleState.Expanded);
  item.children = children;
  return item;
}

function action(label, command, icon) {
  const item = new vscode.TreeItem(label, vscode.TreeItemCollapsibleState.None);
  item.command = { command, title: label };
  item.iconPath = new vscode.ThemeIcon(icon);
  return item;
}

const TASKS = [
  { id: 'build', label: 'Build Kernel', args: ['build'], build: true },
  { id: 'run', label: 'Run in QEMU', args: ['run'] },
  { id: 'run-hvf', label: 'Run in QEMU (Apple HVF)', args: ['run-hvf'] },
  { id: 'test-drivers', label: 'Test Driver Toolchain', args: ['test-nxdrv'] },
  { id: 'test-cli', label: 'Run QEMU CLI Tests', args: ['test-cli'] },
  { id: 'test-nxdev', label: 'Test nxdev CLI', args: ['test-nxdev'] },
];

class NexusTaskProvider {
  provideTasks() {
    try {
      const rootPath = workspaceRoot(vscode.workspace.workspaceFolders);
      return TASKS.map((task) => createTask(rootPath, task));
    } catch {
      return [];
    }
  }

  resolveTask(task) {
    const definition = TASKS.find((candidate) => candidate.id === task.definition.task);
    if (!definition) {
      return undefined;
    }
    return createTask(workspaceRoot(vscode.workspace.workspaceFolders), definition);
  }
}

function createTask(rootPath, definition) {
  const config = vscode.workspace.getConfiguration('nexusai', vscode.Uri.file(rootPath));
  const task = new vscode.Task(
    { type: 'nexusai', task: definition.id },
    vscode.TaskScope.Workspace,
    definition.label,
    'NexusAI OS',
    new vscode.ProcessExecution(config.get('makePath', 'make'), definition.args, { cwd: rootPath }),
    [],
  );
  if (definition.build) {
    task.group = vscode.TaskGroup.Build;
  }
  return task;
}

function deactivate() {}

module.exports = { activate, deactivate };
