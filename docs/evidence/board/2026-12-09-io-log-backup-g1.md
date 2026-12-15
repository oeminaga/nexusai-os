# Board gate G1 — interaction log backup region (Orange Pi 5B)

Date written: 2026-12-09. Status: **BOARD-PENDING** — nothing below has been
run on a board. The ring logic is host-tested and the whole path runs in
QEMU on a virtio disk (`make test-interaction-backup`); the SD-card path
(`blk_dwmmc`, the KV raw region's tail) has never run.

## What is under test

Feature `io-log-backup` (default-off, in no board bundle): a second copy of
every interaction-log row in a raw 8 MiB ring, the LAST 8 MiB of the KV raw
region (LBA `FS_SD_BASE_LBA - 16384` .. `FS_SD_BASE_LBA`). Layout in
`src/kernel/interaction_backup.rs`, device I/O in
`src/kernel/interaction_svc.rs` (`mod backup`).

This is a raw writer to the boot card. It writes only when
`llm_engine::kv_raw_region_base_checked()` accepts the KV region (reserved
by the image build, no model pack inside, card capacity known).

## Risks to rule out

| Risk | How the gate checks it |
|---|---|
| The ring overwrites a KV snapshot | Steps 3 and 7: all six `agent synth` arms still restore after rows were written |
| The ring overwrites the filesystem or a model pack | Step 6: `llm verify` and `audit verify` after a full session |
| Boot is slowed by the 8 MiB scan | Step 2: boot time with and without the feature |
| Typing lags because every flush adds a card write | Step 5 |
| A seed exported from this card carries its log rows | Step 8 |

## Steps

Build the 5B image with `io-log-backup` added to `LLM_BOARD_FEATURE`. Use a
card whose KV region is warmed (`agent synth warm` for each arm) so there is
something to damage.

1. Boot. `log io stats` must print `backup=ok`. On a card flashed from an
   image without the KV reservation it must print `backup=not-reserved` and
   the boot log must say why the KV region is disabled.
2. Note the time from reset to the console prompt, feature on and off.
   Record both.
3. Reboot. The boot line must still report the adopted KV prefixes
   (`adopted N prefixes`), same N as before the feature.
4. Run ten commands, then `log io verify`: `backup region lines=N chain OK`.
5. Type at the console for a minute while a model answers. Any stall of the
   echo is a finding.
6. `llm verify`, `audit verify`, `fs acl list` (any file read): all as before.
7. `agent synth warm gate-gui` (the slot next to the ring), reboot, confirm
   the prefix is adopted and `log io verify` is still OK.
8. On the Mac: `make export-kv-region EXPORT_DEV=/dev/rdiskN`, then check
   the last 8 MiB of `.state/kv-region.bin` are zero.
9. Default per-boot filesystem key (no provisioned seed): reboot and confirm
   `interaction log: N row(s) restored from the backup region` and that
   `log io` shows the previous boot's rows.
10. Pull the power while the model is answering, three times. After each
    boot `log io verify` may report one missing-row fault in the backup
    region (a torn sector); it must not report more, and the file must be OK.

## Result

Not run.
