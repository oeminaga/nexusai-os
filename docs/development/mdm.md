# Device management profiles (`nxmdm 2`)

A management profile is one small signed text file that tells a device which
app starts at boot, which apps must be installed, whether its console is locked,
and which one-time commands to run. The device answers with a report file that says what became of every
command. Nobody has to stand at the console.

Status: QEMU-tested (`make test-mdm`, `make test-mdm-lock`, `make
test-mdm-sync`), not yet run on a board. A device takes a profile that was
pushed to it over SSH, or fetches it from the site's certificate service; see
[The check-in](#the-check-in) and [What is not built](#what-is-not-built).

## The file

```
nxmdm 2
device ward3-bed2
seq 5
expires 2027-01-24T12:00Z
startup app door-alert
lock off
require app door-alert sha256 5b1f...
require app stock-count
command 1 run-app door-alert
command 2 reboot
end
```

| Line | Meaning |
| --- | --- |
| `device <id>` or `device *` | The one device this is for, or every device. A profile for every device may not carry commands. The id is baked into the image: `make flash DEVICE_ID=ward3-bed2`. |
| `seq <n>` | Rises with every profile you publish, from 1. A device refuses a lower number than the one it applied. |
| `expires <time>` | UTC, to the minute. After it the profile is refused, and its commands that have not started are given up. |
| `startup app <name>` / `startup off` | The app `app run <name>` starts at boot. Leave the line out to leave the setting alone. |
| `startup keep <name>` | The same, and it is started again whenever it ends. See [An app that must keep running](#an-app-that-must-keep-running). |
| `lock on` / `lock off` | Lock the device's own console, or lift the lock. See [Lock](#lock). Leave the line out to leave the lock as it is. Not in a profile for every device. |
| `bluetooth on` / `off` / `unmanaged`, `bluetooth level ...`, `bluetooth allow ...` | Which Bluetooth sensors the device may use. See [Bluetooth](#bluetooth). Leave all of them out to leave the policy as it is. Not in a profile for every device. |
| `require app <name>` | The report lists the app as `missing` when it is not installed (up to 16). With `sha256 <digest>` it also says `different` when the installed code is not that code. The device does not install it. |
| `command <id> reboot` | Restart. See [Restart](#restart). |
| `command <id> run-app <name>` | Run an installed app once, at the idle console prompt. It never closes a running app. If this profile gives the app a digest and the installed code is another, it is not run (`failed`). |
| `end` | Required last line; a file cut short is refused. |

The digest of a Python app is what `python3 tools/py_app.py digest <folder>`
prints, and that of a Wasm app is the SHA-256 of its `.wasm` file. The report
lists the digests of what is installed.

Command ids rise within a file (up to 8 commands). The device remembers the
highest id it was given and never runs that id or a lower one again. To send a
new command, publish a new profile with a higher `seq` and a higher id.
Commands that were still waiting from the profile before are given up.

A profile acts once. The applied profile stays in the folder and is looked at
again at every boot, where it does nothing: if an Admin changes the startup
app on the device afterwards, that stays until a profile with a higher `seq`
arrives.

There is no `wipe`. A correctly signed profile that carries it is refused. Version 1 files are refused too (MD01): write them again
with `nxmdm.py new`.

## Restart

A device restarts by itself only when it is clearly idle: the console prompt
is showing, nobody has touched a key, pointer or screen for 10 minutes, no
app, patient screen, video, recording, USB share, sensor, records session or
model answer is going on, no update is being installed or waits to be
activated by a restart, no HL7, DICOM, 11073 or FHIR client was
connected in the last 15 minutes, nothing sent to an EHR is unconfirmed, and
the device does not hold the outputs of a redundancy group. Whatever the
device cannot read about itself counts as in use.

**This is not proof that no patient depends on the device.** If that must be
certain, do not send the command; have somebody restart the device there.

Otherwise the command becomes `needs-person`. Somebody at the device's own
console types `mdm reboot` when it is safe, or the restart waits until the
device is clearly idle or the profile runs out. `mdm reboot` needs no sign-in:
whoever is at that console can already type `reboot`. It is refused over SSH
and for the agent. Commands behind a waiting restart wait too.

Either way the console shows a notice for 10 seconds. Any key stops the
restart, and it is `needs-person` again.

## An app that must keep running

`startup keep <name>` starts the app at boot and again whenever it ends: closed
by somebody, ended by an error, or not installed yet. An Admin sets the same at
the device with `startup keep <app> --by <user> <password> <code>`;
`make flash STARTUP_APP=<app> STARTUP_KEEP=1` builds it into the image.

- It comes back after 5 seconds. If it ends within a minute of its start, the
  wait grows to 10, 20, 40 and then 60 seconds. The device never gives up.
- **Ctrl-C** in that wait holds the app and gives you the prompt, also on a
  locked device, so that an Admin can type `mdm unlock`. After 2 minutes without
  a key the app starts again. Any other key does not stop it.
- A delivered profile is looked at between two runs. While the app runs, use
  `mdm apply` over SSH. A setting changed then counts once the app has ended.
- The device never counts as clearly idle, so a `reboot` command always waits
  for a person or for the end of the profile.
- Every start is one audit row.

What it does not do: it does not notice an app that is still running but stuck,
and what the app had only in memory is lost when it ends. An app that must not
lose anything has to save it to a file itself.

## Lock

`lock on` stops people at the device from using its console, by serial line or
attached keyboard. It never takes away what is already running for a patient.

While locked, the console takes `mdm status`, `mdm reboot`, `mdm unlock`,
`startup run` and `help`. Any other line is answered with `locked by management`; it is not kept
in the history, written to a log or shown to a model. Open questions and
dialogues are closed. Nothing new starts from the device: no app, workflow,
scheduled job or USB share. A `run-app` command is `failed-locked` and does not
wait. The idle screen shows `LOCKED`, the device id and how to unlock.

What goes on:

- A running app or patient screen stays open and usable, with nothing drawn
  over it. The device does not look for pushed profiles while an app or a
  records session is open, so their lock arrives when that ends, or with `mdm
  apply` over SSH. A lock the device fetched itself under an open app counts at
  once (see [The check-in](#the-check-in)).
- Medical listeners, sensors, alarms and logging.
- The startup app still starts after a restart, so that a locked bedside monitor
  that lost power comes back; only Ctrl-C stops it in its 5 seconds. To stop it
  too, send `startup off` with the lock.
- If somebody closed that app, `startup run` starts it again, without a sign-in.
  It starts the one app that was set for the device and no other. It is typed at
  the device: a device with neither keyboard nor serial line needs
  `startup keep`, or to be switched off and on.
- A USB share that is already open, until it is unplugged.
- SSH, with everything it can do otherwise. The lock is for the device's own
  console, not for administrators with a key.

To lift the lock, send a profile with a higher `seq` and `lock off`, or have an
Admin type at the device:

```
mdm unlock --by <user> <password> <code>
```

The report then says `lock off local`. The same profile does not lock the device
again; a newer one can. `mdm unlock` is refused over SSH and for the agent.

Before you lock a device, check:

- **It has an Admin account.** Without one only a profile can unlock it.
- **It gets its time by itself.** The six-digit code needs a set clock, and
  `time set` is not possible on a locked console, only over SSH.
- **More than one Admin can unlock it.** Wrong passwords block that user for 5
  minutes, and anybody at the console can type them.
- **It is not half of a redundancy pair without a witness.** `group takeover`
  is typed at the device and needs `mdm unlock` first.

**The lock does not protect the data on a stolen device.** The storage card can
be taken out, and on present images the key is in the image or on the card.

The device keeps its state in two files. If one is damaged the other counts. If
neither can be read, the device is not locked and takes no profile (MD09) until
an Admin types at its console:

```
mdm reset <seq> <last-command> --by <user> <password> <code>
```

Give the `seq` and the highest command id that were sent to this device: older
profiles and commands are then refused as before. `mdm reset` is refused while
the state can be read.

## Bluetooth

Without these lines a device needs an Admin for every pairing. With them the
site names its sensors once, and staff pair those without an Admin. QEMU-tested
with a simulated sensor, board-untested.

```
bluetooth on
bluetooth level high
bluetooth allow aa:bb:cc:dd:ee:ff
bluetooth allow c4:11:22:33:44:55 random
```

| Line | Meaning |
| --- | --- |
| `bluetooth on` / `off` | The radio. Required with any other `bluetooth` line. |
| `bluetooth level high\|standard\|basic` | How strict. `standard` when left out. |
| `bluetooth allow <address> [random]` | A listed sensor, up to 8, in lower case. `random` = a fixed random address. |
| `bluetooth unmanaged` | Ends the policy, alone. The radio goes off and an Admin decides again. |

| | `high` | `standard` | `basic` |
| --- | --- | --- | --- |
| Pair a listed sensor, with a six-digit code | Staff | Staff | Staff |
| Pair a listed sensor, without a code | Refused | Admin | Staff |
| Pair an unlisted sensor | Refused, also for an Admin | Admin | Admin |
| Connect to an unlisted sensor | Refused | Allowed | Allowed |
| Read, write, notifications without a pairing | Refused | Allowed | Allowed |
| `bt on` at the device | Refused | Admin | Admin |
| `bt off` at the device | Admin | Admin | Admin |

"Staff" is whoever types at the device's own console, without a sign-in. The agent,
scripts, command files and SSH never pair. `bt forget` always needs an Admin, and so does a
pairing when 8 are saved already.

- The lines are one block: a profile with any of them replaces all of them.
- The policy stays until a newer profile replaces it, also after the profile has
  run out. If an Admin switches the radio at the device, that stays until a newer
  profile arrives.
- **A sensor in use is not cut off.** While an app is open, a link that could be
  used before the policy goes on, also after `bluetooth off`; new links and scans follow the
  policy at once. There is no time limit: with an app that never ends, such a link
  lives until the device restarts. To enforce at once, add `command <id> reboot`.
- `lock on` closes the console for `bt` too. Pair first, then lock.
- When the saved policy cannot be read, the radio stays off and the report says
  `bluetooth damaged`. The device repairs it from the delivered profile if that is
  still there and carries `bluetooth` lines; otherwise send a new one that does.

Know these limits before you rely on it:

- **An address can be faked.** The list says which sensor is meant; the six-digit
  code shows that it is the one in your hand. `basic` allows pairing without that
  proof.
- **Staff are not identified** when they pair a listed sensor. The audit row says
  "by policy", not a name.
- **Simple sensors without display or keypad** cannot be used at `high`, and need
  an Admin at `standard`.
- **Sensors that change their address** cannot be listed. They need an Admin at
  `standard` and `basic`, and do not work at `high`.
- **Whoever holds the management key** controls Bluetooth on every device.

Introduce it in this order:

1. Update the certificate service. An older one refuses a report with the new line.
2. Update the devices. An older image refuses the whole profile (MD03).
3. Then publish profiles with `bluetooth` lines.

A device rolled back to an older image does not enforce the policy.

```
python3 tools/nxmdm.py new --device ward3-bed2 --seq 6 --days 30 \
  --bluetooth on --bluetooth-level high --bluetooth-allow aa:bb:cc:dd:ee:ff \
  --out profile.conf
```

## The signing key

Profiles have a signing key of their own, the site's **management key**: a
pair of Ed25519 and ML-DSA-65. It is neither the config-signing key nor the
key for updates, and neither of those can sign a profile. Each site makes its
own and keeps the private halves offline:

```bash
python3 tools/sign_config.py keygen --out mgmt.pem
python3 tools/sign_ota_manifest.py keygen --algorithm ml-dsa-65 --out mgmt-pq.pem
```

The public halves are built into the site's images:

```bash
export NEXUSAI_MGMT_VERIFY_PUBKEY=$(python3 tools/sign_config.py pubkey-hex --key mgmt.pem)
export NEXUSAI_MGMT_MLDSA65_PUBKEY_PATH=$PWD/mgmt-pq.pub
```

To change the key, first build images that also carry the next one
(`NEXUSAI_MGMT_NEXT_PUBKEY`, `NEXUSAI_MGMT_NEXT_MLDSA65_PUBKEY_PATH`). Such a
device takes profiles signed by either pair, never by half of each. Once every
device has such an image, sign with the next pair, and build later images with
it in the first place. A device without a management key refuses every profile.

If the site uses the certificate service, its operator also registers the public
halves there, on the server's console:

```bash
certsvc mdm-key register <tenant-uuid> <the 64 digits of pubkey-hex> mgmt-pq.pub
```

It prints a fingerprint: the SHA-256 of both public keys, one after the other.
Compare it with the hospital by phone. On the hospital's side:

```bash
(python3 tools/sign_config.py pubkey-hex --key mgmt.pem | xxd -r -p; cat mgmt-pq.pub) | shasum -a 256
```

A second `register` replaces the key: a profile signed with the old one that is
not yet approved can then no longer be approved. One already approved is still
handed out; withdraw it if that is not wanted. The service never gets a private
key.

## Publish

```bash
python3 tools/nxmdm.py new --device ward3-bed2 --seq 5 --days 30 --startup door-alert \
    --require door-alert --command '1 run-app door-alert' --out bed2.conf
python3 tools/nxmdm.py check bed2.conf
python3 tools/nxmdm.py sign bed2.conf --key mgmt.pem --mldsa-key mgmt-pq.pem
```

`--days` is at most 365. The signature covers the device path, so a profile
signature cannot be reused for another signed file. `sign` uses `seq` as the
signature counter; the device keeps a floor for that counter too, so sign
profiles in rising `seq` order.

`sign` writes `bed2.conf.sig` and `bed2.conf.upload`. The second one is text
and holds both files, for the page of the certificate service.

## Deliver

Either through [the certificate service](#the-pages-in-the-certificate-service),
where a second person approves, or straight to the device. For the second way,
put both files into `/var/nxmdm/incoming/` as `profile.conf` and
`profile.conf.sig`:

```bash
python3 tools/nxdev.py --host 10.0.0.12 --port 22 push bed2.conf /var/nxmdm/incoming/profile.conf
python3 tools/nxdev.py --host 10.0.0.12 --port 22 push bed2.conf.sig /var/nxmdm/incoming/profile.conf.sig
```

The device looks every 5 seconds while the local console sits at an idle
prompt, and once at boot. It never looks while an app, a GUI or a command is
running. `mdm apply` on the console looks at once.

A profile is applied on its signature alone: no sign-in, no confirmation on
the device. That is what makes unattended management possible, and it means
whoever holds the signing key can change the startup app, restart the device and
lock its console. Agent packages ask for an Admin confirmation in addition; profiles
deliberately do not.

## The check-in

A device that belongs to a certificate service (`server/certsvc`) also fetches
its profile there by itself and leaves its report. It uses the address, the
pinned server certificate and the device certificate of the trust-bundle
check-in. Nothing else in this file changes: the fetched files go to
`/var/nxmdm/incoming/`, and the signature decides.

It needs an image with `NEXUSAI_CERT_SYNC_HOST`, a `DEVICE_ID`, a device
certificate and settings that survive a restart. `mdm status` says which one is
missing:

```
mdm: no check-in: this image has no device id
mdm: last check-in up to date, 212s ago; next in 640s
```

| When | How often |
| --- | --- |
| At the idle prompt | As soon as there is a network, then about every 15 minutes |
| While an app is open | About every 6 hours |
| The report changed | 30 seconds later, at the idle prompt |
| After a failure | 1 minute, doubled each time up to 6 hours |

It never starts over a patient monitor, live video, a recording or a USB
share, or while somebody types; under an open app only after 60 seconds
without input. It may hold the screen for up to 15 seconds then; Ctrl-C ends
it. A lock or a startup app from a profile fetched under an open app is in
force at once, a command waits for the idle prompt.

`mdm sync` checks in now (device console only, not for the agent).

What the service sees: the device's report (names and digests of apps, state
of commands), its certificate and address. What the service can do: hold a
profile back, or offer an older signed one, which the device refuses. It cannot
change one.

## The pages in the certificate service

Under **Devices**, admins and approvers of a hospital see each board: when it
was last seen, the profile it applied, whether it is as the profile wants it,
and its lock. All of that is what the device last reported. A profile that is
approved but not on the device yet is shown as waiting, not as done.

| Step | Who | Where |
| --- | --- | --- |
| Give the board its `DEVICE_ID` | Admin | The device's page. Without one the board is not managed |
| Upload the text of `<profile>.upload` | Admin | The device's page |
| Approve or refuse | An approver who did not upload it, and whose account and the uploader's were not enrolled by one another or by the same person | The device's page |
| Withdraw | Any admin | The device's page |

An approval by a second person is always needed; no setting turns it off. The
approver reads the profile in plain words, every listed sensor address included.
A lock, a restart, Bluetooth level `basic`, the end of a Bluetooth policy and a
lower level than the device last reported are marked.
Comments in the file are not shown, because they could say something else.

The service refuses at once what the device would refuse: a file that breaks a
rule, another device's profile, a signature by another key, a `seq` that is not
higher than the highest one uploaded or reported, a profile that has run out.
It also refuses a command id this device already had, because the device would
skip that command, and `device *`: deliver such a profile over SSH. The device checks
everything again.

**Withdraw** stops handing a profile out. It does not undo it on a device that
already fetched it; for that, upload a new profile. The profile before it is
not offered again: one person alone cannot bring back what two people replaced.

A profile nobody decides about within the time for certificate requests expires.
Disabling the account of the person who uploaded it cancels it. Each step
is a row in the hospital's audit chain, and so is a report whose outcome changed.

The same as JSON, with the portal's session: `GET
/portal/api/tenants/<id>/devices` and `.../devices/<board>`, `POST
.../devices/<board>/device-id` (`device_id`), `.../profiles` (`profile`) and
`.../profiles/<profile>/approve|refuse|withdraw` (`reason` for a refusal), each
with `csrf_token`.

## Many devices

A fleet file lists one device per line:

```
# ward 3
ward3-bed1 10.0.0.11
ward3-bed2 10.0.0.12 22
```

```bash
python3 tools/nxmdm.py fleet ward3.txt --identity ~/.ssh/nexus_admin --known-hosts ward3.hosts
python3 tools/nxmdm.py fleet ward3.txt --push all.conf --csv ward3.csv
```

`fleet` pulls every device's report and prints one table (device, OS version,
applied `seq`, startup app, compliant, notes). With `--push` it first
delivers the profile to the devices the profile names. It exits 2 when any
device is unreachable or not compliant. It is a script run from an
administrator's machine, not a service.

## The report

`/var/nxmdm/report.txt`, rewritten when something changes and by `mdm report`:

```
nxmdm-report 2
device ward3-bed2
os 0.7.0
profile-seq 5
profile-expires 2027-01-24T12:00Z
last-command 2
startup door-alert
lock off
bluetooth on high listed 2
command 1 done run-app door-alert
command 2 needs-person reboot
app door-alert python 5b1f...
missing stock-count
compliant no
end
```

| Command state | Meaning |
| --- | --- |
| `waiting` | Not started yet |
| `needs-person` | A restart the device does not do by itself |
| `started` | Running now |
| `done` | It ran; a restart is `done` once the device is back |
| `failed` | It ran and reported an error |
| `failed-locked` | An app that was not run because the device is locked |
| `expired` | Given up: the profile ran out or was replaced |
| `unknown` | The device lost power during it. It is not repeated |

`bluetooth <on|off> <level> listed <n>` is there only on a device with a
Bluetooth policy, without the addresses. `on` means that the radio runs.

The device saves `started` before a command runs, so no command runs twice.

`compliant no` means a required app is missing or different, the Bluetooth
policy cannot be read, or the last profile was refused (`profile-refused MDxx
<word>`). The report holds
identifiers only: no patient data, no file contents.

## Refusals

| Code | Meaning |
| --- | --- |
| MD01 | Not an `nxmdm 2` file |
| MD02 | No `end` line (cut short), or text after it |
| MD03 | Unknown line or command verb |
| MD04 | A value is malformed (name, number, digest, time) |
| MD05 | Structure: a line missing, twice or out of order, command ids not rising |
| MD06 | Too many commands, required apps or listed sensors, or over 4096 bytes |
| MD07 | Meant for another device |
| MD08 | `seq` lower than the applied one |
| MD09 | The device's own state file cannot be read or written |
| MD10 | Signature missing, wrong, by another key, or with an older counter |
| MD11 | Run out (`expired`), or the device's clock is not set (`clock-not-set`) |
| MD12 | Commands, a lock line or `bluetooth` lines in a profile for every device |
| MD13 | Commands, a lock line or `bluetooth` lines for an image that forgets its state at every restart |
| MD14 | `bluetooth` lines for an image without Bluetooth |

A refused profile changes nothing and is audited. A device whose clock is not
set looks at the same profile again as soon as it has a time.

## On the console

```
mdm status     device id, applied seq, command states, compliance
mdm report     the report, and write it to the file
mdm apply      look at the delivered profile now
mdm sync       check in with the service now (at the device)
mdm reboot     agree to a restart that waits for a person
mdm unlock     lift the lock (Admin sign-in, at the device)
mdm reset      start a new state when it cannot be read (Admin sign-in)
```

The agent may read `mdm status` and nothing else, and it cannot write, replace
or remove anything under `/var/nxmdm`. The state files
(`/etc/agentic/mdm.state` and `.copy`) and the report are written by the kernel only.
Applying, refusing, unlocking and each command write an audit row (`mdm`).

## Limits to know

- **Storage that survives a reboot.** The 5B image uses a new file-system key
  at every boot by default, so a delivered profile, the applied `seq` and the
  startup app it set are gone after a restart, and an older profile would
  then be accepted again until it runs out. Such an image takes no profile
  with commands, a lock line or `bluetooth` lines (MD13). Managed devices need the provisioned key
  (`NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac`).
- **A clock.** Without a set time no profile is applied and no command starts.
  Somebody who can set the clock back can bring an expired profile back to
  life, but not one with a lower `seq`.
- `DEVICE_ID` not set at build time: the device calls itself `unset` and
  accepts only `device *` profiles.
- `run-app` is `failed` when the app is missing, refused, stopped or ends with
  an error. An app that ends normally with a wrong result is `done`, and so is
  a windowed app that goes on in the background.
- `fleet` over SSH has been run only against an unreachable host and with
  unit tests, not against a live device.

## What is not built

- One upload for many devices in the certificate service: each device gets a
  profile of its own.
- `wipe`, left for later.
- Enrollment in a third-party MDM (Intune, Jamf and the like). Those products
  manage the operating systems they have agents for; a connector would have
  to live on a server and translate to profiles.
