# Python on device (MicroPython)

## Runtime

A sandboxed MicroPython VM runs inside the kernel (`micropython` feature,
built from the bundled MicroPython source). A minimal fallback interpreter
exists when the VM is compiled out.

## Commands

- `python` — enter the interactive REPL (see below).
- `python <code...>` — run a one-liner.
- `python -c <code>` — run code (explicit form).
- `python run <path>` — execute a .py file from the kernel FS.
- `python -m pip <args...>` — pip through the Python front-end.

## pip

- `pip list` — installed modules.
- `pip install <path.py|https://.../module.py>` — install from the kernel
  FS or over HTTPS (TLS 1.3).
- `pip show <name>` / `pip uninstall <name>` — inspect / remove.

## Device-side library shims

The port ships standard-library shims that bridge into kernel services:
`agent_os` (OS control plane), `gui`, `camera`,
`grpc`, `fhir`, `cv2`-style helpers, and an `asyncio` subset. Scripts see
the same filesystem as the console (`ls`/`cat` paths). Not embedded: `cellular`. Stdlib: `gc`, `sys`, `json`, `struct`, `array`, `io`, `math`, `re`, `random`, `collections`, `binascii`, `hashlib`, `base64`.

Each shim's full API (functions, classes, constants, parameters) is
documented per module in the repo at `docs/python_api/` (host-side, not
in the image).

## REPL

`python` with no arguments enters the interactive REPL. The prompt is
` py>>> `; while a block is incomplete it becomes ` py... `.

- Multi-line blocks: block openers (`def`, `class`, `for`, `while`, `if`,
  `try`, `with`), unmatched brackets, and a trailing backslash continue onto
  the next line under the ` py... ` prompt; continuation lines are
  auto-indented. A blank line terminates and executes the block.
- Ctrl-C with a pending block discards it and prints `KeyboardInterrupt`.
- Tab completes keywords, module names, and attributes of imported modules;
  `import nexusdoc; nexusdoc.help("<module>")` prints handbook instructions
  for any shim. See the `python-api` handbook topic for the full quick
  reference.
- History is per-mode: Up in the REPL recalls only Python entries, and shell
  history never shows Python lines (or vice versa). Both modes are persisted
  by the kernel to `/var/log/console-command-history.log`, one line per
  entry with a `sh` / `py` prefix. Like everything in EFS2, the file
  survives reboot only with the provisioned-hmac persistence strategy —
  default images use a per-boot random FS key.
- `exit()` / `quit()` (or bare `exit` / `quit`) leave the REPL.

## Notes

- Installed modules are files in EFS2, so on default images (per-boot
  random FS key) they do not survive reboot — reinstall after boot or use
  the provisioned-hmac persistence strategy.
- The VM is a sandbox: kernel services are reached only through the shim
  layer, not raw memory.
