# Signed Bluetooth policy

Status: approved by the owner on 2026-12-29. Nothing is built yet.
Date: 2026-12-29

"Owner" marks what the owner decided. "Call" marks a choice made by the author
of this document; the owner can overrule it.

## 1. Purpose

In production, a file signed with the hospital's management key decides about
Bluetooth, instead of an Admin typing a password at every device. (Owner)

Goals

- Switch the radio on or off from a distance.
- Let staff pair the sensors the hospital listed, without an Admin.
- Let the hospital choose how strict a device is. (Owner)

Not goals

- Sensors that prove who they are with a certificate. Standard Bluetooth LE
  pairing has none.
- Bluetooth readings in the patient monitor or its alarms.
- Personal certificates or smart cards for Admins.
- Sensors that change their address (see section 8).

It has failed if a device is less strict than its signed policy says, if staff,
a script or the agent can loosen the policy, or if a policy change cuts off a
sensor while an app is using it.

## 2. What is there today

- `bt on`, `off`, `pair` and `forget` need an Admin sign-in at the local console.
- Connecting, reading and writing need only the local console, or a script with
  the Bluetooth right. Pairing is not required for them.
- Pairing is LE Secure Connections with full-length keys only.
- Management profiles (`nxmdm 2`) are signed with the site's own key, are bound
  to one device, expire, and refuse an older sequence number. The certificate
  service has a second person approve them.
- Bluetooth has run only against a simulated controller, never on a board.

## 3. Approaches

| Approach | For | Against |
|---|---|---|
| **Lines in the management profile, three named levels** (Owner) | One key, one delivery path, one approval; a level is easy to read, test and audit | Rules cannot be mixed |
| Lines in the profile, separate switches | More flexible | Eight combinations to test; a weak mix is easily signed by mistake |
| A signed Bluetooth file of its own | Independent of the profile | A second sequence number, delivery path and approval page |

## 4. The lines

```
nxmdm 2
device ward3-bed2
seq 6
expires 2027-01-24T12:00Z
bluetooth on
bluetooth level high
bluetooth allow aa:bb:cc:dd:ee:ff
bluetooth allow c4:11:22:33:44:55 random
end
```

| Line | Meaning |
|---|---|
| `bluetooth on` / `off` | The radio. Required when any other `bluetooth` line is present. |
| `bluetooth level high\|standard\|basic` | Left out: `standard`. (Owner) |
| `bluetooth allow <address> [random]` | A listed sensor, up to 8, as many as the device can save pairings for. `random` = a fixed random address. |
| `bluetooth unmanaged` | Ends the policy; no other `bluetooth` line may stand beside it. The radio goes off and today's rules apply again. (Call) |

Rules (all Call)

- The `bluetooth` lines are one block. A new profile with any of them replaces
  the whole block; a profile without them leaves the policy as it is.
- Addresses are lower case. A changing (private) address, or `random` on an
  address that is not a fixed random one, is refused: MD04. A repeated line is
  MD05, a ninth address MD06.
- `device *` with a `bluetooth` line is refused (MD12), as for `lock`.
- An image that forgets its settings at a restart refuses the lines (MD13).
  Otherwise a restart would silently remove the policy.
- A build without Bluetooth refuses the profile (MD14, `no-bluetooth`). It is
  never applied in part.
- As with the other settings, `expires` limits when a profile can be applied.
  An applied policy stays until a newer profile replaces it.

## 5. The levels (Owner)

| | `high` | `standard` | `basic` |
|---|---|---|---|
| Pair a listed sensor, with a six-digit code | Staff | Staff | Staff |
| Pair a listed sensor, without a code | Refused | Admin | Staff |
| Pair an unlisted sensor | Refused, also for an Admin | Admin | Admin |
| Connect to an unlisted sensor | Refused | As today | As today |
| List, read, write, notifications on an unpaired link | Refused | As today | As today |
| `bt on` at the device | Refused | Admin | Admin |
| `bt off` at the device | Admin | Admin | Admin |

"Staff" means whoever is at the local console, without a sign-in.

The same at every level

- LE Secure Connections and full-length keys only.
- The agent, scripts and SSH never pair.
- `bt forget` needs an Admin. A saved pairing is never replaced by a new one, so
  a listed sensor that was reset needs an Admin once.
- A locked console refuses `bt`. Pair before locking the device. (Call)

At `high`, a paired link means encrypted, and paired with a code. Scripts follow
the same rule as the console. Scanning stays possible.

If an Admin switches the radio on or off at the device, that stays until a newer
profile arrives, as for the startup app. At `high` only "off" is possible.

A device without a policy behaves exactly as today. `BT=1` in the image counts
only while there is no policy.

## 6. How it works on the device (Call)

- **Format and rules** go into the crate `nxmdm`: the lines, and one pure
  function that answers staff / Admin / refused for a level, a listed or
  unlisted address, and a pairing with or without a code. Console, Python and
  service all ask it, so no path has a rule of its own.
- **The code requirement** goes into the pairing code of the crate `nxbt`. When
  the caller requires a code, it ends the pairing as soon as the two devices
  settle on a method without one, before any key is made. Checking afterwards
  would be too late.
- **The gate** sits in `bt_svc.rs`, below both the console and Python: connect,
  pair and every operation on a connected sensor. At `high`, notifications on an
  unpaired link are dropped.
- **Storage** is a kernel-only file, `/etc/agentic/bt/policy.conf`, with the
  profile's `seq`, closed by `end`. It is not added to `mdm.state`: an older
  image could not read that file any more, and would then lose the console lock
  after an update is rolled back.
- **Order**: policy file, then `mdm.state`, then in force. After a power cut in
  between, the same profile is applied again. If `mdm.state` cannot be saved,
  the old policy file is put back and the profile is refused (MD09).
- **A damaged policy file** means radio off and every use refused. A newer
  profile repairs it; so does `mdm apply` with the present one. This one case is
  an exception to "the same profile does nothing twice".
- **Saved pairings** the policy does not allow are kept but not used.

**Sensors in use.** A policy counts at once for new connections. Links it no
longer allows are closed when the running app ends, or at the idle prompt,
never under an open app. The same holds for `bluetooth off`.

## 7. What people see (Call)

```
bt: policy high (profile 6), 2 sensors listed
bt: refused by policy: this sensor is not listed
bt: refused by policy: this level needs a six-digit code
```

- **Audit:** the applied policy with level and number of sensors, each pairing
  allowed by policy, each refusal. No sensor address, as today. A pairing
  without a sign-in is recorded as made by policy, not by a named person.
- **Report:** `bluetooth <on|off> <level> listed <n>`, only on a device with a
  policy; `bluetooth damaged` when the file cannot be read.
- **Certificate service:** the approver reads the lines in plain words, with
  every address. `basic`, `unmanaged` and a lower level than before are marked.
- **Host tool:** `nxmdm.py new --bluetooth on --bluetooth-level high
  --bluetooth-allow <address>`; `check` and `fleet` know the lines.

## 8. Limits to state in the guide

- **An address can be faked.** The list says which sensor is meant; the
  six-digit check is what shows that it is the one in your hand. `basic` allows
  pairing without that proof.
- **Staff are not identified** when they pair a listed sensor.
- **Simple sensors without display or keypad** cannot be used at `high`, and
  need an Admin at `standard`.
- **Sensors that change their address** cannot be listed. They need an Admin at
  `standard` and `basic`, and do not work at `high`.
- **Whoever holds the management key** controls Bluetooth on every device.

## 9. Introducing it

1. Update the certificate service first: an older one refuses a report with the
   new line.
2. Update the devices. An older image refuses the whole profile (MD03).
3. Only then publish profiles with `bluetooth` lines.

An update rolled back to an older image does not enforce the policy.

## 10. Tests

- Host: every cell of the table in section 5; the new fixtures read alike by
  the Rust parser and `nxmdm.py`; pairing without a code ended before a key
  exists; a damaged or cut policy file; the power-cut order.
- QEMU with the simulated controller: staff pair a listed sensor; refusals at
  each level; console and Python alike; an Admin cannot go below `high`; a
  policy arriving under an open app; restart; no address in a log.
- Service: approval page, report with and without the line.
- Board: not possible until the radio itself has worked on a 5 Plus.

Compliance: the control catalog and risk register get entries of their own. The
owner's acceptance of the present device-management risk does not cover this.

## 11. Order of work

1. First radio test on the board, with `BT=1`. If the radio does not work there,
   the policy has nothing to control yet.
2. Format, rules and host tool.
3. Pairing requirement, gate and storage on the device; QEMU test.
4. Certificate service page and report.
5. Guides and compliance entries.

Left to the builder: names of functions, exact wording of messages, how the
steps are split into commits.
