# Storage and filesystem

## EFS2 basics

The OS uses EFS2: one whole-device volume — log-structured, HMAC-tagged
metadata, 64 KiB extents, inline small files, unlimited file size. There is
no second volume; recordings (/rec/) are just files in EFS2.

## Everyday commands

- `storage status` — storage/filesystem summary.
- `ls` / `cat` / `write` / `append` / `cp` / `mv` / `rm` / `mkdir` — file ops.
- `rec` family — recordings wrapper over EFS2.

## Destructive operations

- `format fs CONFIRM` — wipes the volume on-device: superblock and the whole
  metadata log (names, inline files); data extents stay encrypted on the
  card until overwritten. There is no undo. LOCAL console only (refused over
  SSH and from an agent).
- Storage OFF (a volume that did not mount, a failed card): nothing is
  formatted; files live in RAM until power-off. Recordings, exports, USB
  sharing, saves under /rec, /var, /videos and DICOM C-STORE are refused;
  medical settings apply until power-off only (NOT SAVED); the screen shows
  `STORAGE OFF - NOT SAVED` and monitors `ALARM LIMITS: DEFAULTS`. `format fs CONFIRM` starts a fresh volume
  (then reboot is REQUIRED); or power off and image the card for recovery.

## Encryption at rest

Filesystem encryption is on by default with a PER-BOOT RANDOM KEY: nothing
written to the FS survives a reboot on a default image. Persistent storage
requires an image built with the provisioned-hmac persistence strategy
(manufacturing-time root secret). Consequences:

- `/etc/agentic/llm-remote.conf` (remote LLM config) evaporates at reboot
  on default images — re-enter `llm remote key ...` after boot.
- The RAG index `/etc/agentic/rag-index.bin` likewise; the built-in handbook
  simply re-indexes itself at boot (fast, automatic).

## Model packs

LLM packs live OUTSIDE the filesystem as raw blobs at fixed LBAs (e.g. the
primary at disk-blob:262144); they survive reboots regardless of FS
encryption. `llm verify` CRC32-checks the pack through the engine's read
path.

## OTA

A/B slots with signed artifacts, rollback guard, and replay protection.
See `help` for the `ota` verbs.
