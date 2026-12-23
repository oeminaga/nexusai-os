# Send Results to EHR Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A clinician at the local console releases a device's measurements for one confirmed patient to a hospital's EHR, over HL7 v2 or FHIR.

**Architecture:** Pure leaf modules hold every rule (settings, eligibility, flow, both message formats) and are tested on the host. One glue module does network, keys, files and audit; one module does the console. The connection code of `medical remote` moves into a shared module that both functions use.

**Tech Stack:** Rust `no_std` kernel, existing TLS 1.3 / MLLP / SMART client code, Python QEMU harness.

**Spec:** `docs/superpowers/specs/2026-12-23-send-results-to-ehr-design.md` (approved 2026-12-23). Read it first; section numbers below refer to it.

## Global Constraints

- Feature `medical-send = ["medical-remote", "ieee-11073"]`, in no bundle and no board image. Without it, behaviour does not change.
- Off at first boot. Local console only. Refuse agent origin, scripts and intercepted output before the sign-in is read.
- Release, `retry`, `discard`: role Clinician only. Settings: Admin only. `test`: either. `status`, `list`: no sign-in.
- Limits: readings at most 15 minutes old; stamp within 5 minutes of receipt; 2 minutes per answer; 8 unconfirmed sends; 45 s per request; 8 entries; 16 device labels.
- New destinations start as `mode=test`. `production` needs a reviewed code table and, for HL7, `lookup=`.
- Only the exact word `yes` sends. No automatic retry.
- Patient data and values go out with `write_echo` only. Never in an audit row, the interaction log, history, the console log or an error text.
- `medical remote` stays read-only and keeps its commands, messages, file formats and keys.
- Nobody but the clinical reviewer fills in `review` in the code table. No assistant does.
- Pure files: no `unsafe`, no panicking index, no clock, no file access, no randomness (passed in).
- Comments say why, with the date. Never write "certified" or "conformant".
- Work in a new worktree. Another session has open edits in `~/OS` (`cli.rs`, `hl7_store.rs`, `med_chan*.rs`, `UCF_CONTROLS.yaml`, handbook files): do not touch them there, and rebase on `main` after they land. Stage files by name.
- Commit messages end with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.

## Review Focus

1. **The admission list is locked for a moment** (`with_records` gives `None`): say "try again"; never treat it as "patient not on the list". (Task 6)
2. **New readings arrive, or the device is dropped from the store, while the clinician is choosing:** the numbers still mean the readings shown. (Task 4)
3. **A name has accents or non-Latin letters:** it is sent unchanged as UTF-8 and MSH-18 says so. (Task 5)
4. **A reading just before midnight, or an offset that changes the date:** the date sent is right. (Task 3)
5. **The value is `36.50` or `97.0`:** the digits sent are the digits received. (Tasks 5 and 8)

## Files

| File | Responsibility |
|---|---|
| `src/kernel/med_link.rs` (new) | one connection to a hospital server: keys, trust, TLS, MLLP, HTTPS, SMART sign-in |
| `src/kernel/med_send.rs` (new, pure) | entries, settings file, code table, which readings are offered |
| `src/kernel/med_send_flow.rs` (new, pure) | patient check, the questions, outcomes and unconfirmed sends |
| `src/kernel/med_send_hl7.rs` (new, pure) | `ORU^R01` out, `ACK` in |
| `src/kernel/med_send_fhir.rs` (new, pure) | patient search, `Bundle` out, reply in, `/metadata` check |
| `src/kernel/med_send_svc.rs` (new) | state, files, network, audit |
| `src/kernel/med_send_cli.rs` (new) | `medical send ...` and its prompts |
| `assets/medical/send_codes.json` (new) | code table |
| `tools/qemu_harness/scenarios/medical_send.py` (new) | end-to-end test |

Host test command, called **HT**: `cargo test --locked --target host-tuple --test kernel_unit_tests`

Pure modules are mounted in `tests/kernel_unit_tests.rs` next to `med_remote` with `#[path]`; their tests are inline. Before Task 1, run **HT** and write down any failure that already exists.

---

### Task 1: Source data that can be trusted

**Files:** Modify `src/kernel/ieee11073_obs.rs`, `src/kernel/hl7_msg.rs`, `src/kernel/hl7.rs` (tests inline or in `kernel_unit_tests.rs` where each file's tests already are).

**Produces:**
- `Obs.bad_stamp: bool`: a stamp was sent and did not decode. `Obs.time` is unchanged.
- `Rec.number: u64`: unique since boot across all agents, never reused, also after an agent is evicted or `clear`. `Rec.report: u64`: equal for all values of one `Store::record` call.
- `PatientId.authority_oid: Txt<64>`: CX.4.2 when CX.4.3 is `ISO`, else empty. Longer than 64 = empty, never a refusal.

- [ ] **Step 1: Write the failing tests**
  - `bad_stamp_is_not_no_stamp`: a blood-pressure fixed report with stamp byte `0xFA` gives `time == None && bad_stamp`; the pulse-oximeter report without a stamp gives `time == None && !bad_stamp`.
  - `record_numbers_never_repeat`: record from 9 agents (one more than `MAX_AGENTS`), `clear()`, record again; all `number`s seen are distinct and rising. Two values in one call share `report`; the next call has another.
  - `authority_oid_is_kept`: PID-3 `12^^^HOSP&1.2.3.4&ISO^MR` gives authority `HOSP`, oid `1.2.3.4`; `12^^^&1.2.3.4&ISO` gives empty authority and the oid; type `DNS` gives an empty oid.
  - `field_cannot_start_a_segment`: `build_oru_r01_at` with `patient_last = "A\rOBX|9"` and a unit `"kg\n"` yields as many `\r` as segments and no `\n`.
- [ ] **Step 2: Run** HT `bad_stamp`, `record_numbers`, `authority_oid`, `field_cannot`. Expected: compile errors, and a failure for the last.
- [ ] **Step 3: Implement.** The stamp flag is set in `Acc::apply` and copied in `emit`. Counters live in `Store`. In `hl7.rs::write_escaped` a control character becomes a space. `same_as` and `OrderKey` keep comparing the namespace only.
- [ ] **Step 4: Run** the full HT. Expected: PASS, existing HL7, FHIR and 11073 tests unchanged.
- [ ] **Step 5: Commit** `medical: keep stamp state, record numbers and authority OID; no segment from a field`

---

### Task 2: Shared connection code

**Files:** Create `src/kernel/med_link.rs`. Modify `src/kernel/med_remote_svc.rs`, `src/kernel/mod.rs` (feature `medical-remote`).

**Produces:**

```rust
pub struct Keys { /* smart P-384, tls P-256, cert */ }      // Clone, zeroized on drop
pub fn make_keys() -> Result<Keys, LinkFail>;
pub fn load_keys(path: &str) -> Option<Keys>;
pub fn save_keys(path: &str, k: &Keys) -> bool;
impl Keys { pub fn jwks(&self) -> Result<String, LinkFail>; pub fn cert_der(&self) -> &[u8]; }

pub enum LinkFail { Busy, NoClock, NoNetwork, Dns, Connect, Tls, Cert(&'static str), Http(u16),
    SignIn(u16), Closed, TooLarge, Cancelled, TimedOut, Discovery, TokenElsewhere, Token, Answer, Internal }

pub struct Running;                        // device-wide guard shared by both functions
impl Running { pub fn start() -> Result<Running, LinkFail>; }

impl Link {
    pub fn new(keys: Keys, trust: Trust) -> Link;            // 45 s budget from here
    pub fn http(&mut self, to: &Url, path: &str, method: &[u8], headers: &[(&str, &str)], body: &[u8]) -> Result<String, LinkFail>;
    pub fn sign_in(&mut self, base: &Url, client: &str, scope: &str, at: Option<&Url>) -> Result<(String, u64), LinkFail>;
    pub fn mllp(&mut self, host: &str, port: u16, message: &[u8]) -> Result<Vec<u8>, LinkFail>;
    pub fn handshake(&mut self, host: &str, port: u16) -> Result<(), LinkFail>;   // new: both certificates, no message
    pub fn may_have_arrived(&self) -> bool;                  // about the last http/mllp call
}
```

`may_have_arrived` is reset at the start of each call. MLLP: true from the moment the frame is given to TLS. HTTPS: false only for `NoNetwork`, `Dns`, `Connect`, `Tls` and `Cert`; true for every other error, also for an abort whose moment is unknown.

- [ ] **Step 1:** Put `LinkFail` and the pure HTTPS decision `pub fn arrived_after(f: LinkFail) -> bool` in `med_remote.rs`, which the host tests already mount; `med_link.rs` re-exports `LinkFail`. Test `only_early_failures_did_not_arrive` checks all variants.
- [ ] **Step 2: Run** HT `only_early`. Expected: compile error.
- [ ] **Step 3:** Move the code. The key file format (`NXRMKEY1`) stays. `med_remote_svc::Fail` keeps its variants and exact texts and gets `From<LinkFail>`. With TLS 1.3 a server can refuse the client certificate just after the handshake, so `handshake` waits up to 2 s for an alert before it reports success.
- [ ] **Step 4: Run** HT; `cargo build --target aarch64-unknown-none --features medical-device`; `make test-medical-remote`. Expected: all pass without any change to that scenario.
- [ ] **Step 5: Commit** `medical: share the hospital connection code`

---

### Task 3: Entries, code table and which readings are offered

**Files:** Create `src/kernel/med_send.rs`, `assets/medical/send_codes.json`. Modify `Cargo.toml` (feature), `src/kernel/mod.rs`, `tests/kernel_unit_tests.rs`, `src/kernel/med_remote.rs` (make `host_port`, `parse_hex32`, `printable`, `parse_exact_url` `pub(crate)`).

**Produces:**

```rust
pub enum Mode { Test, Production }
pub enum Dest {
    Hl7 { host: String, port: u16, app: String, facility: String, authority: String, lookup: Option<String>, mode: Mode },
    Fhir { base: Url, client: String, scope: String, idsystem: String, authority: Option<String>, token: Option<Url>, mode: Mode },
    Pdq { host: String, port: u16, app: String, facility: String },
}
pub struct Entry { pub name: String, pub trust: Trust, pub dest: Dest }
pub struct DeviceId { pub peer: [u8; 32], pub sys_id: [u8; 8] }
impl DeviceId { pub fn short(&self) -> String; }             // 12 hex digits of sha256(peer || sys_id)
pub struct Conf { pub on: bool, pub offset_min: Option<i16>, pub entries: Vec<Entry>, pub labels: Vec<(DeviceId, String)> }
pub fn parse_entry(words: &[&str]) -> Result<Entry, Bad>;    // after `medical send add`
pub fn parse_offset(s: &str) -> Result<i16, Bad>;            // "+01:00"; -12:00..=+14:00, quarter hours
pub fn label_ok(s: &str) -> bool;                            // 1..=24 of [A-Za-z0-9_-]
pub fn conf_render(c: &Conf) -> String;                      // "nxsend 1" ... "end"
pub fn conf_parse(t: &str) -> Result<Conf, Bad>;
pub fn may_send(e: &Entry, c: &Conf, reviewed: bool) -> Result<(), Bad>;

pub struct Codes { pub reviewed: bool, /* rows */ }
pub fn codes_parse(json: &str) -> Result<Codes, Bad>;

pub struct Raw { pub number: u64, pub report: u64, pub handle: u16, pub person: u16, pub code: u16,
    pub unit: u16, pub value: String, pub finite: bool, pub time: Option<AbsTime>, pub bad_stamp: bool, pub rx_unix: u64 }
pub struct Part { pub loinc: String, pub also: Vec<String>, pub mdc: u32, pub name: String, pub value: String, pub ucum: String }
pub struct Reading { pub numbers: Vec<u64>, pub name: String, pub panel: Option<String>, pub parts: Vec<Part>,
    pub at_unix: u64, pub stamped: bool }
pub enum Left { Old, Clock, BadStamp, NoOffset, NotANumber, Person, NoCode, HalfPressure, Used, Repeat }
pub fn offered(raw: &[Raw], codes: &Codes, offset_min: Option<i16>, now_unix: u64, used: &dyn Fn(u64) -> bool)
    -> (Vec<Reading>, Vec<(Left, usize)>);
```

Code table shape: `{"format":"nxsendcodes/1","review":null,"rows":[{"mdc":19384,"loinc":"59408-5","also":["2708-6"],"name":"SpO2","units":{"544":"%"}}, ...],"pressure":{"panel":"85354-9","systolic":18949,"diastolic":18950,"mean":18951}}`. A review is `{"name":"...","date":"YYYY-MM-DD"}`. Rows are those in section 5; unit codes are in `ieee11073_obs::unit_name`.

- [ ] **Step 1: Write the failing tests**
  - `entries_round_trip`: one of each kind through `conf_render` / `conf_parse`; a file without `end`, with a repeated name or a ninth entry is an error.
  - `new_entry_is_a_test_entry`: no `mode=` gives `Mode::Test`.
  - `scope_allows_only_what_sending_needs`: accepted are `system/Patient.` with `read|r|s|rs` and `system/Observation.` with `c|cs|write`; refused are `system/*.c`, `system/Observation.cruds`, `system/Patient.write`, `user/Observation.c`. Default is `system/Patient.rs system/Observation.c`.
  - `production_needs_review_and_lookup`: `may_send` refuses HL7 production without `lookup=`, with a `lookup=` naming no `Pdq` entry, and either kind with `reviewed == false`; test mode passes all three.
  - `shipped_table_is_not_reviewed_and_parses`: `include_str!` of the asset; `reviewed == false`; no row for 29112, 57680 or 19232.
  - `offered_rules`: one case per `Left` variant, each with a neighbour that is offered. Edges: 900 s old is offered, 901 s is not; stamp 300 s off is offered, 301 s is not; no offset with an unstamped reading is offered.
  - `offset_crosses_midnight`: stamp 2026-12-24 00:01, offset +01:00, received 2026-12-23T23:01:30Z gives `at_unix` of 2026-12-23T23:01:00Z.
  - `pressure_is_one_reading`: systolic, diastolic and mean of one report and handle give one `Reading` with three parts and panel `85354-9`; the same values from two reports give `HalfPressure`.
  - `repeats_count_once_only_when_stamped`.
- [ ] **Step 2: Run** HT `med_send`. Expected: compile error.
- [ ] **Step 3: Implement.** Reuse `med_remote::{Trust, Url, parse_url, show_url}`. `value` is carried as text from `ieee11073_obs::fmt_value`, never through a float.
- [ ] **Step 4: Run** HT `med_send`, then a build with and one without `medical-send`. Expected: PASS.
- [ ] **Step 5: Commit** `medical send: entries, code table, eligible readings`

---

### Task 4: Patient check, questions and outcomes

**Files:** Create `src/kernel/med_send_flow.rs`; mount it in `mod.rs` and `kernel_unit_tests.rs`.

**Consumes:** `Reading`, `Mode`, `DeviceId` (Task 3); `hl7_msg::Patient`.

**Produces:**

```rust
pub struct Subject { pub id: String, pub authority: String, pub authority_oid: String, pub id_type: String,
    pub family: String, pub given: String, pub birth: String /* YYYYMMDD */, pub sex: String,
    pub visit: Option<String>, pub fhir_id: Option<String> }
pub enum NoPatient { NotFound, Several, Inactive, Deceased, Discharged, NoBirth, OtherAuthority, Disagree }
pub struct Listed { pub patient: Patient, pub visit: String, pub discharged: bool }
pub fn subject(id: &str, authority: &str, list: &[Listed], looked_up: Option<&[Patient]>) -> Result<Subject, NoPatient>;
pub fn agree(s: &Subject, list: &[Listed], authority: &str) -> Result<(), NoPatient>;   // FHIR subject against the list

pub struct Offer { pub device: DeviceId, pub label: String, pub readings: Vec<Reading>, pub left: Vec<(Left, usize)> }
pub struct Flow { /* dest name, mode, user, subject, offers, stage, deadline */ }
pub enum Step { Ask(Vec<String>), Send(Release), Ended(&'static str) }
pub struct Release { pub dest: String, pub mode: Mode, pub user: u32, pub subject: Subject, pub label: String, pub readings: Vec<Reading> }
impl Flow {
    pub fn start(dest: &str, mode: Mode, user: u32, subject: Subject, offers: Vec<Offer>,
        offset_min: Option<i16>, now_unix: u64, now_ms: u64) -> (Option<Flow>, Step);
    pub fn answer(self, line: &str, now_ms: u64) -> (Option<Flow>, Step);
}

pub enum Outcome { Accepted, Refused(String), NotSent, Unknown }
pub struct Pending { pub n: u32, pub dest: String, pub mode: Mode, pub reference: String, pub body: Vec<u8>, pub numbers: Vec<u64> }
pub struct Outbox { /* pending <= 8, used numbers */ }
impl Outbox {
    pub const fn new() -> Self;
    pub fn has_room(&self) -> bool;
    pub fn first(&mut self, p: Pending, o: &Outcome);
    pub fn retried(&mut self, n: u32, o: &Outcome);
    pub fn discard(&mut self, n: u32) -> bool;
    pub fn used(&self, number: u64) -> bool;
    pub fn forget_below(&mut self, oldest_kept: u64);     // keeps `used` bounded
    pub fn get(&self, n: u32) -> Option<&Pending>;
    pub fn unconfirmed(&self) -> usize;
}
```

- [ ] **Step 1: Write the failing tests**
  - `subject_rules`: one test per `NoPatient` variant. With a lookup: exactly one patient whose ID is equal byte for byte and whose authority or OID equals `authority`; a list entry with another birth date or sex gives `Disagree`; an empty sex on one side does not. A discharged stay does not matter when the lookup found the patient, and then gives no visit number. Without a lookup the list alone decides.
  - `flow_happy_path`: start asks for the device even with one device; `1`, then `1 2`, then `yes` gives `Step::Send` with exactly those readings.
  - `only_yes_sends`: `y`, `YES`, `yes please`, an empty line and `cancel` give `Ended` at the last question; `0`, `9`, `1 1`, `all` give `Ended` at the choice.
  - `answers_expire`: at 120 000 ms the answer counts; at 120 001 ms every line, `yes` too, gives `Ended`.
  - `list_is_frozen`: `Release.readings` equals the offered copy; the flow has no access to the store.
  - `prompt_shows_date_when_not_today`: a reading from the day before is shown with its date.
  - `test_mode_says_test`: the last question holds `TEST` in test mode only.
  - `nothing_offered_ends_at_once`: text names the reasons with counts.
  - `outbox_rules`: production accepted or unknown uses the numbers; test, refused and not sent do not; a retry with `Refused` or `NotSent` stays pending; a retry with `Accepted`, or `discard`, removes it and keeps the numbers used; `has_room` is false at 8.
- [ ] **Step 2: Run** HT `med_send_flow`. Expected: compile error.
- [ ] **Step 3: Implement.** Texts as in section 3 of the spec. Times are shown in the `utc-offset`, or as UTC with `Z` when none is set.
- [ ] **Step 4: Run** HT `med_send`. Expected: PASS.
- [ ] **Step 5: Commit** `medical send: patient check, release questions, outcomes`

---

### Task 5: HL7 message and acknowledgement

**Files:** Create `src/kernel/med_send_hl7.rs`; mount as before.

**Consumes:** `Release`, `Outcome` (Task 4).

**Produces:**

```rust
pub fn oru_r01(r: &Release, app: &str, facility: &str, control: &str, now_unix: u64) -> Vec<u8>;
pub fn read_ack(answer: &[u8], control: &str) -> Outcome;
```

It is a builder of its own; `hl7.rs` keeps its public Python and webhook interface. (This replaces the per-result change to `hl7.rs` named in section 7; the control-character fix is in Task 1.)

- [ ] **Step 1: Write the failing tests**
  - `message_reads_back`: the project's typed parser returns the patient, visit, LOINC with `LN`, values, units, `F` and each reading's own time.
  - `fields_are_where_the_spec_puts_them`: split by `|`; check MSH-9 `ORU^R01^ORU_R01`, MSH-10, MSH-11 `T` / `P`, MSH-12 `2.5.1`, MSH-18 `UNICODE UTF-8`, PID-3 `12345^^^HOSP&1.2.3&ISO^MR`, PID-5/7/8, PV1-19, OBR-3/4/7/25, OBX-3/5/6/11/14/18.
  - `pressure_parts_share_obx4`: three OBX with one sub-ID, different from the next reading's.
  - `no_visit_no_pv1`.
  - `text_is_safe_and_whole`: name `Müller^Ö|\r` is escaped, holds no control character, keeps its letters; value `36.50` stays `36.50`.
  - `ack_table`: `AA` + our ID = Accepted; `AE`, `AR` + our ID = Refused with that code only; `CA`, `CE`, `CR`, another or missing MSA-2, no MSA, two MSA, empty and cut-off input = Unknown; other declared delimiters are honoured; MSA-3 text never appears in the outcome.
- [ ] **Step 2: Run** HT `med_send_hl7`. Expected: compile error.
- [ ] **Step 3: Implement.** Times are `YYYYMMDDHHMMSS+0000`. OBR-4 is `85353-1^Vital signs^LN` (add it to the reviewer's list). MSH-3 `NEXUSAI`, MSH-4 `DEVICE`, as in `pdq_query`.
- [ ] **Step 4: Run** HT `med_send_hl7`. Expected: PASS.
- [ ] **Step 5: Commit** `medical send: ORU^R01 and acknowledgement`

---

### Task 6: Service and console, HL7 working

**Files:** Create `src/kernel/med_send_svc.rs`, `src/kernel/med_send_cli.rs`. Modify `src/kernel/cli.rs` (dispatch beside `medical remote`, private answer), `console_predicates.rs` (`HeldAsk::SendResults`), `fs_write_policy.rs`, `medical_route.rs`, `interaction_log.rs`, `src/main.rs` (boot restore), `mod.rs`.

**Consumes:** Tasks 2 to 5.

**Produces:**

```rust
// med_send_svc
pub fn boot_restore() -> Option<&'static str>;
pub fn start(dest: &str, patient: &str, user: u32) -> Result<Step, SendFail>;
pub fn answer(line: &str) -> Step;                  // Send(..) goes to `release`
pub fn release(r: Release) -> (Outcome, String /* reference */);
pub fn retry(n: u32, user: u32) -> Result<Outcome, SendFail>;
pub fn discard(n: u32, user: u32) -> bool;
pub fn test(name: &str, user: u32) -> Result<&'static str, SendFail>;
pub fn unconfirmed() -> usize;
// med_send_cli
pub fn handle(args: &[u8], uart: &mut Uart, local_console: bool) -> bool;   // true: a question is open
pub fn reply(line: &[u8], uart: &mut Uart) -> bool;
```

- [ ] **Step 1: Write the failing host tests**
  - `send_files_belong_to_the_kernel`: `/etc/agentic/medical/send_key.bin` is unreadable and `/etc/agentic/medical/send.conf` not writable for operators.
  - `agent_never_reaches_medical_send`: `agent_access` gives `Never` for every `medical send` form.
  - `send_rows_are_classified`: `audit_mirror` maps `send/deliver` to `("result-send", Dir::Out)`.
  - `send_answer_is_private`: extend the existing sign-in-reply test; while `HeldAsk::SendResults` is held, the line is kept out of history, audit hash and text capture.
- [ ] **Step 2: Run** the four. Expected: FAIL.
- [ ] **Step 3: Implement the service.**
  - Order in `start`: switch, clock, entry, `may_send`, `has_room`, `Running::start`, patient, readings. The PDQ query is `med_remote::pdq_query` with `id` only and `parse_rsp_k22`, over the `Pdq` entry with this function's keys.
  - `with_records` giving `None` = `SendFail::TryAgain` ("the admission list is busy, try again"), nothing asked, nothing sent. The admission list counts only for its authority; no list at all is an empty list.
  - Take a copy of the 11073 store before any network call and drop the borrow.
  - `rx_unix` = now minus the age by the monotonic clock.
  - Control ID: `NX` + 16 hex digits from `crypto::random_bytes(8)`.
  - Outcome of a failed exchange: `may_have_arrived()` gives Unknown, else NotSent.
  - Rows (`AuditAction::MedStream`): `send/start` with the hash of the entry name before the first packet; `send/deliver` with the number of results: Success, Denied for refused, Failure for not sent or unknown. Refusals: `send/refused-origin|sign-in|role`. Settings: `ConfigChange`, `medical/send-*`.
- [ ] **Step 4: Implement the console** with the commands of section 3. `line_is_signin_reply` becomes `line_is_private_reply` and covers both questions; the branch at the top of `execute_command` calls `med_send_cli::reply`. An expired answer is dropped, never run as a command. `discard <n>` asks `Did you check the EHR? Type yes.` as a second private question. The idle console prints `medical send: <n> result set(s) not confirmed` through `status_note`, on change and once an hour.
- [ ] **Step 5: Run** HT; `cargo clippy --target aarch64-unknown-none --features medical-device,medical-send --bins -- -D clippy::correctness`; builds with default features, `medical-device`, and `medical-device,medical-send`. Expected: all pass.
- [ ] **Step 6: Commit** `medical send: service and console, HL7`

---

### Task 7: HL7 end to end in QEMU

**Files:** Create `tools/qemu_harness/scenarios/medical_send.py`. Modify `Makefile` (`test-medical-send`, modelled on `test-medical-remote`, features `medical-device,medical-send,lab-no-mfa,fault-injection`). Move the certificate and PDQ server helpers of `medical_remote.py` into `tools/qemu_harness/hospital.py`, used by both.

- [ ] **Step 1: Write the scenario.** Readings come from the existing mTLS 11073 client in `tools/medical_test_env/clients.py`; the admission from an ADT over MLLP. The HL7 host server records messages and answers by script: `AA`, `AE`, wrong ID, close after reading, silence. It asserts:
  - off at boot; refused for the agent, without a sign-in, for a Clinician changing settings and an Admin releasing;
  - `mode=production` refused while the table has no review;
  - an unlabelled device is not offered;
  - full path accepted; the server's bytes hold the right patient, codes, times and `T`;
  - `AE` gives `NOT DELIVERED`; wrong ID, close and silence give `NOT CONFIRMED`; `retry` sends identical bytes; a refused retry stays not confirmed;
  - no patient, patient with another authority, birth date differing between PDQ and list: refused, and the server received nothing;
  - an answer after 2 minutes sends nothing;
  - ID, name and values are absent from console, audit and interaction logs and from `history`;
  - boot 2 keeps entries, labels and keys; unconfirmed sends are gone.
- [ ] **Step 2: Run** `make test-medical-send`. Fix what it finds, with a host test for each fault found in a pure module.
- [ ] **Step 3: Run** `make test-medical-remote` and `make test-medstream`. Expected: PASS.
- [ ] **Step 4: Commit** `medical send: QEMU test over HL7`

---

### Task 8: FHIR rules

**Files:** Create `src/kernel/med_send_fhir.rs`; mount as before.

**Produces:**

```rust
pub fn patient_path(base: &Url, idsystem: &str, id: &str) -> String;
pub fn read_patient(body: &str, idsystem: &str, id: &str) -> Result<Subject, NoPatient>;
pub fn bundle(r: &Release, uuids: &[[u8; 16]], device: &str) -> Vec<u8>;    // one uuid per reading
pub fn read_response(status: u16, body: &str, sent: usize) -> Outcome;
pub fn capable(metadata: &str) -> Result<(), &'static str>;
```

- [ ] **Step 1: Write the failing tests**
  - `patient_search_is_encoded`: `idsystem` `urn:oid:1.2` and ID `A/1 2` are percent-encoded; the `|` is `%7C`.
  - `patient_must_carry_the_identifier`: system and value equal on the resource; zero, two, a `next` link, `active:false`, `deceasedBoolean:true`, `deceasedDateTime` and a missing or partial `birthDate` each give their `NoPatient`. The server's `id` must pass `med_remote::id_ok`.
  - `bundle_shape`: `type` `transaction`; each entry has `request.method` `POST`, `url` `Observation`, `ifNoneExist` `identifier=urn:ietf:rfc:3986|urn:uuid:<uuid>` (percent-encoded) and the same identifier in the resource; status, category, subject, `effectiveDateTime` ending `Z`, UCUM; blood pressure is one entry with components and no top-level value; value `36.50` appears as the number `36.50`.
  - `bundle_is_repeatable`: equal input gives equal bytes.
  - `response_table`: 200 with `transaction-response`, `sent` entries, each status starting `201` or `200` = Accepted; HTTP 400 to 499 = Refused with the number, except 408 and 429 = Unknown; 5xx, wrong count, another entry status, wrong type, broken JSON = Unknown.
  - `capable_needs_all_three`: Observation `create`, `conditionalCreate: true`, system `transaction`; each missing one is named.
- [ ] **Step 2: Run** HT `med_send_fhir`. Expected: compile error.
- [ ] **Step 3: Implement.** The JSON writer keeps the value's text; it must match the JSON number grammar, otherwise the reading was not eligible (add that check to `offered` as `NotANumber`). Reuse `json_lite` for reading.
- [ ] **Step 4: Run** HT `med_send`. Expected: PASS.
- [ ] **Step 5:** Write a bundle's resources to files from a test helper and run them through the HL7 validator in `tools/fhir_check/validate.py`. Expected: 0 errors. If Docker is not available, say so in the commit message.
- [ ] **Step 6: Commit** `medical send: FHIR transaction and its answer`

---

### Task 9: FHIR working, end to end

**Files:** Modify `med_send_svc.rs`, `med_send_cli.rs`, `tools/qemu_harness/hospital.py`, `tools/qemu_harness/scenarios/medical_send.py`.

- [ ] **Step 1: Extend the scenario.** The host FHIR server checks the sign-in proof, grants only the asked scopes, supports search, `/metadata`, transactions and `ifNoneExist`. It asserts:
  - `test` passes, and names what is missing when `/metadata` lacks `transaction`;
  - the full path creates one Observation per reading for the right `Patient`;
  - the reply is lost after the server stored the bundle: `NOT CONFIRMED`; `retry` is accepted and the server still holds one copy;
  - 422 gives `NOT DELIVERED`; 503 gives `NOT CONFIRMED`;
  - two patients with one identifier: refused, no POST;
  - a list entry with another birth date: refused, no POST;
  - the only methods seen are GET, the sign-in POST and the transaction POST.
- [ ] **Step 2: Run** `make test-medical-send`. Expected: the FHIR part fails.
- [ ] **Step 3: Implement.** Sign in, search the patient, `agree` with the list, ask, then sign in again if the token ends within 60 s, then post. A 401 on the transaction is `Refused("401")` and drops the token. `Link::http` returns `Err(Http(n))` for non-2xx: pass `n` to `read_response`. UUIDs are version 4.
- [ ] **Step 4: Run** `make test-medical-send` and `make test-medical-remote`. Expected: PASS.
- [ ] **Step 5: Commit** `medical send: FHIR`

---

### Task 10: Guide, risk file and final checks

**Files:** Create `docs/development/medical-send.md`. Modify `docs/development/medical-listeners.md` (one sentence), `HANDBOOK.md`, `docs/ondevice_handbook/medical.md`, `docs/REFERENCE.md`, `AGENTS.md`, `docs/compliance/UCF_CONTROLS.yaml`, `docs/compliance/risks.yaml`, `docs/compliance/RISK_FILE_14971.md`, `tests/python/test_medical_cli_truth.py`; regenerate the control files.

- [ ] **Step 1:** Write the guide: setup for HL7 and FHIR; what the hospital provides, including whether it drops a repeated MSH-10; releasing results; the four outcomes and what to do; limits: unstamped old readings, corrections only in the EHR, unconfirmed sends lost on restart, a second account for an Admin who also releases, no PDQ means FHIR only. State that no real EHR, 11073 device or board has been used.
- [ ] **Step 2:** Add control `AC-018`, risk `R-045` (patient safety true, status open, residual marked as the author's estimate) and hazard `H-17` (provisional, not signed off). Check first that these numbers are still free.
- [ ] **Step 3:** Run `python3 tools/compliance/ucf_export.py --emit`, then `--check`; `make test-python`; the on-device handbook tests in `--test real_modules`. Expected: PASS.
- [ ] **Step 4:** Run `cargo fmt --check`; `cargo clippy --target host-tuple --tests -- -D clippy::correctness`; `cargo test --locked --target host-tuple --tests`; `make test-medical-send test-medical-remote test-medstream test-medical-e2e`. Compare with the failures written down before Task 1.
- [ ] **Step 5: Commit** `medical send: guide, control AC-018, risk R-045`

## Needed from people before production use

Review of `send_codes.json` including `85353-1`; acceptance of `R-045` and `H-17`; intended-use and privacy review; a trial with a hospital's test system. None of these blocks the build or test mode.

---

### Task 11: Landing page and public documentation (owner, 2026-12-23)

**Files:** Read `.agents/skills/nexusai-site/SKILL.md` first and follow it. Modify `tools/site/site_content.py` and/or `tools/site/gen_site.py`, never the generated pages by hand; regenerate `docs/site/`. Modify `docs/medical-protocols.md` and `docs/medical-protocols-client-tutorial.md` where they say what the device can send.

- [ ] **Step 1:** Find every sentence in `docs/`, `README.md` and the site sources that says results are never sent, the device only reads, or nothing is forwarded. Correct those that Task 9 made false. Keep "received messages are not relayed": it is still true.
- [ ] **Step 2:** Add sending results to an EHR to the medical page, and to the landing page and feature list where medical functions are listed: a clinician picks the device, checks patient and values, and releases them; HL7 v2 or FHIR R4. State once, plainly: experimental, off by default, not in the ready-made images, tested in QEMU against test servers only.
- [ ] **Step 3:** No claim of certification, conformance or clinical use, and no promise of later features. Link the guide `docs/development/medical-send.md`.
- [ ] **Step 4:** Run the site generator, its check and its tests as the skill describes. Expected: PASS, no drift. Look at the changed pages in a browser at desktop and phone width.
- [ ] **Step 5: Commit** `site: sending results to an EHR`
