# Firewall (fw)

How to configure the firewall: packet-filter rules are managed with the
`fw` command family, e.g. `fw add ... allow`.  With NO rules nothing is
filtered.  From the first rule on the default policy is Drop: every
service you need (SSH, FHIR, MLLP, DICOM, 11073) needs an allow rule.

## Status and inspection

- `fw status` — enabled state, rule count, default policy, packet counters.
- `fw list` — every rule with id, priority, protocol, src/dst CIDR + ports,
  action, enabled flag, comment.
- `fw stats` — evaluated/allowed/dropped/rejected/default-hit counters;
  `fw stats reset` zeroes them.

## Adding rules

```
fw add <tcp|udp|icmp|any> <src-cidr|*> <dst-cidr|*> \
     [sport <lo[-hi]>] [dport <lo[-hi]>] [prio <n>] \
     allow|drop|reject [comment <text>]
```

- Addresses are `a.b.c.d/prefix`, a bare IPv4 address, or `*` (any).
- `sport`/`dport` take a single port or a range (`8000-9000`).
- Default priority is 100; lower `prio` numbers evaluate earlier.
- `comment` consumes the rest of the line (max 32 chars stored).
- The table holds at most 64 rules (`fw add: rule table full` past that).

Examples:

```
fw add tcp * * dport 22 allow comment SSH management
fw add tcp 192.168.1.0/24 * dport 8443 allow comment FHIR
fw add tcp * * dport 2575 allow comment MLLP
fw add tcp * * dport 11112 allow comment DICOM SCP
fw add tcp * * dport 11073 allow comment IEEE 11073
fw add udp * * sport 53 allow comment DNS replies
fw add any * * drop comment catch-all
```

## Changing and removing rules

- `fw del <id>` — delete a rule (ids come from `fw list`).
- `fw enable <id>` / `fw disable <id>` — toggle a rule without deleting it.
- `fw flush` — remove ALL rules.
- `fw policy allow|drop` — default action for unmatched traffic.  This is
  the switch that decides whether a configuration mistake fails open or
  closed; keep it `drop` on medical/HIPAA deployments.
- `fw on` / `fw off` — master switch; `off` is pass-through: your rules rest,
  and the agent never switches it back on.  Only the agent's SSH blocks (see
  Notes) work while it is off.  Never ship `off`.

## Persistence

- `fw save` writes the rule table + default policy + enabled flag to
  `/etc/fw_rules.bin`; `fw load` restores it, and boot restores it
  automatically when the file exists.
- `fw add`/`fw del` from the console do NOT persist by themselves — always
  finish a configuration session with `fw save`.
- On default images (per-boot FS key) the filesystem is wiped at every
  boot, so saved rules evaporate — re-apply after boot, or use a
  provisioned-hmac FS key (see `handbook show storage`).

## Notes

- The agent control plane also installs lockdown rules on live traffic
  (`agent_control` → `add_rule_live`); operator `fw` rules and agent-managed
  rules share the same table, and the `firewall` agent workflow audits the
  ruleset every 30 s.
- Three wrong SSH logins from one address within a minute, or ten within an
  hour, make the agent block SSH for that address (rule comment
  `agent-ssh-lockdown`).  Others can still log in.  Ten within an hour from
  four or more addresses close SSH for everyone.  `fw status` shows who is
  blocked and for how long.  A block covers only the port SSH uses (22, or the
  one set with `sshd port`) and lifts by itself after 15 minutes; it comes back
  if the wrong logins go on.  While the agent's blocks are the only rules, all
  other ports stay open.  Clients refused by HTTPS, FHIR, HL7, DICOM or 11073
  do not count.  To lift one earlier: `fw del <id>`, `fw save`.
- `fw ssh-allow add <ip>` keeps SSH open for your own computer when it is
  closed for everyone (up to 8 addresses; `fw ssh-allow` lists them,
  `fw ssh-allow del <ip>` removes one).  Wrong logins from it still block it.
  Local console only.
- Management-plane changes (`fw_config`, agent lockdown) auto-persist and
  are recorded in the security log (subsystem `firewall`); console `fw`
  edits are NOT logged and not persisted — use `fw save`.
