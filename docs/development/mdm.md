# Device management profiles (`nxmdm 1`)

A management profile is one small signed text file that tells a device which
app starts at boot, which apps must be installed, and which one-time commands
to run. The device answers with a report file. Nobody has to stand at the
console.

Status: QEMU-tested (`make test-mdm`), not yet run on a board. There is no
management server and the device does not fetch profiles from the network;
see [What is not built](#what-is-not-built).

## The file

```
nxmdm 1
device ward3-bed2
seq 5
startup app door-alert
require app door-alert
require app stock-count
command 1 run-app door-alert
command 2 reboot
end
```

| Line | Meaning |
| --- | --- |
| `device <id>` or `device *` | The one device this is for, or every device. The id is baked into the image: `make flash DEVICE_ID=ward3-bed2`. |
| `seq <n>` | Rises with every profile you publish. A device refuses a lower number than the one it applied. |
| `startup app <name>` / `startup off` | The app `app run <name>` starts at boot. Leave the line out to leave the setting alone. |
| `require app <name>` | The report lists the app as `missing` when it is not installed (up to 16). The device does not install it. |
| `command <id> reboot` | Restart, 10 seconds after the notice on the console. |
| `command <id> run-app <name>` | Run an installed app once. |
| `end` | Required last line; a file cut short is refused. |

Command ids rise within a file (up to 8 commands). The device remembers the
highest id it has run and never runs that id or a lower one again, so a
profile that stays on the device does not reboot it at every boot. To send a
new command, publish a new profile with a higher `seq` and a higher id.

A profile acts once. The applied profile stays in the folder and is looked at
again at every boot, where it does nothing: if an Admin changes the startup
app on the device afterwards, that stays until a profile with a higher `seq`
arrives. `seq` starts at 1.

There is no `lock` and no `wipe`. A correctly signed profile that carries
either is refused.

## Publish

```bash
python3 tools/nxmdm.py new --device ward3-bed2 --seq 5 --startup door-alert \
    --require door-alert --command '1 run-app door-alert' --out bed2.conf
python3 tools/nxmdm.py check bed2.conf
python3 tools/nxmdm.py sign bed2.conf --key config-signing.pem --mldsa-key config-signing-pq.pem
```

The key is the device's config-signing key (the ConfigVerify role, the same
one that signs agent packages). Keep it offline. The signature covers the
device path, so a profile signature cannot be reused for another signed file.
`sign` uses `seq` as the signature counter; the device keeps a floor for that
counter too, so sign profiles in rising `seq` order.

## Deliver

Put both files into `/var/nxmdm/incoming/` as `profile.conf` and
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
whoever holds the signing key can change the startup app and restart the
device. Agent packages ask for an Admin confirmation in addition; profiles
deliberately do not.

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

`/var/nxmdm/report.txt`, rewritten after every look and by `mdm report`:

```
nxmdm-report 1
device ward3-bed2
os 0.7.0
profile-seq 5
last-command 1
startup door-alert
app door-alert python
missing stock-count
compliant no
end
```

`compliant no` means a required app is missing or the last profile was
refused (`profile-refused MDxx`). The report holds identifiers only: no
patient data, no file contents.

## Refusals

| Code | Meaning |
| --- | --- |
| MD01 | Not an `nxmdm 1` file, or over 4096 bytes |
| MD02 | No `end` line (cut short) |
| MD03 | Unknown line or command verb |
| MD04 | A value is malformed (name, number) |
| MD05 | Structure: a line twice or out of order, command ids not rising |
| MD06 | Too many commands or required apps |
| MD07 | Meant for another device |
| MD08 | `seq` lower than the applied one |
| MD09 | The device's own state file cannot be read |
| MD10 | Signature missing, wrong, or with an older counter |

A refused profile changes nothing and is audited.

## On the console

```
mdm status     device id, applied seq, last command, compliance
mdm report     the report, and write it to the file
mdm apply      look at the delivered profile now
```

`mdm apply` is refused for the agent, and the agent cannot write, replace or
remove anything under `/var/nxmdm`: when a signed profile reaches the device
is the operator's choice. The state file
(`/etc/agentic/mdm.state`) and the report are written by the kernel only.
Applying, refusing and each command write an audit row (`mdm`).

## Limits to know

- **Storage that survives a reboot.** The 5B image uses a new file-system key
  at every boot by default, so a delivered profile, the applied `seq` and the
  startup app it set are gone after a restart, and an older profile would
  then be accepted again. Managed devices need the provisioned key
  (`NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac`).
- `DEVICE_ID` not set at build time: the device calls itself `unset` and
  accepts only `device *` profiles.
- The hybrid (ML-DSA) signature path is not covered by `make test-mdm`, which
  uses a lab key with `NEXUSAI_ALLOW_CLASSICAL=1`.
- `fleet` over SSH has been run only against an unreachable host and with
  unit tests, not against a live device.

## What is not built

- A management server (publishing page, device inventory, command queue).
- A network check-in: the device does not fetch a profile by itself.
- `lock` and `wipe`. On a device that may be showing a patient monitor these
  need the owner's decision first.
- Enrollment in a third-party MDM (Intune, Jamf and the like). Those products
  manage the operating systems they have agents for; a connector would have
  to live on a server and translate to profiles.
