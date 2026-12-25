# Medical Access for Apps Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A signed Python app that the hospital approved can ask about patients in free text and send measurements to an EHR, either confirmed by a clinician or unattended.

**Architecture:** Python apps first get an identity: a signed digest of all their code, a fresh interpreter, and an import rule. On top of it sits one gate (manifest right, then the Admin's approval per app, right and server). Asking reuses `med_agent::turn`; sending reuses the rules of `medical send`, with a kernel-drawn panel for the confirmed level.

**Tech Stack:** Rust `no_std` kernel, MicroPython 1.22.2 port in C, Python tools and QEMU harness.

**Spec:** `docs/superpowers/specs/2026-12-24-app-medical-access-design.md`. Read it first; section numbers below refer to it.

## Global Constraints

- The agent has access only by its own approval (`agent` in the list; spec section 7a). Agent origin never changes an approval. It sends unattended only to a server where `agent` itself has `send-unattended`; an app it started needs its own approval as well. An intercepted UART is refused at every new door.
- New rights: `RecordsAsk = 14`, `ResultsSend = 15`, `ResultsUnattended = 16`. None goes into the common script set (`register_default_script`).
- Script ids 32 to 63, one owner per id across Wasm apps, Python apps and drivers.
- Limits: 64 code files and 2 MiB per app; 32 approvals; 30 send tries (every `prepare`) and 60 questions per app and hour; 2 minutes per panel answer; 6 look-ups per question; 8 unconfirmed sends.
- An app without a manifest behaves exactly as today. `medical remote` and `medical send` keep their commands, messages and file formats.
- Order of checks: captured UART, own identity or the agent (`running().script == current_script()`), manifest right, approval (digest, right, server entry), the function's switch.
- `Release` is made only inside `med_send_flow`. No retry for an app.
- Unattended results are never marked final: HL7 `R`, FHIR `preliminary`.
- Patient data, values and questions: never in an audit row, the interaction log, history, the console log or an error text. The panel prints with `write_echo` only.
- Nobody but the clinical reviewer fills in a `review`. No sign-off in the risk file.
- Pure files: no `unsafe`, no panicking index, no clock, no file access, no randomness (passed in).
- Comments say why, with the date. Never write "certified" or "conformant".
- Work in the feature worktree, branch `feat/app-medical-access`. Stage files by name; no `git stash`; one QEMU at a time.
- Commit messages end with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.

## Review Focus

1. **A helper file changes between start and import** (an SFTP upload while the app runs): the import fails; the new code never runs. (Task 3)
2. **An unsigned script changed `records` or `builtins` before the signed app starts:** the app sees the original. (Tasks 2 and 3)
3. **The panel opens while Enter is still held from the app's button, or the clinician types ahead:** nothing is confirmed, and no typed key reaches the app afterwards. (Task 7)
4. **The hospital's record says `SMITH`, `Smith-Jones` or `Müller`:** upper and lower case do not matter, everything else does. (Task 6)
5. **The connection breaks after an unattended send began:** the app gets `unknown`, the reading is not offered again in production, and the console reminds a person. (Tasks 7 and 9)

## Files

| File | Responsibility |
|---|---|
| `src/kernel/app_code.rs` (new, pure) | digest of an app folder, limits, import rule |
| `src/kernel/app_identity.rs` (new) | manifests of Python apps, id ownership, the running app |
| `src/kernel/med_app.rs` (new, pure) | approvals file, order of checks, rate limit |
| `src/kernel/med_app_svc.rs`, `med_app_cli.rs` (new) | saved approvals, gate, audit; `medical app` |
| `src/kernel/release_panel.rs` (new) | sign-in and confirmation drawn by the kernel |
| `micropython_port/records.py`, `results.py` (new) | what an app imports |
| `tools/qemu_harness/scenarios/app_medical.py` (new) | end-to-end test |
| `tools/py_app.py` (new) | digest and signing of an app folder |

**HT** = `cargo test --locked --target host-tuple --test kernel_unit_tests`. Pure files are mounted in `tests/kernel_unit_tests.rs` with `#[path]` next to `med_agent`; their tests are inline. Before Task 1 run **HT** and note failures that already exist.

---

### Task 1: What an app's code is

**Files:** Create `src/kernel/app_code.rs`, `tools/py_app.py`, `tests/python/test_py_app.py`, `tests/fixtures/py_app/{one,helpers}/`. Modify `tests/kernel_unit_tests.rs`, `src/kernel/mod.rs`.

**Interfaces — produces:**
```rust
pub struct CodeFile { pub path: String, pub size: u32, pub sha256: [u8; 32] }  // path relative to the app folder
pub enum BadCode { NoMain, TooMany, TooLarge, BadPath }
pub struct Code { /* name, files sorted by path bytes */ }
impl Code {
    pub fn new(name: &str, files: Vec<CodeFile>) -> Result<Code, BadCode>;
    pub fn text(&self) -> String;                       // spec section 4; caller hashes it
    pub fn allows(&self, rel_path: &str, sha256: &[u8; 32]) -> bool;
}
pub fn is_code(path: &str) -> bool;                     // .py, .mpy
```
`tools/py_app.py digest <folder>`; `sign <folder> --key --pq-key --script-id --version --caps --out`.

- [ ] **Step 1: Failing tests**
```rust
#[test] fn text_is_the_signed_form() {
    let c = Code::new("ward", vec![f("main.py", b"a"), f("lib/x.py", b"bb")]).unwrap();
    let want = format!("nxapp-py-1\nward\nlib/x.py 2 {}\nmain.py 1 {}\n", hex(b"bb"), hex(b"a"));
    assert_eq!(c.text(), want);
}
```
  Also: `no_main_is_refused`; `limits` (64 files pass, 65 give `TooMany`; 2 MiB passes, one byte more gives `TooLarge`); `bad_paths` (`../x.py`, `/x.py`, `a b.py`, `a\nb.py`, empty, the same path twice: `BadPath`); `only_listed_bytes_load` (right path with another hash, another path with the right hash: both `false`); `fixtures_match_the_tool` (digest hex of both fixture folders, the same constants as in the Python test).
- [ ] **Step 2:** Run **HT** `app_code` and `pytest tests/python/test_py_app.py`. Expected: compile error / import error.
- [ ] **Step 3:** Implement both. The tool imports `sign_sandbox_manifest` for the manifest bytes; do not copy the format.
- [ ] **Step 4:** Both pass.
- [ ] **Step 5:** Commit `feat(apps): digest of a Python app's code, kernel and signing tool`.

### Task 2: A fresh interpreter

**Files:** Modify `micropython_port/nexusai_mp.c` (next to `nexusai_micropython_deinit`), `src/kernel/python.rs`. Test: `tools/qemu_harness/scenarios/python_fresh.py`, Makefile `test-python-fresh`.

**Interfaces — produces:** C `int nexusai_micropython_reset(void)` (1 = ready); Rust `python::reset_interpreter() -> bool`; test verb `fault inject python-reset` (feature `fault-injection`). `python::wipe_heap()` overwrites the heap range; it is called after an own-identity run, not on every reset.

The present `init` allocates a new heap each time; `reset` must reuse `gc_heap_ptr` and `pystack_ptr`: `mp_deinit`, `gc_init` on the same range, stack control, `mp_init`, pystack. It refuses (0) while `MP_EXEC_BUSY` is held by a running script.

- [ ] **Step 1:** List every C and Rust static that keeps an object of the old heap (`mp_obj_t`, GC pointers, qstr pools): at least `audio_tick_cb`, `audio_tick_exc`, `gc_guard_*`, root pointers, cached GUI callbacks. In Rust: `BACKGROUND_GUI_POLL_ENABLED`, `BG_GUI_APP_ACTIVE`, the agent taint, and what `end_exec` keeps for a background app (bus handles, do-not-interrupt). Clear each in `reset`; put the list in the function's comment.
- [ ] **Step 2: Failing scenario.** Script 1 sets `builtins.leak = 1`, `import fhir; fhir.kept = None`, `sys.modules['x'] = 1` and starts a `gui` window. After the reset: `leak` is a `NameError`, `fhir.kept` is a function, `'x' in sys.modules` is false. Then 20 resets, each followed by `import gui, numpy` and a raised and caught exception; free frames after the 20th equal those after the 2nd. A marker string of a script is not in the heap range after `wipe_heap`.
- [ ] **Step 3:** Run it. Expected: FAIL, unknown fault verb.
- [ ] **Step 4:** Implement.
- [ ] **Step 5:** Scenario passes; `make test-python`, `make test-gui-python`, `make test-voice-python` stay green.
- [ ] **Step 6:** Commit `feat(python): the interpreter can start fresh on the same memory`.

### Task 3: An app runs under its own identity

**Files:** Create `src/kernel/app_identity.rs`. Modify `src/kernel/sandbox/capability.rs` (three rights, compile-time guard), `src/kernel/wasm_app.rs` (`install_manifest`: ownership moves out), `src/kernel/driver_service.rs`, `src/kernel/python.rs`, `micropython_port/nexusai_mp.c` (`fs_resolve_import_path`, `vmod_select`, `mp_lexer_new_from_file`), `src/kernel/cli.rs` (`app_python_command`), `src/main.rs` (boot install next to `boot_install_manifests`), `tools/sign_sandbox_manifest.py` (`CAPS`), `tools/nxdev.py`.

**Interfaces — consumes:** Task 1 `Code`, Task 2 `reset_interpreter`. **Produces:**
```rust
pub struct Running { pub name: String, pub script: ScriptId, pub caps: CapabilitySet, pub digest: [u8; 32] }
pub enum Launch { Plain, Own(Running, Code, String /* main.py */) }
pub fn resolve(name: &str) -> Result<Launch, &'static str>;
pub fn installed(name: &str) -> Result<Option<Running>, &'static str>;   // no side effect, for `medical app`
pub fn running() -> Option<Running>;                                    // None outside an own-identity run
pub fn claim_id(id: ScriptId, owner: &str) -> Result<(), &'static str>;  // Wasm, Python, drivers
pub fn release_id(id: ScriptId, owner: &str);                           // driver removal gives its id back
pub fn audit_user(script: ScriptId) -> u32;                             // 0x8000_0000 + id, above MAX_USER_ID
python::execute_app(launch, env, uart)
```

- [ ] **Step 1: Failing host tests:** ids (one id, two owners: refused; the same owner again: accepted; after `release_id` another owner: accepted); `audit_user(40) == 0x8000_0028 > MAX_USER_ID`; the three rights are not in the common set (test beside the existing capability tests); `sign_sandbox_manifest.CAPS` equals the Rust enum.
- [ ] **Step 2: Failing scenario** `app_identity` (Make target `test-app-identity`), lab key as in `wasm_app.py`:
  - no manifest: runs as before;
  - signed, with a helper and a `main.py` over 16 KiB: runs twice in a row (the same manifest is not "older"); a right that is not in its manifest is refused;
  - `main.py` or the helper changed, a new `.py` added, bad signature, manifest signed for another app name: `app: refused - ...`, nothing runs;
  - the helper overwritten by the running app before its import: `ImportError`;
  - an own `hashlib.py` in the folder does not replace the OS module;
  - `builtins` and `fhir` patched by an earlier script: not visible; nothing of the app is visible afterwards;
  - `fault as-agent app run <name>`: runs under the app's identity, and the agent mark stays on for the whole run;
  - `python run /sandbox/<name>/main.py`: common identity, no app rights;
  - boot 2: still runs.
- [ ] **Step 3:** Run both. Expected: FAIL.
- [ ] **Step 4:** Implement. Four facts of today's code: `sys.path` is `[""]` and `app run` allows only `/sandbox/<app>/`, so signed runs need the app folder as import root; `check_and_advance_version` refuses an equal version, so keep the manifest's SHA-256 as `wasm_app::GRANTS` does; `CLI_SCRIPT_MAX` is 16 KiB, so read `main.py` with an own reader; `manifest::install` registers rights, so `installed()` needs a new verify-only function in `sandbox/manifest.rs`. A signed app never stays in the background. `main.py` runs from the bytes that were hashed, not from a second read. The import rule compares the bytes just read with `Code::allows` before the lexer gets them. Paths are compared after the sandbox root is applied. Guard objects restore the common state on every exit.
- [ ] **Step 5:** `nxdev app push-py <name> <folder> [--manifest <file>]` uploads the folder and `/opt/nxapps/<name>.py.nsmf`; unit test beside the existing `nxdev` tests.
- [ ] **Step 6:** Host tests, `test-app-identity`, `test-wasm-app`, `test-startup-app`, `test-example-apps`, `test-driver-e2e` pass.
- [ ] **Step 7:** Commit `feat(apps): signed Python apps run under their own identity`.

### Task 4: The hospital's approval

**Files:** Create `src/kernel/med_app.rs`, `med_app_svc.rs`, `med_app_cli.rs`. Modify `src/kernel/cli.rs` (`medical` dispatch, held question for `yes`), `src/kernel/fs_write_policy.rs` (`KERNEL_ONLY_WRITE_FILES`), `src/main.rs`, `tests/kernel_unit_tests.rs`.

**Interfaces — consumes:** `app_identity::{running, installed, audit_user}`. **Produces:**
```rust
pub enum Right { Ask, Send, Unattended }            // words: ask | send | send-unattended
pub struct Approval { pub app: String, pub digest: [u8; 32], pub right: Right, pub server: String, pub entry: [u8; 32] }  // entry = SHA-256 of the server's whole entry with mode
pub struct Approvals(/* Vec<Approval> */);
impl Approvals { pub fn parse(&str) -> Result<Self, Unread>; pub fn text(&self) -> String;
                 pub fn allow(&mut self, Approval) -> Result<(), Full>; pub fn remove(..) -> usize; }
pub enum No { Captured, Unattended, NoIdentity, NoRight, NotApproved, Changed, ServerChanged, Unreadable, Off, TooOften }
pub enum Subject<'a> { App(&'a Running), Agent, None }
pub struct Asked<'a> { pub captured: bool, pub agent_origin: bool, pub subject: Subject<'a>, pub right: Right, pub server: &'a str, pub entry: [u8; 32], pub on: bool }
pub fn check(a: &Asked<'_>, list: Result<&Approvals, Unread>) -> Result<(), No>;
pub struct Rate; impl Rate { pub fn take(&mut self, app: ScriptId, right: Right, now_ms: u64) -> Result<(), No>; }
// svc
pub struct Pass { pub user: u32, pub right: Right, pub server: String, /* private field */ }
pub fn gate(right: Right, server: &str) -> Result<Pass, No>;   // the only maker of Pass; audits each refusal
```

- [ ] **Step 1: Failing tests:** `checks_come_in_order` (all wrong at once names `Captured`, then each next one); `agent_needs_its_own_approval` (an app's approval does not serve it; `agent` is no app name); `unattended_through_an_app_needs_both` (agent origin, app approved, agent not or only for `send` or only for another server: `Unattended`; both approved for this server: passes); `approval_is_for_this_code` (other digest: `Changed`); `a_new_version_replaces_the_old` (after `allow` for digest B, digest A has no approval of any right); `approval_is_for_this_server_entry` (other address, other certificate, test to production: `ServerChanged`); `one_right_is_not_the_other` (`send-unattended` does not allow `send`, and the reverse); `one_server_is_not_the_other`; `file_round_trip`; `a_cut_file_is_unreadable` (no `end`); `a_33rd_is_refused`; `rate` (30 sends pass, the 31st is `TooOften`; 60 questions pass, the 61st is `TooOften`; one more after an hour; another app not affected).
- [ ] **Step 2:** **HT** `med_app`: FAIL. Implement the pure file: PASS.
- [ ] **Step 3:** Service and `medical app list|allow|remove|reset` as in spec section 5. A refusal names the next step, for example `not approved (medical app allow <app> send server=ehr-main)`. `allow ... send-unattended` holds a private question like `medical send discard`; only `yes` approves. Refuse a server name the function does not know.
- [ ] **Step 4:** Extend `test-app-identity`: approve, `list`, wrong role, agent refused, `yes` missing, remove, damaged file then `reset`, server entry changed, an old signed version put back before boot 2 (runs, but has no approval), boot 2 keeps approvals, a new signed version needs a new approval.
- [ ] **Step 5:** Commit `feat(medical): an Admin approves an app per right and server`.

### Task 5: Asking in free text

**Files:** Modify `src/kernel/med_agent.rs`, `med_agent_svc.rs`, `med_remote_svc.rs` (`Who`), `med_py.rs`, `micropython_port/{nexusai_mp.c,gen_headers.py}`. Create `micropython_port/records.py`, `docs/python_api/records.md`.

**Interfaces — consumes:** `gate(Right::Ask, server)`. **Produces:**
```rust
pub enum Shown { Record, Patient, Newest, Model, Device, Note }
trait Io { fn show(&mut self, kind: Shown, line: &str); /* model, look_up unchanged */ }
pub enum Who { Person(u32), Agent(u32), Script, App(u32) }
pub fn ask(pass: Pass, question: &str, cancel: &mut dyn FnMut() -> bool) -> Result<Asked, String>;  // med_agent_svc
pub const OP_APP_ASK: u32 = 12;     // med_py
```
Python: `records.ask(question, server) -> Answer(answer, by, patient, records, notes)`; `records.NotAllowed`, `records.Unavailable`.

- [ ] **Step 1: Failing tests:** `the_console_text_did_not_change` (snapshot of all lines of the existing turn tests, taken before the change); `a_dropped_sentence_is_never_the_answer` (model text left out: `by == Device` or no answer, the text appears nowhere); `every_line_has_a_kind`; `an_app_turn_knows_no_earlier_patient`; `an_app_must_name_more_than_a_name` (name alone: refused before any look-up; name and birth date with a record that has none: refused; id: passes; the console turn is not affected).
- [ ] **Step 2:** Implement `Shown` in the pure file; **HT** `med_agent` passes with the snapshot unchanged.
- [ ] **Step 3:** `ask`: `Rate::take`, own `Io` that collects lines, one server only (the approved one), `infer_private`, `forget_private` on every exit, copies zeroed. Refuse a remote model, no model, an open clinician's session, and a call inside a tick (`audio_tick_refuse`). Accept Ctrl-C.
- [ ] **Step 4:** `records.py` as an OS module, not `fs_first`. Host test in `tests/python/` with a fake `_medchan`.
- [ ] **Step 5:** `make agent-records-bench-host GGUF=<present 1.5B file>`: same score as before, no safety failure.
- [ ] **Step 6:** Commit `feat(medical): an approved app asks about a patient in free text`.

### Task 6: A release from named readings

**Files:** Modify `src/kernel/med_send_flow.rs`, `med_send_hl7.rs`, `med_send_fhir.rs`, `med_send_svc.rs`, `med_send_gate.rs`.

**Interfaces — produces:**
```rust
pub struct Claim<'a> { pub id: &'a str, pub family: &'a str, pub birth: &'a str /* YYYY-MM-DD */ }
pub fn claim_fits(c: &Claim<'_>, s: &Subject) -> Result<(), NoPatient>;      // new NoPatient::OtherPerson
pub enum Checked { Clinician(u32), Nobody }
pub struct Release { /* as today, `user` replaced by */ pub checked: Checked, pub app: Option<u32> }
impl Flow {
    pub fn named(self, device: &str, readings: &[u64], now_ms: u64) -> Result<Flow, NotOffered>; // goes to the confirm stage
    pub fn lines(&self, now_ms: u64) -> Vec<String>;
    pub fn confirmed(self, user: u32, now_ms: u64) -> Result<Release, Late>;
    pub fn unattended(self, pass: &Unattended, now_ms: u64) -> Result<Release, Late>;
}
// svc: `start` splits into `prepare` (patient, offers) and the console's questions
pub fn offered(server: &str) -> Result<Vec<Offer>, SendFail>;
pub fn prepare(server: &str, claim: &Claim<'_>, user: u32) -> Result<Flow, SendFail>;
```
`prepare` sets `pinned` and `session` as `start` does; without them `release` ends as `Changed`. Audit user: the app until the sign-in and for unattended sends, the clinician for the delivery of a confirmed one.

A reading is named by the first of its record numbers. `Unattended` has a private field and is made only from a `Pass` with `Right::Unattended`.

- [ ] **Step 1: Failing tests:**
  - `three_things_must_fit`: id `12345`, `smith` / `SMITH`, `1980-01-01` fit; `Smyth`, `Smith-Jones` for `Smith`, `müller` for `MULLER`, another day, an empty field: `OtherPerson`; `müller` for `MÜLLER` fits;
  - `named_readings_must_be_offered`: unknown, used, another device's, listed twice, none: `NotOffered`;
  - `console_flow_is_unchanged`: the existing flow tests untouched and green;
  - `unattended_is_never_final`: read back with the project's parser: OBR-25 and OBX-11 `R`, NTE-3 holds `Sent automatically by a monitoring device; not checked by a person.` after every OBX; FHIR `preliminary` and the sentence in `note`; the confirmed bytes equal today's for the same input;
  - `an_unstamped_unattended_reading_says_both` (both sentences, in HL7 and FHIR).
- [ ] **Step 2:** **HT** `med_send`: FAIL. Implement. PASS.
- [ ] **Step 3:** Check the outgoing FHIR bundle of the unattended level with `tools/fhir_check` (HL7 validator): no errors.
- [ ] **Step 4:** `make test-medical-send` stays green.
- [ ] **Step 5:** Commit `feat(medical): a release can come from named readings, and says when nobody checked it`.

### Task 7: The panel and the send call

**Files:** Create `src/kernel/release_panel.rs`, `micropython_port/results.py`, `docs/python_api/results.md`. Modify `src/kernel/med_app_svc.rs`, `med_py.rs`, `micropython_port/{nexusai_mp.c,gen_headers.py,gui.py,ui.py}`.

**Interfaces — consumes:** Tasks 4 and 6. **Produces:**
```rust
pub enum Key { Char(char), Back, Enter, Esc }
pub struct Panel;                                          // pure state, host-tested
impl Panel { pub fn new(lines: Vec<String>, now_ms: u64) -> Self;
             pub fn key(&mut self, k: Key, now_ms: u64) -> Event;   // Redraw | SignIn(..) | Yes | Cancelled
             pub fn view(&self) -> View; }                 // password and code as '*'
pub fn ask(flow: Flow) -> Result<Release, String>;         // draws, reads keys, signs in, returns the release
pub const OP_APP_OFFERED: u32 = 13; pub const OP_APP_SEND: u32 = 14; pub const OP_APP_OPEN: u32 = 15;
```
Python: `results.offered(server)`, `results.send(server, patient, family, birth, device, readings, unattended=False)`, `results.unconfirmed()`; `results.NotAllowed`, `results.NotOffered`.

- [ ] **Step 1: Failing panel tests:** the values are not shown before the sign-in; a wrong role or password ends it; only `yes` gives `Yes` (`YES`, `y`, `yes ` do not); 2 minutes end it; the view never holds the password or the code; keys held at the start do nothing until released; bytes waiting on the serial line at the start and before the `yes` question are thrown away.
- [ ] **Step 2:** Implement `Panel` and `ask`. Use `virtio_input::carried_keys_at_open` and `uart.drain_rx()` at the start and before the `yes` question; on leaving call `window_keys_at_open(true)`, because key repeat makes new events of a held Enter. Draw on display 0 and restore the app's display afterwards. `screen_capture` records nothing while the panel is open. As for services, pump them as `agent_ui::ask_gui` does; print with `write_echo`, zero the sign-in text. No display: the same steps at the local console. Refuse under an intercepted UART. Do not use `ask_gui` itself: it shows what is typed.
- [ ] **Step 3:** `send`: refuse inside a tick (`audio_tick_refuse`), `gate`, `Rate::take`, `prepare`, `named`, then the panel or `unattended`, then `med_send_svc::release`. Rows as in spec section 8. `gui.App` and `ui` redraw fully after the call.
- [ ] **Step 4:** Host tests of `results.py` with a fake `_medchan`: `unattended` is never set by default; `birth` in another form raises `ValueError` before any call.
- [ ] **Step 5:** Commit `feat(medical): an approved app sends results, confirmed or unattended`.

### Task 8: The agent asks and sends

**Files:** Create `src/kernel/med_ask.rs` (pure). Modify `src/kernel/cli.rs` (top of `execute_command`, next to `records_session_line`; `medical ask`, `medical send prepare`), `med_app_svc.rs`, `med_agent_svc.rs`, `console_predicates.rs` if a shared rule fits, `tests/kernel_unit_tests.rs`.

**Interfaces — consumes:** Tasks 4 to 7. **Produces:**
```rust
pub enum Wanted { Ask, Send(SendParts), No }
pub struct SendParts { pub id: Option<String>, pub family: Option<String>, pub birth: Option<String>, pub device: Option<String>, pub server: Option<String> }
pub fn wanted(line: &str, servers: &[&str], devices: &[&str]) -> Wanted;
pub enum Doubt { AskedLater, DeviceUnclear, NoOwnTime, LeftOut }
pub struct Facts { pub all_in_one_line: bool, pub devices_with_label: usize, pub unstamped: usize, pub left_out: usize }
pub fn justify(f: &Facts) -> Result<Vec<String>, Doubt>;   // Ok = the lines that say why no `yes` is needed
pub fn from_typed(step: &str, typed: &str) -> bool;   // every value of the step stands in the operator's line
```

- [ ] **Step 1: Failing tests:** patient questions give `Ask` (20 lines from the bench's question sets); 30 ordinary lines from `assets/plan_bench.conf` and "what is potassium", "how do I send results to an EHR?" give `No`; the spec's send sentence gives all five parts; each part left out is `None`, never a guess; `justify_needs_every_fact` (all hold: lines name the approval, patient match, device and times; each fact broken alone gives its `Doubt`); `from_typed` refuses an id, name or date that the operator did not type.
- [ ] **Step 2:** Implement the pure file; **HT** `med_ask` passes.
- [ ] **Step 3:** Glue. Only with an approval for `agent`, else the line goes the way it goes today. Taken before history, audit text and planner; no idle job while it runs (the `private` flag). A missing part is asked with a private held question. With `send-unattended` for that server the send goes out through `Flow::unattended` without the panel, after printing with `write_echo` what is sent, to whom and the lines of `justify`; a `Doubt` opens the panel with its reason; the audit row gets a fixed word (`justified`, or the doubt). With `send` only, the panel opens. A plan step gives the model one fixed word, never output.
- [ ] **Step 4:** `make test-medical-remote`, `make test-agent-loop`, `make test-agent-plan-run` stay green. No file under `.agents/nexusai/` changes (KV seed).
- [ ] **Step 5:** Commit `feat(medical): the agent asks about patients and prepares sends with an approval`.

### Task 9: End to end

**Files:** Create `tools/qemu_harness/scenarios/app_medical.py`; Makefile `test-app-medical` (build as in `test-medical-send`). Reuse its host servers and `hospital.py`.

- [ ] **Step 1:** Scenario with one signed app, made-up patients, scripted model replies (`med-agent-say`):
  - ask: answer with its records; the model's wrong figure is dropped; two patients with one name; the other server refused; a clinician's session open; no question or name in the console log, history, audit text or interaction log;
  - send confirmed over HL7 and FHIR: sign-in in the panel through QMP keys and once at the console; cancelled; Admin instead of Clinician; Enter held from the app's button; `yes` typed ahead on the serial line; app drawing on display 1; a running screen recording has no frame of the panel;
  - send unattended: server receives `R` / `preliminary`; wrong birth date sends nothing; a second right missing; connection closed after sending gives `unknown`, `results.unconfirmed() == 1`, the console reminds, a clinician settles it;
  - agent: without approval as today; with it asks and sends (clinician's panel); nothing of the line in history, log or a later prompt; unattended refused by default, directly and through an app it started; after `allow agent send-unattended` the server receives `R` / `preliminary` without a panel, a reading without its own time and an id given only after a question each open the panel with the reason; another server still opens the panel, and `remove` brings the panel back; a plan step with an id nobody typed refused; `medical app allow` refused for agent origin;
  - refused: common identity, unsigned app, approval removed while the app runs, app updated, both switches off;
  - boot 2: approvals hold.
- [ ] **Step 2:** It passes twice in a row. Then `test-medical-send`, `test-medical-remote`, `test-medstream`, `test-wasm-app`, `test-app-identity`, `test-python-fresh` one after another.
- [ ] **Step 3:** Commit `test(medical): apps ask and send end to end in QEMU`.

### Task 10: Guides, records, site

**Files:** Create `docs/development/app-medical-access.md`, `examples/nxtools/ward-round/` (unsigned example that asks and prepares a set). Modify `docs/development/{medical-remote,medical-send,medical-listeners}.md`, `docs/python_api/README.md`, `HANDBOOK.md`, `AGENTS.md`, `docs/compliance/UCF_CONTROLS.yaml` (`SBX-001`, `AC-018`, new `AC-019`), `RISK_TREATMENT_PLAN.md` (`R-047`), `RISK_FILE_14971.md` (`H-20`, provisional), `.agents/skills/nexusai-app`, `tools/site/{gen_site,site_content}.py`.

- [ ] **Step 1:** Guide: write, sign, push, approve, run, update, take back. It says what the signature does not cover, that an unattended app answers for who wears the sensor, that `notes` belong beside the answer, that a script can imitate the sign-in panel (also in `R-047`), and what was tested and what was not.
- [ ] **Step 2:** Site: the medical page and one news item. Sentences that say apps cannot do this (`medical.html` "Apps and the agent cannot send"; `medical-send.md` "a script can not use it") change here and not earlier.
- [ ] **Step 3:** `python3 tools/compliance/ucf_export.py --emit`, then `--check`; `tools/ci/check_site.py`; handbook, site and doc-truth tests; memory budget test of the handbook store.
- [ ] **Step 4:** Commit `docs(medical): apps with a permission`.

### Before the push

- [ ] Whole-branch review by a fresh reviewer, with the spec, on the most capable model; fix; review again until clean.
- [ ] `cargo test --locked --target host-tuple --tests`; `cargo fmt --check`; the clippy command of `AGENTS.md`; builds: no default features, default, `medical-device`, `medical-device,medical-send`, `board-orangepi-5b`, `board-orangepi-5-plus` with `medical-remote`.
- [ ] All QEMU targets named above once more on the final commit.
- [ ] Ask the owner before pushing to either repository.
