# EFS2 on-disk format v6

Reference for the metadata format introduced 2026-11-26 (b5955a1d) and the
rules around migrating to it.  Code: `src/kernel/fs.rs`, the pure
derivation leaf `src/kernel/efs2_siv.rs`, the staging-tool mirror
`tools/stage_nexusai_fs_image.py`.  Nothing here is board-verified; the
evidence is host tests on the real `fs.rs` and QEMU
(`make test-efs2-migration`).

## Why v6

Format v5 encrypted the superblock and every 4 KiB log record with ChaCha20
under one constant nonce (`EFS2Meta`) and a positional counter
(`efs2_siv::v5_counter`): log slot `s` sector `k` shared keystream with slot
`s+d` sector `k-d` and with superblock sectors 1-7.  Records are mostly zero
padding, so the keystream for a neighbour's first sector was on the card in
clear.  Without the key, a card holder could read every file and directory
name, record headers and inline files up to 3993 bytes (P-1).

## Derivation (`efs2_siv`)

One code path, two formulas (`efs2_siv::MetaStream`, `xor_meta`):

| format | keystream for one metadata write |
|---|---|
| v5 | nonce `EFS2Meta`, counter `(first_index + sector) * 8 + block`; superblock `first_index` 0, slot `s` -> `1 + s` |
| v6 | SIV: `tag = HMAC-SHA256(K_mac, label ‖ plaintext)` stored in clear; nonce `domain << 56 ‖ tag[0..8] & (2^56-1)`, counter `(tag[8..16] & (2^58-1)) << 6 + block` |

v6 domains are 0x52 (record) and 0x53 (superblock), disjoint from the data
area and from v5 (top byte 0x45).  Two different plaintexts share a window
only on a 114-bit IV collision (at most q^2 / 2^115 for q writes; this is a
probabilistic bound).  The same plaintext written twice gives the same
ciphertext, so equality is visible.  This is the generic SIV composition
(PRF-derived IV, then a stream cipher), not AES-SIV (RFC 5297).

Layout: a v6 record is `[tag 32][body: the v5 field layout, version 6]`.  The
v6 superblock is sector 0 only: `"EFS2", version` XOR the v5 keystream bytes
0..8, then the tag, then the body (region, log records, generation, flags,
checkpoint records, scratch LBA, volume id at body offset 32..48).  Every
kernel that has the key can read the version byte, so a v5 kernel sees "6"
and refuses the volume.  Sector 1 holds the clear scrub marker (below),
sectors 2-7 are zero.

## File dates (2026-12-22)

The last 4 bytes of a record body (offset 4060, `fs.rs` `R_MTIME`) hold the
time of the write as Unix seconds, u32 LE; 0 = no date.  They were zero
padding under the MAC before and no reader looked at them, so the version
stays 6: an older volume reads as "no date", and an older v6 kernel (A/B
fallback) still mounts a volume written here (its own log-wrap checkpoint
then drops the dates).

- Only CREATE, WRITE_INLINE, EXTEND and TRUNCATE set a file's date.  Rename,
  link and chmod do not.  A directory keeps its creation date.
- The clock not set at the write = no date, also for a file that had one.
- New inline files stop at 3989 bytes and new extent lists at 498 entries per
  record, so the date has room.  The read limits stay 3993 and 499; such an
  older record copied by a checkpoint keeps no date if it leaves no room.
- v5 records (migration deferred) and staged images carry no date.

## Record binding (2026-11-27, crypto review I-2)

v6 had not shipped, so this changed without a new version number.

- `tag = HMAC-SHA256(K_mac, "EFS2-RC6" || volume_id(16) || slot(u32 LE) ||
  body)`.  The volume id is 16 random bytes drawn at every format (and by
  the migration for a migrated volume), stored in the MACed superblock
  body; the superblock MAC covers it.
- A record therefore verifies only in the slot it was written to and only
  in its own volume.  Copying an old record of one file into a free slot
  (rolling back that one file while the audit log moves on) no longer
  works, and neither does copying a record between cards that share a key.
- A v6 superblock with an all-zero volume id was written by an unshipped
  kernel (b5955a1d .. 2026-11-27) whose records are not bound: the boot
  degrades (`v6-pre-binding`) instead of mounting it empty.
- What the tag does NOT give: protection against someone holding the key
  (on `provisioned-hmac` images that is anyone holding the card, see
  SECURITY.md), detection of a truncated tail (the newest records zeroed),
  or detection of a whole-image rollback.  There is no monotonic anchor.

## Replay rule (2026-11-27)

The code is the comment on `FileSystem::replay_log`.  The facts it rests on:
a format and every log-wrap checkpoint start a generation at slot 0, at a
seq that is a multiple of `log_records`; each record lands at
`seq % log_records`; a generation never holds more than one lap.

1. A slot holds a **record** when it verifies (v6: under this volume id and
   this slot), carries the mounted generation and `seq % log_records ==
   slot`.  Zeros, a torn write, an older generation of this volume, another
   volume's or another key's record, a record moved from another slot: not
   a record.
2. The **committed log** is the run of records from slot 0 to the first
   slot that is not one (or all slots: a full generation, the next write
   wraps).  Seqs inside it must be consecutive, `seq(s) = seq(0) + s`;
   otherwise the mount is refused.
3. Past the committed log, a torn tail and residue are ignored (unchanged).
   But if one of the next 64 slots holds a record of this volume and
   generation, the slot in front of it is a lost record in the MIDDLE of
   the log, not the tail: the mount is refused (`log-replay`, degraded boot,
   never a format), instead of truncating and later overwriting
   acknowledged records.  A power cut tears at most the record being
   written and leaves only zeros or residue behind it, so a legitimate log
   never trips this — **provided the card never loses or reorders an
   acknowledged write** (see "Durability assumption").  If it does (SD FTL
   behaviour on power loss, paired-page corruption, a retention or
   read-disturb error on an older record), the mount fails on every boot.
   Since 2026-11-27 the local operator can read the committed prefix back
   read-only with `fs salvage` (below) instead of only `format fs CONFIRM`,
   which destroys the volume; the records past the hole stay unread, and
   there is no host tool for a card image (open items below).  A hole
   wider than 64 slots reads as a truncated tail, as every hole did before.

How the special logs look under this rule:

| log | committed log | past it |
|---|---|---|
| fresh format | empty (slot 0 is zero) | zeros (the format zeroed the log) |
| torn tail | slots before the torn one | the torn slot, then zeros/residue |
| full generation | all slots | - |
| checkpoint cut after k records (G+1) | k records of G+1 | G records: older generation, not records |
| checkpoint cut before its first record | none under G+1; the previous-generation fallback replays all slots under G (rule 2: a full generation) | - |
| v5 volume (migration source, or written while deferred) | rules 1-2 | ignored; the hole check is NOT applied (v5 logs can carry same-generation residue of an old format) |
| migration in progress | rules 1-2, slots read v6 / v5 / scratch | ignored (no hole check while migrating) |

The migration converts exactly the committed log (all slots after a
previous-generation recovery) and zeroes every other slot, so a migrated
volume carries no residue that rule 3 could trip over — except slots that
verify as records of THIS volume and ANOTHER generation (binding final
review m-1, 2026-11-27): they can be the only copy of the files a cut
checkpoint lost (slot 0 torn), so they are kept (a v5 one converted to v6
under the new id: v5 is readable without the key), and the scrub marker
covers them for the next format.  Another generation is never a record of
the mounted one, so rule 3 cannot trip on them.  The empty-log mount scrub
keeps v6 records of this volume id and another generation the same way.  A
stale record of the MOUNTED generation is zeroed as before: once the log
grew back to the slot in front of it, the replay would take it as
committed.

## Formats zero the log (2026-11-27, crypto review I-1)

A format used to write one superblock and leave the previous volume's whole
log on the card; a v5 log is readable WITHOUT the key (P-1).  That covered
every per-boot-key boot, `format fs CONFIRM`, a format after a migration
that found no free unit, and a region whose magic was destroyed.  Now every
format (`FileSystem::format`):

1. reads the clear **scrub marker** in superblock sector 1 (`"EFS2SCRB"`,
   log records, region sectors, high-water slot H, a 4-byte SHA-256 check;
   no secret: it only says how far the log was written).  No valid marker
   (first format by this kernel, after a migration, after a v5 superblock,
   another geometry): H = the whole log;
2. writes the new superblock (new volume id) — the old volume is gone;
3. zeroes sectors 2-7 and rewrites the marker with H;
4. zeroes log slots `[0, H)` (64 KiB at a time, reading first and writing
   only non-zero chunks, watchdog petted);
5. sets the marker to 0.

Every record write moves the marker ahead of itself in 256-slot (1 MiB)
steps before the record lands.

**Invariant (security review, 2026-11-27): an empty log is always
scrub-pending.**  A mount that replays zero records (and no cut checkpoint
is open) zeroes log slots `[0, H)` for a valid marker, else the WHOLE log,
before anything else writes, then sets the marker to 0.  So a cut anywhere
after step 2 — including before the new marker landed, and including a
deferred v5 format (a v5 superblock covers sector 1, there is never a
marker) — is finished by the next mount; a cut before step 2 leaves the old
volume mounted and unchanged.  No extra durable state is needed.  Cost: one
log read per mount of an empty volume without marker 0 (an empty v5 volume
reads its whole log at every mount while it stays empty).  Host test
`fs_format_power_cut_never_leaves_the_old_log` cuts power after every
sector write of a format over v6, over v5 and on a deferred boot.

**Cost.**  The largest log is 262 144 sectors (128 MiB, any region of 512 MiB
or more, so every SD card).  The full scrub reads it once: about 1.9 s at
the 69.7 MB/s READ rate measured on the 5B (project notes; no write rate
measured — SD writes are typically 10-40 MB/s), plus writing whatever is
not zero yet (all of it, once, on a card with an old log: roughly 3-13 s at
those rates).  It happens once per card (no marker yet).  Afterwards a
format zeroes only the slots written since the previous one, rounded up to
256: a per-boot-key boot that wrote m metadata records pays about
ceil(m/256) MiB at the next boot (typically 1-2 MiB, tens of ms).  The
migration leaves a marker at the end of the committed log.

**Residue that can remain.**  After a cut inside a format: until the next
mount (which finishes the scrub).  Slots an unshipped v6 kernel (b5955a1d ..
2026-11-27) or a v5 kernel wrote without moving the marker: they destroy
or ignore it — a v5 superblock covers sector 1, so the next format scrubs
everything; an unshipped v6 kernel keeps the marker but does not move it,
so its records past the marker stay until overwritten.  An attacker who
rewrites the marker can make a format skip slots, but such an attacker can
already read the card.  A format that changes the region's geometry scrubs
the NEW log; old metadata now inside the new data area stays until data
overwrites it.  Flash wear levelling can keep retired sectors.

**What `format fs CONFIRM` wipes.**  The superblock (new volume id and
generation), superblock sectors 2-7 and the whole metadata log (every
name, record header and inline file).  NOT the data extents: they stay on
the card encrypted under the data key, unreachable without metadata, until
new files overwrite them.  Under a per-boot key that key is gone at power
off; under a persistent key (and on `provisioned-hmac` images, for anyone
holding the card) they can be decrypted sector by sector and carved.

## Durability assumption (stated once)

There is no flush barrier.  A write that returned (and, where the code
reads it back, reads back) is taken as durable, and writes are taken to
persist in the order they were issued, with 512-byte sectors atomic.  This
is unverified on the RK3588 SD card (the driver does not enable the SD
cache).  The migration reads the scratch copy back before it overwrites a
slot (M-4).

## Migration state machine (`try_mount`)

```
v5 volume ──mount, gate Allow──▶ MIGRATING (v6 SB + flag + scratch LBA)
   │                                 │ per slot: v6 copy -> scratch -> slot,
   │                                 │ read back; invalid slots zeroed
   │                                 ▼
   │                             v6 (flag cleared, scratch zeroed)
   └──mount, gate Defer──▶ v5, written as v5 (R1) ──next mount, Allow──▶ ...
```

A cut during MIGRATING is resumed by the next mount: every slot then reads
as v6, as v5, or from the scratch copy.  An interrupted migration is always
finished, even on a probation boot, because its superblock is already v6.
No free extent unit for the scratch copy leaves the boot degraded, and the
v5 volume is left readable.

## Probation deferral (R1, owner decision 2026-11-26)

An OTA trial boot that migrated and then failed probation would fall back to
the previous slot.  A kernel there older than c5acdf3f formats any volume it
cannot read.  So the migration waits until the running image is confirmed:

- **Decided before the mount.** `/ota/state.bin` lives in the volume, so
  main.rs uses only what lives outside it: the BCB (raw sectors on the boot
  medium, read with one retry) and the measured-boot handoff.  The pure gate
  is `ota_boot_reconcile::fs_migration_gate` (gate review, 2026-11-27):
  - no BCB and no handoff (QEMU, a directly flashed card without the
    first-stage skeleton, first boot): **Allow**.
  - BCB read, nothing pending, and the slot the handoff names as booted is
    the BCB's active slot (or there is no handoff): **Allow**.  If the
    booted slot is NOT the active slot, **DeferUnknown**: the skeleton boots
    slot A whenever it cannot decode the BCB, whatever the active slot is,
    so that boot may be running another slot's kernel.
  - a pending slot with tries 2, 1 or 0, or a handoff (v1 or v2) that names
    the pending slot as booted: **DeferProbation**.
  - pending with tries 3 (no `choose()` ran): **Allow** only if the running
    slot is the active slot (or there is no handoff), else DeferUnknown.
  - tries above 3 (no first stage writes that; a corrupt or forged BCB):
    **DeferUnknown**, unless a handoff names the pending slot as booted.
  - this kernel cannot read the BCB but a first stage ran (any v2 handoff,
    `bcb_invalid` set or not, or a v1 handoff): **DeferUnknown**.
- **DeferUnknown is BOUNDED.** It defers at most `fs::DEFER_BOUND_BOOTS` (3)
  consecutive boots, counted in v5 superblock byte 25 (HMAC'd, ignored by
  every v5 reader), then migrates.  A boot with positive BCB evidence of a
  trial (DeferProbation) resets the count.  After the mount the kernel
  knows more: if its own `/ota/state.bin` says `PendingBoot`, the reconcile
  verdict is `Probation` or `PendingUnknownToKernel`
  (`ota_boot_reconcile::trial_may_be_running`), or a candidate is armed
  during this boot (`ota_doorbell::deliver`), `fs::note_ota_trial_pending`
  takes this boot back out of the count and holds it below the bound.  So a
  boot of a known trial never reaches the bound and never migrates, and a
  trial armed after the bound was reached (or after `fs migrate CONFIRM`)
  cancels the migration the next mount would have run.  A count write that
  fails is reported every such boot (UART WARNING + Failure row
  `boot_count_not_written`).
- **`fs migrate CONFIRM`** at the local console asks for the migration at
  the next boot (audited).  It is refused under DeferProbation and whenever
  the kernel knows a trial is pending or running (`PendingBoot`, active
  probation, or `note_ota_trial_pending` this boot).  The boot line points
  at the verb only after the OTA reconcile found no trial.
- **DeferProbation is never overridden.** Its count (byte 26) belongs to one
  trial: byte 27 holds a tag of the pending slot's manifest version
  (`ota_boot_reconcile::fs_trial_tag`), and a different trial restarts the
  count.  After 3 deferred boots of the same trial each boot prints a
  WARNING line and writes a Failure audit row (`trial_slot_not_confirming`).

  The full 14-row BCB x handoff table is the doc comment on
  `fs_migration_gate` and is host-tested row by row
  (`every_row_of_the_gate_table`):

  | # | BCB (kernel read) | pending / tries | handoff | gate |
  |---|---|---|---|---|
  | 1 | none | - | none | Allow |
  | 2 | none | - | v2, `bcb_invalid` set | DeferUnknown |
  | 3 | none | - | v2, `bcb_invalid` clear | DeferUnknown |
  | 4 | none | - | v1 | DeferUnknown |
  | 5 | read | nothing | none | Allow |
  | 6 | read | nothing | v1 / v2 | booted == active: Allow; else DeferUnknown |
  | 7 | read | pending, 3 | none | Allow |
  | 8 | read | pending, 3 | v1 | booted == pending: DeferProbation; booted == active: Allow; else DeferUnknown |
  | 9 | read | pending, 3 | v2, booted != pending | booted == active: Allow; else DeferUnknown |
  | 10 | read | pending, 3 | v2, booted == pending | DeferProbation |
  | 11 | read | pending, 2 / 1 | any | DeferProbation |
  | 12 | read | pending, 0 | booted == pending | DeferProbation |
  | 13 | read | pending, 0 | none / booted != pending | DeferProbation |
  | 14 | read | pending, > 3 | none / booted != pending | DeferUnknown (booted == pending: DeferProbation) |
- **While deferred** every metadata write uses v5 (`write_version`).  That
  covers records, the log-wrap checkpoint, superblock flag writes, and a
  format of a blank region or `format fs CONFIRM`.  The bytes are those of
  the pre-v6 writer.  The host test checks them against the c5acdf3f staging
  tool's records and superblock.  **The v5 leak persists for everything
  written during probation.**  A format on a deferred boot writes v5 only
  over a v5 volume or a region with no recognisable superblock; a device
  whose superblock said v6 (or newer) on this boot is formatted as v6, since
  the deferral protects an existing v5 volume and a downgrade would only
  bring the leak back.
- **On confirmation** `ota_probation::on_confirmed` lifts the gate and
  writes an audit row (`fs/on_disk_format_migration_at_next_boot`), but only
  when the BCB confirm write landed (`BcbUpdateOutcome::confirm_landed`).  If
  it did not, the BCB still shows probation and the next boot defers, so the
  gate stays deferred this boot too (a format stays v5) and a Failure row
  `fs/on_disk_format_migration_still_deferred:bcb_confirm_not_written` is
  written instead.  The migration is not run online: it rewrites every log
  slot and is tested only as the mount step, before any other writer exists.
- **Visibility.** On every deferred boot, an unconditional boot line
  `on-disk format 5 kept, v6 migration deferred (<reason>, boot n ...)` and
  an audit row `fs/on_disk_format_migration_deferred`.  `fs` shows `FS
  format v5 (migration deferred: probation, n/3)` (with `OTA trial pending`
  for an unknown state the kernel resolved after the mount) and `svc status`
  shows `svc: fs format v5 (...)`, or `format v6`.
- **Which devices migrate at the first mount.** Devices not under OTA (no
  BCB and no first-stage handoff) and devices whose BCB the kernel reads
  with nothing pending and the active slot booted.  A board booted by the
  skeleton whose BCB the kernel cannot read (a card prepared before OTA-3 or
  without `--ab`, a build without `blk-tf-sdmmc`) is row 3/4: it defers for
  3 boots (leaky v5 writes and the "unknown" line each boot), then migrates.
- **Residual.** The kernel cannot see the other slot's kernel build (the BCB
  stores manifest versions only).  After migration, any boot of a
  pre-c5acdf3f kernel in the other slot formats the volume, and no failed
  OTA is needed for that: the skeleton boots slot A on ANY failure to read
  the BCB, so on a device whose active slot is B a single storage glitch can
  run slot A's kernel.  The gate also still allows row 7 (pending, tries 3,
  no handoff: a failed skeleton writeback plus a lost handoff) and counts
  unknown boots that an older kernel's boots separate (that kernel does not
  reset byte 25).  Rule (release gate, `docs/development/releases.md`): the
  first v6 release must be preceded by a never-format release (at or after
  c5acdf3f) in BOTH slots, or be confirmed in both slots.

## Degraded mode (c5acdf3f; visible, fail-closed and audited since 2026-11-27)

Only a blank region (all zero / all 0xFF), or — on a per-boot-key build — a
volume under the previous boot's key (`NoVolume`) is formatted.  On a
`provisioned-hmac` build a non-blank region that does not open under this key
degrades (`foreign-or-rekeyed`: another build host's seed, a re-provisioned
image, a foreign filesystem).  `tools/flash_device.py` KEEPS the volume on a
full image flash (since 2026-11-27: a reflash under the same key keeps users,
recordings and the audit chain) and prints that a card last written under
another key boots degraded; `--wipe-fs-volume` (typed `WIPE`, or `--yes`)
zeroes the EFS2 superblock after the image, base taken from the image's
KV-region marker (no marker: refused before any write), so the first boot
formats a blank region.
Any other mount failure (log replay, HMAC, geometry, a newer version, an
unreadable superblock, a migration that cannot finish, v5 over v6, a
pre-binding v6 volume) and a failed SD medium (`medium-unavailable`) boot on
the in-RAM store and leave the device untouched.

While degraded (`persistence_policy`): a red `STORAGE OFF - NOT SAVED`
indicator in the wm taskbar, gui.py window title bars and the NXUI window
title / monitor footer, one non-modal toast per gui.py session; recordings,
exports, USB sharing and operator/app writes under `/rec/`, `/var/`,
`/videos/` are REFUSED (`fs_acl::write_allowed`), other paths are written to
RAM (warned); no first-user bootstrap, autonomy at most Advisory, only
Advisory-tier agent tools.  `fs salvage` (below) reads a committed prefix back
first where one exists.  `format fs CONFIRM` at the local console resolves
it: it keeps a verified volume's own (confined) region, refuses without the
RNG and on a failed medium, re-creates the boot directories, restarts the
persisted audit chain with the format rows first, and leaves the state
"reboot REQUIRED" (prompt and display).

## Salvage: `fs salvage` (2026-11-27)

A degraded boot whose mount failed at `log-replay` (a hole, rule 3, or a
committed log that does not validate) or `migration` (the whole log
replayed, the v5 -> v6 migration could not finish) has a committed prefix:
the records from slot 0 up to the first slot that is not a record.  Three
verbs at the LOCAL console (refused over SSH, from an agent or Python —
the `format fs CONFIRM` gate):

- `fs salvage status` — a read-only scan: the stage, the log slots, the
  prefix length, the first hole slot, the valid records of this volume and
  generation AFTER the hole, and the dirs / files reachable from the root
  of the replayed prefix (inline-readable vs extent-backed).  Ids and
  counts only, never a name (the console is tee'd to a persisted log).
- `fs salvage mount CONFIRM` — the prefix is opened as a SEPARATE,
  READ-ONLY `FileSystem` instance (`salvage`, held in `SALVAGE_VIEW`).  The
  global file system stays the degraded RAM store throughout (security
  review, 2026-11-27): `ls`, `cat`, SFTP, Python, agent tools and every
  kernel config or security load (ssh keys, sshd config, the fs ACL,
  revocation lists, server pins, the user store, the trust bundle, autonomy)
  keep seeing the live RAM store and NEVER the prefix, which may be an older
  state (a revoked key or a removed user would come back).
- `fs salvage ls [path]`, `fs salvage cat <path>` — read the view, local
  console only.  Names and bytes go to the wire ONLY (`Uart::write_echo`,
  not teed into `/var/log/console.log`, which SSH, SFTP, Python and agents
  can read; fix round 1 C-1); control bytes are shown as `\xNN`; `ls`
  reports entries it could not show.  Count/status lines are teed.  The
  whole `fs salvage` family is kept out of the command history, so its
  paths never reach `/var/log/console-command-history.log` and the
  per-command audit row hashes as 0.
- Read gate (fix round 1 H-1), before the view is touched: the LIVE
  `fs_acl::read_allowed` (kernel-only files, `deny` entries; ACLs are never
  loaded from the view) for `ls`, `cat` and a copy source; and, for `cat`
  and a copy source, a FIXED rule independent of the table: `/etc`, `/ota`,
  `/var/lib`, `/var/log` and the encrypted AI memory are never read out —
  salvage is for operator data, not for extracting keys, users, pins, ACLs,
  the trust bundle or the audit chain from an older volume.
- `fs salvage copy <path> <dest>` — the explicit step that brings an inline
  file into the RAM store, through the normal operator write gate
  (`fs_acl::write_allowed`: while degraded `/rec`, `/var`, `/videos` are
  refused).  The copy is always named `<dest>.SALVAGED` and never overwrites
  an existing file.  USB export of a salvaged file is only the normal
  signed-in export of such a copy, and that stays refused while storage is
  OFF.
- `fs salvage off` — the view is dropped (also by a backend switch).

What makes it safe:

- **Nothing is written to the damaged device.**  The salvage instance's
  `disk_write` — the single device-write path of EFS2 — refuses every
  write, so no log append, checkpoint, superblock flag, scrub or migration
  can happen.  The mount never calls `mounted()` (no report-flag write, no
  `/lost+found` re-attach).  Host test: zero device writes across
  status + mount + reads + off, and a byte-identical image (QEMU, after the
  guest's power-off).
- **Storage stays OFF.**  `FS` stays the degraded RAM store, so
  `persist_state()` is Degraded: the `STORAGE OFF - NOT SAVED` indicator,
  every fail-closed gate (recordings, exports, USB sharing, first-user
  bootstrap, autonomy clamp, agent mutations, OTA) stay as they are.  No new
  indicator text, so the `ui_layout` chrome is unchanged.
- **Not across reboot.**  Nothing is persisted; every boot starts degraded.
- **Only where a prefix means something.**  Refused for every other stage:
  `foreign-or-rekeyed`, `newer-version`, `no-volume` (another key, a foreign
  or newer format), `superblock-*` (no trusted map), `v6-pre-binding` and
  `v5-superblock-over-v6` (records not bound to this volume), and
  `medium-unavailable`.  The superblock is re-verified at every
  `status`/`mount`.  An UNREADABLE slot (EIO) ends the prefix like an
  integrity hole and is reported as `(unreadable)` (fix round 1 I-1): for
  a read-only prefix that is exactly as safe; the normal mount still fails
  on it.  Unreadable slots after the hole are counted.  A prefix that does
  not replay or validate is refused; a scan and a replay that disagree are
  refused.  A prefix that ends inside a cut log-wrap checkpoint is reported
  as a PARTIAL snapshot.
- **Salvage recovers inline files (<= 3993 bytes) ONLY.**  Extent-backed
  files (recordings, anything larger) read as `corrupted` and are NOT
  recoverable on the device.  Data extents carry no integrity tag, and "prove
  the unit was not reused" is unsound: the hole hides at least one record
  and a torn tail hides one more data-first write, so a lost unlink of this
  file plus a torn allocation for another file puts ANOTHER file's bytes
  under this file's name with no visible trace — a wrong-patient hazard
  (ISO 14971); an in-place write after the hole leaves newer bytes under the
  prefix's older size.  Owner ruling (fix round 1): refuse, no opt-in.  The
  real fix is per-extent authenticated encryption with the tag bound to
  volume id, inode, generation and offset (a format change, open).
  Unverified recovery belongs in a host forensic tool on an imaged card,
  possible only on `provisioned-hmac` builds (open).  Metadata (`ls` sizes)
  is shown as the prefix says.
- **Audited.**  Each verb writes one row (also refusals, `Denied`):
  DataRead `fs/salvage_scan_of_unmounted_volume`,
  `fs/salvage_list_dir_of_unmounted_volume`,
  `fs/salvage_read_file_of_unmounted_volume`; ConfigChange
  `fs/salvage_mount_read_only_committed_prefix`, `fs/salvage_unmounted`;
  DataWrite `fs/salvage_copy_into_ram_store` (one per copy); a malformed
  line or `mount` without CONFIRM writes its row as Failure; `data_hash` =
  stage << 24 | a << 12 | b (status: prefix records, valid records after
  the hole; mount: files, dirs; ls: entries; cat/copy: bytes; counts capped
  at 0xFFF), the operator's audit principal.  No name and no path CRC ever
  goes into a row.
  While degraded these rows live in the RAM chain, like every other row.

Limits (open):

- Records after the hole are counted, NEVER merged: applying a later record
  over a missing one can resurrect deleted or superseded state, and the
  missing record cannot be reconstructed.  What the operator gets is the
  state as of the last record before the hole.
- Extent-backed files (anything over 3993 bytes, recordings) cannot be
  read in salvage at all (above); per-extent AEAD is the open fix.
- The `migration`-stage salvage (a v5 log) is untested; v5 records are not
  volume-bound, so `valid_after_hole` can count residue of a format that
  reused the generation.
- `fs salvage` has no Make target and is not in `test-qemu-ci` yet.
- The ways out are the local console only: `fs salvage cat`, and `fs
  salvage copy` into the RAM store (scratch paths, `.SALVAGED` names; lost
  at power-off).  USB
  export and sharing stay refused (storage is OFF), SFTP never sees the view.
- No host dump tool.  On default images the FS key is per-boot random, so
  an offline tool cannot decrypt a card image at all; on `provisioned-hmac`
  builds it could (the seed is on the card, item 8), but none exists.
- Host and QEMU evidence only (`tests/efs2_salvage_tests.rs`,
  `tools/qemu_harness/scenarios/efs2_salvage.py`); not board-verified.

## v5 superblock over a v6 volume (2026-11-27, crypto review M-1)

A superblock that says v5 while any log slot decrypts to a v6 record header
that maps to its slot is an old v5 superblock written back over a v6 volume
(or an old kernel's format of one).  The volume id is gone with it, so the
check is structural (magic, version 6, payload end, slot) rather than a MAC;
a genuine v6 record always passes, other data with probability about 2^-40
per slot.  The boot degrades (`v5-superblock-over-v6`) and writes nothing —
neither a "migration" of the empty tree nor v5 records over the v6 ones.

## What the at-rest encryption does not cover

On `provisioned-hmac` images (every Orange Pi 5B image) the root seed is
compiled into the kernel image on the same card, so the card yields both
EFS2 keys: v6 fixes the KEYLESS metadata leak (P-1) only, not a stolen
card.  One build host's seed is shared by every board it flashes.  Release
blocker: `docs/PRODUCTION_READINESS.md` item 8 (seed off the medium).

## What a pre-migration card image still reveals

An image taken before the migration (or before the first confirmed boot)
still holds everything P-1 exposed as of that moment.  This includes names,
headers, extent lists and inline files.  Flash wear levelling and remapped
blocks can keep pre-migration sectors the kernel cannot reach.  The 8 v5
keystream bytes over the superblock constants stay, but they only ever
covered those constants.

## Open items

- No code backstop for the rollout rule.  The BCB does record per-slot
  manifest versions, so a baked "first safe peer manifest version" (defer
  while the other slot is below it) is possible, but a directly flashed
  slot carries the initial version and would defer on every such board;
  release engineering would have to own the value.  Not implemented
  (2026-11-27).
- `reconcile()` has the same booted != active blind spot as the old gate
  (it returns Normal/Adopted); an OTA follow-up.
- A device confirmed and never rebooted stays v5 indefinitely (one audit
  row, `fs`/`svc status`; no periodic note).

- Data-extent in-place rewrites reuse keystream (no per-sector tag).  This
  is planned AEAD work.  v5 extent lists exposed by P-1 help an attacker
  find those extents.
- The log-wrap checkpoint has a partial-checkpoint window: a cut after k
  records mounts a partial tree, which is reported.
- There is no flush barrier (see "Durability assumption").
- Truncation of the newest records and whole-image rollback by a card
  writer are not detected (no monotonic anchor).
- Salvage of a log with a hole (rule 3) reads the committed prefix only
  (`fs salvage`, 2026-11-27): records past the hole are not merged,
  extent-backed files are not readable in salvage, and there is no host
  dump tool (only possible on `provisioned-hmac` builds; per-boot-key cards
  cannot be decrypted offline).  Still a release blocker for board fleets
  (`docs/PRODUCTION_READINESS.md` item 9); not board-verified.

## Scanner and correction (`fs check`, `fs repair`, 2026-12-18)

Rules in `src/kernel/efs2_check.rs` (pure), device reads and the repair in
`src/kernel/fs.rs`. Host tests in `tests/efs2_salvage_tests.rs`, QEMU test
`make test-fs-check`. Not run on a board.

`fs check` reads only and prints counts and inode ids, never a name.

| Part | What is read | A finding means |
| --- | --- | --- |
| superblock | read back and authenticated, same generation and volume as mounted | the next mount fails at the superblock |
| log | every committed record of the mounted generation, authenticated at its slot | the next mount fails at `log-replay` (rule 3) |
| tree | the live tables against themselves: names, link counts, reachability, extents, free list | a kernel fault changed the tables |
| data (`fs check data`, slow) | every extent of every file, once | a sector the medium refuses to read |

The data pass checks readability only. Extent data carries no integrity
tag, so wrong bytes that read without an error are not detected.

On a boot where the volume did not mount, `fs check` looks at the untouched
volume again: it says whether the superblock reads now (a read failure at
boot that has gone away means "restart, do not format") and, when it
verifies, how long the committed log prefix is.

`fs repair CONFIRM` runs on a mounted volume, from the local console, never
for agent origin. It:

1. drops directory entries that name nothing;
2. gives in-use inodes that no entry names a name under `/lost+found`
   (`inode.<id>`);
3. sets link counts to the number of names;
4. moves detached directories under `/lost+found` (the mount's own step);
5. recomputes the free list;
6. writes the whole log again from the live state as a new generation (the
   log-wrap checkpoint, started early at the next multiple of the log size,
   so the replay rule holds) and reads it back.

Step 6 rewrites the superblock and every metadata record, so a record the
medium no longer returns is replaced while the truth is still in RAM. A
power cut inside the rewrite is the same exposure as inside any log wrap.

It refuses, and writes nothing, when:

- the volume did not mount (owner decision 2: an unmounted volume is never
  written; `fs salvage` reads it);
- two files claim the same sectors, an extent lies outside the data area, a
  size exceeds its content, a directory has two names or the root is
  missing (no rule can decide these);
- the volume is still format v5 or mid-migration.

Unreadable file data is reported and never corrected: there is no second
copy.
