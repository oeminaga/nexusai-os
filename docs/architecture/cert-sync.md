# Board online check-in (`cert sync`)

How a board fetches its trust bundle from the certificate service over mTLS,
and how it adopts a renewed identity certificate from it. Plan:
`docs/superpowers/plans/2026-11-26-cert-sync-board.md`; spec:
`docs/superpowers/specs/2026-11-24-certificate-service-design.md`; service side:
`server/certsvc/README.md` (section 6, board API). Operator view:
`HANDBOOK.md`, "Online check-in".

Status (2026-11-26): QEMU and host tests only. No board has checked in. Board
gate G6: `docs/evidence/board/2026-11-26-cert-sync-g6.md` (board-pending).

## Pieces

| File | What it does |
|---|---|
| `src/kernel/cert_sync_policy.rs` | Pure. Request path, HTTP status classes, the schedule and back-off, the deferral gate (`Deferral`, `blocking_reason`), the stack gate, the audit state-change rule. |
| `src/kernel/cert_bundle_svc.rs` | The check-in (`sync_via`, `https_fetch`), the one acceptance path `accept_bytes`, the three call sites (`tick`, `gui_idle_tick`, `note_nested`), stack measurement, audit rows, `cert status|sync|load`. |
| `src/kernel/device_identity.rs` | Served certificate for the provisioned key: renewal adoption rules, the persisted overlay, boot restore. |
| `src/kernel/live_content.rs` | Lock-free "live content on screen" stamps and the app's do-not-interrupt switch. |
| `src/kernel/tls_client.rs` | TLS 1.3 client authentication, opt-in per connection, only to a pinned server. |
| `src/kernel/https_client.rs` | `ConnectOptions::mtls(port)`, response cap, body framing / truncation checks. |
| `src/kernel/cli.rs` | Background-input mode: typed bytes kept during a scheduled run, one UART notice, Ctrl-C latch. |
| `build.rs` | Validates `NEXUSAI_CERT_SYNC_HOST|PORT|PIN_SHA256` and `NEXUSAI_CERT_BOARD_SERIAL`. |

## Build-time settings

| Variable | Absent | Rule |
|---|---|---|
| `NEXUSAI_CERT_SYNC_HOST` | Check-in disabled. `cert status` and `cert sync` print `cert: sync not configured`. Offline `cert load` is unaffected. | DNS name or IPv4 literal, `[A-Za-z0-9._-]`, at most 253 bytes. Requires the pin. |
| `NEXUSAI_CERT_SYNC_PIN_SHA256` | Only valid together with an absent host. The build fails if one is set without the other. | 64 hex characters: SHA-256 of the service's leaf certificate DER. All-zero / all-ones refused. |
| `NEXUSAI_CERT_SYNC_PORT` | 443. The build fails if it is set without a host. | Decimal 1..=65535. |
| `NEXUSAI_CERT_BOARD_SERIAL` | The board never looks for a renewed identity certificate. `cert status` prints `cert: identity renewal off (no board serial provisioned)`. Check-ins still work with the provisioned certificate until it expires. | 1..=32 printable ASCII: the serial certsvc enrolled for this board. |

`NEXUSAI_CERT_BOARD_SERIAL` is a deviation from the plan, which assumed the
board already knew its serial. Adopting a renewal needs the serial: the bundle
lists identity certificates by board serial, and the board only looks at its
own entry. The plan's candidate, `branding.yaml` `serial_number`, was rejected:
it is one repo-wide value ("DC-2026-000001" in every dev build), it cannot be
set per device without editing `branding.yaml`, and it feeds the FS key
derivation, so changing it would re-key the encrypted volume (build.rs comment,
2026-11-26). Cost: two serial-like values exist.

The bundle's root keys and tenant/group pins (`NEXUSAI_CERT_ROOT_*`,
`NEXUSAI_CERT_TENANT`, `NEXUSAI_CERT_GROUP`) and the device identity
(`tls_key_pem` / `tls_cert_pem`) are needed as for `cert load`. Without the
root keys and pins nothing is attempted. Without a Ready identity an attempt
fails as `identity-not-ready` before any connection.

## One check-in

1. Boot (`boot_restore`, before the TLS listeners): the host goes on the
   `net_policy` allow-list (an IPv4 literal also gets a `/32`), and its leaf
   pin goes into `server_pin`. Printed: `cert: sync host <host>:<port>
   (pinned)`. A failure prints `cert: sync host registration failed (sync
   disabled)` and audits `sync-register-failed`. A signed net-policy manifest
   install replaces the allow-list. `ops_bundle` then calls
   `reassert_sync_destination`, which adds the host again.
2. `sync_via`: configured, provisioned, identity Ready, no other check-in
   running. Then `adopt_identity` re-offers the active bundle's entry (see
   below). Then the stored seq is read.
3. `https_fetch`: an address is required. The host must be allow-listed AND
   pinned at call time, or the attempt fails as `policy-denied`. An IPv4
   literal skips DNS. A DNS name is resolved, and its address must pass
   `is_ip_allowed`, which refuses private ranges unless a CIDR covering the
   address is allow-listed. A LAN service should therefore be given as an
   IPv4 literal. SNI carries the host text,
   also for a literal.
4. `GET /v1/boards/self/bundle?after=<seq>`, `Accept:
   application/octet-stream`, `ConnectOptions::mtls(port)`, response capped at
   `MAX_FILE` + 8 KiB before buffering. Redirects are not followed.
5. Pinning and client auth: `tls_client` answers every `CertificateRequest`.
   It sends the device certificate and a `CertificateVerify` only when the
   connection opted in (only the check-in does), the server's leaf matched a
   registered pin (`PinDecision::Allow`), the identity is Ready, and the
   server offered its scheme. Every other answer is an empty certificate list.
   Every answer is logged (`client-cert-sent:*` / `client-cert-empty:*`), never
   key material. A pin mismatch ends the handshake before any client
   certificate is sent.
   A default build offers only X25519MLKEM768 and accepts only an ML-DSA-65
   server certificate, so the service needs an ML-DSA-65 key on its board
   listener. The device's own client certificate is still ECDSA P-256.
6. Status classes (`cert_sync_policy::classify`): 200 with a body is a
   candidate bundle; 204 means up to date; 404 means no bundle yet; 403
   (`server-refused-403`) and 400 (`bad-request-400`) are refusals; 5xx
   (`unavailable-5xx`) and anything else (`unexpected-status`) are failures.
   `x-nxcb-*` headers are never read.
7. A 200 body goes to `accept_bytes(.., Origin::Sync)`, the same function `cert
   load` uses: size bound, provisioned root, tenant/group pins, stored state,
   clock rules (`nxcert_bundle::verify`), then state file, bundle file,
   install, clock floor, identity adoption. Nothing is written unless verify
   accepted the bytes. One acceptance at a time: a `cert load` racing a
   check-in gets `busy`, which changes nothing.

Torn state (2026-11-26, final review I-1). The state file is written before
the bundle file, so a full volume, an I/O error or a power cut between the
two leaves state N on disk with bundle file N-1 or none.

- Without a reboot (full volume, I/O error; N-1, 2026-11-26): once verify
  accepted seq N and the state write landed, seq N is installed in RAM even
  though the bundle file write failed, so its recipients and revocations are
  enforced at once (USB certificate-mode exports included). `cert status`
  prints `cert: active bundle seq N is NOT persisted ...`, the audit chain
  gets one `installed-not-persisted:N` row per streak, and every later
  check-in or acceptance first tries the file write again (`persisted:N`
  once it lands). On a volume that stays full the file is never written:
  seq N stays active in RAM only.
- An install that finds the active-bundle lock busy parks seq N and it
  takes effect at the next access.
- After a reboot (power cut, or a reboot while the file was still not
  written): boot refuses bundle N-1 against state N and the board has no
  active bundle (fails closed). When no active bundle carries the stored
  seq, the acceptance path verifies against `seq - 1`: the check-in asks
  `after=N-1` and installs seq N (or newer) again, and an offline `cert
  load` of seq N is accepted. On a volume that is still full that restores
  seq N in RAM only, and the next reboot fails closed again; only freeing
  space makes it survive a reboot. `cert status` prints `cert: stored state
  seq N has no matching active bundle ...` while no bundle is active.

Nothing older is ever accepted and `revokes_below` never goes down.
Host-tested (full volume across retries and a reboot, power-cut + reboot,
install lock, busy lock not taken for torn), not exercised in QEMU.

What the server answers (certsvc `src/board_api.rs`, as of 2026-11-27):

- `200` with the raw bundle when `after` is behind the latest seq; `204`
  when it equals it; `404` when the board's group has no bundle yet.
- `400` for a malformed `after` or one ahead of the server's latest seq.
- `403` for a client certificate that passed the handshake but is not a
  usable board identity: the board is deactivated (`board_inactive`), the
  certificate is retired and its renewal hand-off is closed
  (`certificate_retired`), it is revoked but the revocation is younger than
  the listener's 2 s trust cache (`certificate_revoked`), it is outside its
  validity, or no stored board certificate of the tenant has exactly these
  bytes and that tenant's issuer.
- `503` when the database is unavailable.

A deactivated board therefore gets `403` (`server-refused-403` on the board)
and keeps its certificates: reactivation in the portal makes the next
check-in succeed again. A revoked board certificate is refused in the TLS
handshake once the listener's trust snapshot (re-read at most every 2 s) holds
the revocation; in the first 2 s after the revocation commits a check-in can
still complete the handshake and get `403` instead. After the handshake
refusal the board sees `tls-handshake` (the protected `certificate_revoked`
alert reaches the client; step 7 asserts exactly this label). It is not a
refusal by status, so it is audited on the board as
`sync-failed:tls-handshake`; certsvc writes no tenant audit row for a
handshake refusal (`board_checkin` rows, one per change of outcome, exist
only once the certificate matched a stored board certificate).
A revocation names its scope: `certificate` revokes that certificate only,
`key` revokes every certificate of the tenant with the same public key and
bans the key there, so a board with a build-embedded key needs a new image
with a new key (details, and the approval it needs: `server/certsvc/README.md`).

## Schedule

- First attempt: as soon as the network has an address after boot.
- After a healthy answer (installed, 204, 404): every 6 h (`PERIOD_SECS`).
- After a failure or refusal: retry after 1 min, doubling up to 6 h
  (`BACKOFF_START_SECS`, `BACKOFF_CAP_SECS`).
- After a cancel: one retry step, not doubled, the streak not reset.
- Without an address nothing is due, so the back-off does not advance.
- Times are monotonic uptime seconds, never the wall clock.

## Where a scheduled run may start

A run holds core 0 inline: it needs the 4 MiB core-0 stack for the ML-DSA-65
verify. Nothing else draws, echoes or reads keys on core 0 meanwhile. Budget
(`cert_bundle_svc.rs`): scheduled 15 s (`SCHEDULED_BUDGET_MS`), operator `cert
sync` 45 s (`OPERATOR_BUDGET_MS`), on top of `https_client`'s 10 s handshake
and 30 s response deadlines. The TCP connect, the handshake and the
send/response loops honour the abort. Not covered by the budget: DNS for a
named host (`dns.rs`: up to 1.5 s ARP + 2 s query per server, no abort), and
the verify + install after the fetch (no pump runs there; milliseconds in
QEMU, not board-measured).

Three call sites (`cert_sync_policy::Site`):

| Site | Where | May start a run? |
|---|---|---|
| `MainLoop` | `tick()` from `main.rs` | Yes, when no command runs, no line is half typed, no input is unread and no window was used in the last 60 s. |
| `GuiIdle` | `gui_idle_tick()` from `nexusai_gui_idle_wait`, the doze every `gui.App` / `ui.App.run()` frame ends in | Yes, after 60 s of input idleness, if the stack gate passes, not under an SSH intercept, not inside a nested pump. This is how a kiosk board that never leaves `python` checks in. |
| `Nested` | `note_nested()` from every other service pump | Never. It only records that a due run is suspended. |

Gates that are never overridden, at any site and past the cap too:
`safety-display` (a `safety-link-qemu` build once an MCU session has existed
this boot; any other `safety-link` build refuses scheduled runs outright and
a board build with `safety-link` does not compile, see Known limitations),
live content (`live-medical`, `live-video`, `recording`,
`usb-share-window`, `app-do-not-interrupt`), and another check-in running.
Live content comes from `live_content.rs`: `ui_engine::poll` stamps medical
widgets, a running demo video stream and the USB-share window every frame.
`nexusai_cam_read` stamps camera / HDMI-in / UVC frames read from Python, and
`gui.py`'s `VideoPlayer` stamps every frame it serves (`_gui.mark_live_video`).
A stamp is fresh for 3 s. Audio recording is read from `audio_es8316` state.
`_gui.do_not_interrupt(True)` lasts until the app clears it or its script ends.

Past `DEFERRAL_CAP_SECS` (1 h) of deferral, a focused window needs only 10 s
of idleness, and a half-typed line idle for 5 min counts as abandoned (the
kept bytes are replayed, so starting over it loses nothing). Whatever still
holds the run is audited once per streak: `sync-deferred-past-cap:<reason>`.
`cert status` shows `cert: sync deferred since <n>s ago (<reason>; audited
past 3600s)`. For 5 s after a GUI-site decision, a nested decision keeps the
GUI site's reason, so `foreground-app` does not overwrite `live-medical`.

Stack gate (`GuiIdle` only): every scheduled run paints the free stack below
it and measures its peak. The GUI site needs `max(1536 KiB, 2 x the deepest
peak of this boot)`. Below that, the reason is `stack-headroom`, and one note
gives the numbers. A run deeper than 75 % of the headroom it started with
latches the GUI site off until reboot. It prints one line on any build,
audits `sync-stack-latched:<site>:<peak>KiB/<headroom>KiB`, and gives the
reason `stack-latched`. This is a measurement, not a guard: no guard page
separates core 0's stack from the spare slot and core 7's stack below it
(`boot.S`). QEMU dev-profile figures (2026-11-26): 436 KiB peak at both sites,
with 4093 / 4089 KiB headroom. Most of it is
`nxcert_bundle::verify::verify_bundle` (308 KiB, including the 262 KiB
message array) and the ML-DSA-65 verify below it. Release/LTO and board
figures have not been measured.

Input during a scheduled run (`cli::with_background_input`): Ctrl-C / Ctrl-X
cancel it (`cancelled`), and every other UART byte is kept and replayed
afterwards. At the prompt, the key ring is drained into the same queue. A
window's key ring is left for the window. The first kept byte prints
`cert: background check-in running; typed input is kept (Ctrl-C cancels)`
once, whatever `console notices` says. If the queue overflows, the
unfinished line is discarded whole, and one message says how many bytes were
lost. At the GUI site a Ctrl-C also reaches the app.

## Identity adoption

The KEY is build-embedded and never changes. Only the certificate served for
it can be renewed. `adopt_identity` runs after every accepted bundle, at the
start of every attempt, after every 204, and at boot. It looks only at the
bundle entry for `NEXUSAI_CERT_BOARD_SERIAL`. `device_identity::adopt` rules:

- The candidate's public key must equal the provisioned key
  (`identity_material::cert_matches_key`). Otherwise `other-key`.
- With the clock set: not expired (`expired`), notBefore reached
  (`not-yet-valid`).
- With the clock unset: neither adopted nor refused (`ClockUnset`). `cert
  status` prints the waiting-for-the-clock line, and the next attempt after
  the clock is set adopts it.
- With no overlay yet: notAfter strictly later than the certificate served
  now, ties keep the base (so an equal-lifetime renewal does not override a
  MIoT rotation). With an overlay: the signed bundle's differing entry
  replaces it, even an older one, so a raw write to the overlay file cannot
  outlive the next boot.
- The pin of the check-in host can only be added or removed at the local
  console, outside agent origin (`server-pin add|remove`; refused from SSH,
  agents and the Python admin FFI, audited
  `server-pin-sync-host:local-console-only`): another pin for that host would
  let a second server count as pinned and receive the identity certificate.
- Persist to `/etc/agentic/tls_identity_cert.der` (kernel-only path), then
  switch. A failed write still switches for this boot
  (`identity-renewed-not-persisted`), and boot re-adopts it from the bundle.
- New handshakes use it at once, on core 0, between handshakes.
- Refusals are audited once per distinct certificate
  (`identity-renewal-refused:<reason>`).

Boot: the overlay is restored before any listener starts, and only on an
image with `NEXUSAI_CERT_BOARD_SERIAL` (otherwise `no-board-serial`). A corrupt,
unreadable or foreign overlay, or one expired or not yet valid by the set
clock, is ignored (`identity-overlay-ignored:<reason>`), and the provisioned
certificate is served. The verified bundle's entry then replaces a differing overlay
(`identity-overlay-replaced-by-bundle`). `format fs CONFIRM` removes the
overlay, so the provisioned certificate is served again.

Renewal on the server re-signs the SAME key. It is not key rotation. The
board learns its renewed certificate only from a bundle it fetches with the
certificate it holds, so certsvc lets the retired predecessor keep checking in
(and receive the same group bundle) while the successor is `issued`, has never
checked in, and the hand-off is under 7 days old (`RENEWAL_HANDOFF_DAYS`).
The successor's first check-in closes the hand-off; after that, or after 7
days, or once either certificate is revoked, the predecessor gets `403`
(`certificate_retired`, or the handshake refusal of a revoked certificate).
A board that has not adopted the renewal within 7 days needs an offline `cert
load` of a bundle that carries it. Under the default approval policy a
renewal is a request that a second person approves before it is signed
(`server/certsvc/README.md`, renewal hand-off and two-person control).

## Audit rows

`cert_bundle` ConfigChange rows, mirrored as structured `log show event` lines:
`sync-installed:<seq>`, `sync-up-to-date`, `sync-no-bundle-yet`,
`sync-refused:<label>`, `sync-failed:<label>`,
`sync-deferred-past-cap:<reason>`, `sync-stack-latched:...`,
`sync-register-failed`. An operator `cert sync` writes a row every time. A
scheduled run writes one only when the result changes: the first result,
every install, the first failure of a streak, a different failure, recovery.
A `busy` answer writes nothing. `tls_identity` rows: `identity-renewed`,
`identity-overlay-replaced-by-bundle`, `identity-renewed-not-persisted`,
`identity-renewal-refused:<reason>`, `identity-overlay-ignored:<reason>`.

## Known limitations (2026-11-26)

- An always-on screen with live content (a monitor, a video or camera
  preview, a recording, the USB-share window) never checks in online. The
  bundle then reaches its `not_after`, and USB certificate mode refuses to
  start. `cert status` (`deferred since ... (live-medical)`) and the past-cap
  audit row show it. The remedy is offline `cert load`. Making the check-in
  non-blocking would remove this. It is not planned yet.
- So the expiry is never a surprise, the board warns ahead of `not_after`
  (`cert_sync_policy::expiry_level` / `checkin_cannot_happen`; rule as of
  2026-11-27, re-review N-1 — the previous "whatever the reason" rule warned
  every healthy board for ~15 days of each 90-day cycle).  Threshold T =
  `min(max(7 days, 25 % of its lifetime), half its lifetime)`; refresh tier
  R = `min(7 days - 6 h - 2 h, T)` (the server rebuilds a bundle inside its
  last 7 days; since 2026-11-27 R leaves one check-in period plus a 2 h slack
  for the server tick, so a healthy board never warns at that boundary).
  - Remaining validity <= R: WARNING whatever the reason — a healthy board
    should already hold the next bundle.
  - R < remaining <= T: WARNING only when a check-in cannot happen: a known
    hold (check-ins held by live content or by use, last check-in failed or
    refused, no network, no check-in server configured, board identity not
    provisioned), or no successful check-in for 4 regular periods (24 h), or
    none at all this boot once a check-in finished without success or a
    whole 6 h period of uptime passed.  "No result since boot yet" is
    unknown, not a hold, for at most that first period.
  - Under 24 h: URGENT; past `not_after`: EXPIRED (both whatever the reason).
  The line names the reason when it is known (fixed strings).  The warning
  appears in `cert status`, as a daily status note, and as one line in the
  USB share window (never over a clinical display).  URGENT and EXPIRED each
  print one unconditional UART line per bundle, held back while a line is
  half-typed, input is pending or a console intercept is active; a queued
  line is kept (not dropped) if the level falls back before it could be
  written.  One audit row per (bundle, level); a new bundle starts afresh —
  "a new bundle" is any change of the active bundle (install, promotion,
  clear), not only a new seq (re-review N-3).  Bundles with a lifetime of 2
  days or less never show WARNING (T is under the 24 h URGENT line) and print
  the URGENT line at every boot (accepted, N-2).  Limits: the dedupe state is
  RAM-only, so each reboot audits once more per level reached; the warning
  needs a set wall clock (TIME-001, review M-3 open); the UART line and the
  window notice reach only someone who looks at the console or opens that
  window.  Open from the re-review: N-5, N-6, N-7.
- A scheduled check-in blocks the console and the GUI for up to 15 s, plus
  DNS for a named host, plus the verify and install. An operator `cert sync`
  blocks for up to 45 s. Ctrl-C cancels either.
- Renewal is not key rotation (see above). A suspect key needs re-enrolment
  with a new key.
- A board with no clock neither adopts nor refuses a renewed identity.
- `cert-bundle` is a default feature, so every `safety-link` build carries
  the check-in. Two parts of a run cannot be bounded against the safety MCU's
  ~2 s display-failure threshold yet: DNS for a named host and the verify +
  install. So a board build with `safety-link` does not compile, and every
  `safety-link` build without the QEMU bench transport (`icu-monitor`)
  refuses scheduled check-ins (boot note, `cert status` line); `cert sync`
  and `cert load` still work. Lifting this needs both windows abortable or
  pumped and measured on the board. The gate is not exercised in QEMU.
- The inbound mTLS listeners do not use the bundle's issuing CAs or revoked
  serials yet (`cert status` lists both: `cert: issuing ca sha256:...`,
  `cert: revoked serials <n>` and the first 8). They keep their pin registry
  (deferred by decision, plan "Out of scope").
- Stack figures are from a QEMU dev build only.
- A server that requires an IP-address SNI to match strictly may refuse a
  literal host (rustls, which certsvc uses, ignores an IP SNI).

## Test map

Host (`cargo test --target <host> --tests`; CI): `tests/real_modules.rs`
mounts `cert_sync_policy`, `cert_bundle_svc` (transport injected through
`sync_via`), `device_identity`, `http_status_line` and the TLS pieces;
`tests/tls_client_certverify.rs` covers client auth and post-handshake alerts.

QEMU, `make test-cert-sync` (LOCAL only: needs Docker; `SKIP` only when docker
is not installed — a stopped daemon, or `CERT_SYNC_REQUIRE=1`, fails; not in
`test-qemu-ci`; scenario `tools/qemu_harness/scenarios/cert_sync.py`,
25 steps, ~14 min). Every key and certificate is issued by the real certsvc
dev stack per run (`tools/cert_e2e/`), and the kernel is rebuilt with them.

| Step | Proves |
|---|---|
| 1 | Host registered + pinned at boot; the first scheduled check-in after DHCP installs seq N; one `sync-installed:N` row; server records a first check-in. |
| 2 | Repeat `cert sync`: 204, no install row, no new server row. |
| 3 | A workstation revoked on the server: the next bundle drops it. |
| 4 | Board identity renewed on the server: the bundle carries it, the board adopts it, and the next check-in authenticates with it (server `first_checkin_at` of the successor set). |
| 5a | Unpinned server identity: handshake refused before any client certificate is sent (observed by the stand-in's message callback, and no new `client-cert-sent` row). |
| 5b-d | Real certsvc bundles of another tenant, an older seq, a flipped Ed25519 or ML-DSA-65 bundle signature byte, a flipped root ML-DSA-65 signature over the signer: refused (`wrong-tenant`, `rollback`, `bundle-sig` twice, `signer-sig`), stored bundle kept. |
| 5e | Oversize response: `too-large`. |
| 5f | Stalled service + Ctrl-C: `cancelled`, console back promptly. |
| 5g | Black hole + Ctrl-C during the handshake: `cancelled` within seconds. |
| 6 | Board deactivated: 403 `refused (server-refused-403)`, bundle kept; reactivated: installed. |
| 6b | Kiosk NXUI app holding core 0: the due retry runs from its idle doze after 60 s idle and installs; stack peak and headroom recorded. |
| 6c | Monitor NXUI app (`vital` + `alarm_bar`) untouched for 150 s with a retry due: no run under it; after exit it runs at the prompt, `held ... by live-medical`. |
| 7 | Board certificate revoked: the listener refuses it in the TLS handshake, the board's check-in fails as `tls-handshake`, bundle kept. |
| 8 | Server down: a half-typed line holds the due retry (Ctrl-U releases it); the next retry comes ~120 s later and the one after is scheduled 240 s out; `sync-failed:tcp-connect` audited once across both. |
| 8b | A command typed during a black-holed scheduled run is kept, one notice, runs when the 10 s handshake deadline ends the attempt. |
| 9 | Portal-downloaded `.nxcb` loaded offline with `cert load`. |
| 10 | `cert sync` over SSH: `refused (local-console-only)`. |
| 11 | USB certificate-mode export decrypts on the host with ws2, ws3, recovery keys; revoked ws1 refused. |
| 12 | Audit chain verifies. |
| boot 2 | Offline-loaded bundle and renewed identity restored before the listeners; `identity-renewed` audited once in the run. |
| boot 3 | After `format fs CONFIRM`: provisioned identity again. |

Host-tested only: the truncation rules for every body framing; plaintext and
encrypted alert handling; the live-content gate for all five kinds at both
sites, past the cap; the GUI-site reason precedence; the stack verdict, the
75 % rule and the floor against the measured peak; the unfinished-line
discard; "no state write" on a 204; the cancel back-off rule; torn
state/bundle and overlay writes recovering; the check-in host's pin gate;
"no board serial, no overlay"; HTTP framing headers by name (chunked over
Content-Length, interim 1xx skipped); the compat change_cipher_spec.

Not proven anywhere: the 6 h period, the 240 s step and the 1 h cap (only
their configured values are read); the video, recording, USB-share and
do-not-interrupt producers end to end; the 75 % latch firing; the
safety-display gate in a `safety-link` build, including the mid-run abort;
a Ctrl-C reaching the app during a GUI-site run; the GUI site under SSH;
input-idleness from USB HID; the clock-waiting line; the torn-state recovery
and the state-before-bundle write order in QEMU; a black-holed TCP connect; a server that closes TCP without
close_notify after a complete body; release/LTO and board stack figures;
any of it on a board.
