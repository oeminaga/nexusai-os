# USB read-only drive (emulated exFAT) — design

Date: 2026-11-21. Status: design, awaiting approval. Target: Orange Pi 5B
(RK3588S), on the USB-C data port (OTG0) already used by the MTP export.
Project 1 of 3; see "Related projects".

## Intent

A person plugs the board into a PC or Mac with a USB-C cable and the board
appears as an ordinary USB stick. They open it in Explorer or Finder and copy
recordings off, with no app and no driver on any OS. Today Windows and Linux
see an MTP device and a Mac needs our own app (`desktop/macos-recordings/`),
because macOS has no MTP support. The stick removes that difference.

The stick must keep every safeguard the MTP export has (sign-in on the
device, only released files by default, encryption, per-file audit, session
end on unplug or idle) and must never let the PC change the board.

## Decisions taken with the operator (2026-11-21)

- The board appears as a USB mass-storage device (a "USB stick"). No custom
  driver on the PC or Mac.
- **Nothing is allocated on the card.** No exFAT partition, no image file, no
  reserved region: the exFAT volume is emulated on the fly from the files in
  EFS2. The card keeps only EFS2, the packs and the existing raw regions.
- The drive is **read-only**. The PC cannot write, delete, rename or format.
- What the drive shows is an **admin setting, safe by default**:
  - `released` (default): only the files released with `rec export`, as
    today's MTP export shows them — encrypted AE-2 zips in encrypted mode,
    plain files in the existing audited plain mode.
  - `home`: a fixed allowlist of data folders, unencrypted: `/rec`,
    `/export`, `/videos`, `/var/medical`, `/sandbox` (those that exist).
    Never `/etc`, keys or logs. Gate (operator, 2026-11-21): only an Admin
    can set it, with step-up MFA as for `usb export mode plain`; it is
    refused unless the site is in plain mode (the plain-mode attestation
    covers it); and only an Admin can sign in to a `home` session — a
    Clinician signing in always gets `released`.
- Recordings over 4 GB: `rec export` accepts them when the site is in
  plain mode; in encrypted mode they are refused with a clear message (the
  AE-2 format stops at ~4 GiB).
- `home` audit rows identify a file by path and size (no content hash).
- The stick **replaces MTP as the way recordings leave.** MTP stays only as
  the upload inbox of project 2.
- Projects 2 (app upload) and 3 (USB network) come later, in that order.

## Goals

- Enumerates as a USB mass-storage device (Bulk-Only Transport, SCSI
  transparent command set) on Windows 10+, macOS 13+ and Linux; mounted
  read-only by all three with no install.
- One volume, exFAT, synthesized in RAM: the boot region, the allocation
  bitmap, the up-case table and the directories are generated; file data
  sectors are served from EFS2 (or from the AE-2 stream) when the PC reads
  them. Nothing in exFAT form is ever written to the card.
- Write-protected at the SCSI level (MODE SENSE WP bit). Every WRITE, FORMAT
  UNIT or vendor write is refused with DATA PROTECT sense.
- The free space shown is EFS2's real free space (`fs::capacity_summary`).
  The volume's total size is the files plus that free space (capped at the
  EFS2 volume size), so it reads slightly below the card size. Padding the
  volume to the full card size with allocated-but-unowned clusters makes
  macOS `fsck_exfat` report a damaged bitmap (Task 1, 2026-11-21).
- Per-file audit: the board knows which file each data sector belongs to,
  so the first read of a file's data in a session writes one `USB_EXPORT`
  audit row (who, file, session), before any of that file's bytes are sent.
  This is the property that ruled mass storage out in the 2026-11-15 design
  ("a block device hides which file is read"). An emulated volume keeps it.
- Same session rules as MTP: no medium until a Clinician or Admin signs in on
  the device; the session ends on unplug, 10 min idle, 60 min total,
  `usb share stop` or removal of the user; the medium disappears when it
  ends.
- Board-side verification without a PC: the generated volume can be dumped
  to a file and checked by the host's own exFAT tools.

## Non-goals

- Writing from the PC. The drive stays read-only (app install is project 2,
  over MTP).
- FAT32. Its 4 GB file limit would hide long recordings.
- SuperSpeed. USB 2.0 High-Speed first, the same as MTP.
- A writable or cached exFAT image on the card (ruled out by the operator).
- Boards other than the 5B in the first version.

## Anti-goals (failure even if it "works")

- Any byte of a file reaching the PC before the sign-in and that file's
  audit row.
- Any PC action that changes EFS2 (the volume must be strictly read-only end
  to end, not just flagged).
- The board's secrets reaching the drive in `home` mode: the user store, key
  material, the FS ACL, seeds and anything kernel-only.
- A volume Windows or macOS considers damaged and offers to repair or format.
- Shipping it on by default (same as MTP: compiled in only with its feature,
  disabled at runtime until an Admin enables sharing).

## Constraints and current state

- The device-mode stack exists but is **unverified on silicon**: FUSB302 role
  switch (`typec_fusb302.rs`, `usb_role.rs`), DWC3 device mode
  (`usb_dwc3_gadget.rs`, built only with `NEXUSAI_USB_GADGET=1`), descriptors
  (`usb_gadget_desc.rs`), bulk plumbing (`mtp_bulk.rs`,
  `usb_mtp_transport.rs`). Board gates G1-G3 in `docs/evidence/board/` are all
  pending. The stick reuses this stack, so G1 and G2 have to pass for it too.
  They can run on the board while this is built.
- `usb_export.rs` already owns everything above the transport: users and
  sign-in, the export manifest (`rec export` copies `/rec/<name>` to
  `/export` and records its sha256), encrypted vs plain mode, the session
  and its timeouts, per-object audit, and the streamed AE-2 encryption
  (`zip_aes.rs`: per-session passphrase shown only on the device, per-file
  random salt, AES-256-CTR, HMAC-SHA1 tag in the trailer). The stick is a
  second front end to the same service, not a new service.
- AE-2 zips without ZIP64 cap a file at ~4 GiB (`zip_aes::MAX_PLAIN`).
  Today `usb_export::export()` refuses any file `zip_aes::layout` rejects
  (over `MAX_PLAIN`, a name over 255 bytes, a non-ASCII name) in BOTH modes,
  so the plain-mode change above is a change to `export()`: the layout check
  applies only when the site is in encrypted mode, and switching a site to
  encrypted mode hides (does not serve) released files the format cannot
  hold.
- EFS2 `mtime_secs` is the filesystem's own clock (`fs_clock`), not Unix
  time, and a manifest's `exported_unix` is 0 when the board had no wall
  clock at export. Dates shown on the drive must be mapped (below).
- The AE-2 tag is an HMAC over the whole ciphertext, with keys that are new
  every session. Zip readers (Finder's Quick Look, Explorer, 7-Zip) read the
  END of a zip first, so the tag must be ready before the volume appears.
- QEMU cannot act as a USB device. The SCSI layer and the volume generator
  must be testable without the gadget (host tests plus an in-kernel loopback,
  like `make test-usb-mtp`).
- PC and Mac operating systems read a new drive on their own (Spotlight,
  thumbnail and metadata indexers, antivirus). Those reads are real data
  leaving the device and are audited as such; the audit row says "read by
  host", not "opened by the user".
- Kernel conventions: `no_std`, pure logic in host-testable leaf modules,
  feature-gated, audited configuration changes.

## Approaches

1. **Emulated read-only exFAT over USB mass storage (chosen).** The board
   generates exFAT metadata in RAM and maps data sectors to the real files.
   Driverless everywhere, no space on the card, per-file audit kept because
   the board owns the layout. Costs: an exFAT generator and a SCSI target;
   the AE-2 tags must be computed before the volume appears; host caching
   means a second read of the same file may never reach the board (audit is
   once per file per session, as on MTP).
2. **exFAT region carved on the card.** Simple serving, but it takes card
   space, holds unencrypted copies, and the board and PC could both write
   it. Ruled out by the operator.
3. **Emulated FAT32.** Simpler format, but a 4 GB file limit. Not chosen.
4. **Keep MTP plus our Mac app.** Exists, but a Mac needs our app, which is
   the reason for this work. Not chosen; MTP stays for project 2.

## Design

### Components

| Part | Kind | Role |
| --- | --- | --- |
| `kernel/exfat_view.rs` | pure leaf | Builds an exFAT volume description from a list of (path, size, mtime) entries and a volume size: boot region with checksum, allocation bitmap, up-case table, directory entry sets (with name hashes and checksums), and a sector → source map. No I/O. |
| `kernel/msc_scsi.rs` | pure leaf | Bulk-Only Transport (CBW/CSW) and the SCSI target: INQUIRY, TEST UNIT READY, REQUEST SENSE, READ CAPACITY (10/16), READ (10/16), MODE SENSE (6/10) with WP set, PREVENT ALLOW MEDIUM REMOVAL, START STOP UNIT, READ FORMAT CAPACITIES, SYNCHRONIZE CACHE; any write-class command → DATA PROTECT. Medium-present / not-ready / medium-changed sense states. |
| `kernel/usb_export.rs` (extended) | service | Builds the entry list for the current scope at sign-in, prepares AE-2 tags, serves sector reads through the existing read path, writes the per-file audit row on the first data read. |
| `usb_gadget_desc.rs` (extended) | pure leaf | Mass-storage interface (class 08, subclass 06, protocol 50) replaces the MTP interface in the default configuration. |
| `usb_msc_transport.rs` | glue | Bulk endpoints ↔ `msc_scsi` ↔ `usb_export`, in the shape of `usb_mtp_transport.rs`. |
| console + NXUI | UI | `usb export scope released|home --by <admin> ...`; status shows scope; sign-in window unchanged; a "preparing" state while tags are computed. |

### Volume layout (`exfat_view`)

- Volume size = EFS2 volume size, rounded down to whole clusters. Cluster size
  chosen from the volume size the way Windows formats exFAT (for example
  128 KiB above 32 GiB) so the bitmap stays small (~128 KiB for 128 GB).
- Every file occupies one contiguous run of clusters and is marked
  `NoFatChain`, so the FAT region is all zeros and never needs real
  entries. Directories are contiguous runs as well.
- One free cluster is left between consecutive files, so host readahead
  past the end of one file reads zeros instead of the next file's data.
  Only a READ that touches a file's own clusters counts as a read of that
  file.
- The allocation bitmap marks exactly the files', directories' and
  metadata clusters; the volume is sized (above) so the unmarked clusters
  equal EFS2's real free space. The bitmap, up-case table and root
  directory are FAT-chained (exFAT gives them no NoFatChain flag); files
  and sub-directories are NoFatChain.
- Volume label `NEXUSAI`; volume serial number new every session.
- Timestamps: `released` uses the manifest's export time; `home` maps the
  EFS2 mtime to wall time when the board's clock is set. When neither is
  known (no clock at export, or no clock now), the session start time is
  shown, or the exFAT epoch (1980-01-01) if the clock is unset.
- Generated sectors (boot region, bitmap, up-case, directories) are produced
  on demand from the description, not stored as a full image.

### What appears

- `released` scope: the export manifest's files at the volume root, named as
  MTP names them today (`<name>.zip` in encrypted mode, `<name>` in plain
  mode). The `/export` copies are immutable, so the volume never goes stale.
- `home` scope: only the allowlisted folders (`/rec`, `/export`, `/videos`,
  `/var/medical`, `/sandbox`), recursively, each also subject to
  `fs_acl::read_allowed`. The allowlist is a constant, not derived from the
  ACL: the default ACL makes nearly everything readable, including
  `/etc/shadow`, `/etc/passwd`, certificates and `/var/log`. Served plain.
  A snapshot of names and sizes is
  taken at sign-in; content is read live, so a file changed during the
  session can show mixed content, and a file that grew shows only its
  snapshot length.
- Changing the scope during a session is refused (`Busy`), exactly as
  `usb export mode` is today: a switch would change what an open session
  may read without a new sign-in.
- `rec export` / `rec unexport` during a session, and `usb share refresh`,
  drop the medium (NOT READY, medium not present), rebuild the description
  and present it again with a new volume serial. The volume never changes
  under a mounted drive (a host that sees metadata change under a mount may
  call the drive damaged).

### Encryption (released scope, encrypted mode)

- Same AE-2 entries, passphrase and salt rules as the MTP export. The file
  size is known up front (`zip_aes::layout`).
- The HMAC tag of every file is computed at sign-in, before the medium is
  reported present (the PC sees NOT READY, "becoming ready", meanwhile). The
  board's screen shows progress. A re-presentation after a mid-session
  `rec export` computes the new file's tag the same way.
- The idle (10 min) and total (60 min) timers start when the medium becomes
  ready, not at sign-in. Preparation itself is capped at 30 minutes; past
  that the session ends with a clear reason (`prepare-timeout`) and the
  operator is told to release fewer files. Reads of the ciphertext are random-access
  (AES-CTR); the trailer comes from the precomputed tag.

### Audit and session

- The first READ that touches a file's data writes that file's `USB_EXPORT`
  `object_read` row first, then data is sent. `released` rows cite the
  manifest sha256 as today; `home` rows cite path and size (the path in the
  64-byte-capped field, a hash of the full path when longer) and no content
  hash (operator, 2026-11-21). Metadata reads (directories,
  bitmap) are not per-file rows; the session start and end rows cover them.
- Session end (unplug, idle, total, stop, user removed) drops the medium
  (NOT READY, medium not present) and the keys, as today.
- Idle = no SCSI READ for 10 minutes (TEST UNIT READY polling by the OS does
  not count as activity).

### Testing

- Host tests: `exfat_view` layout rules and checksums; `msc_scsi` command
  table, sense states and the write refusal.
- Host round trip: a host tool assembles a full image from `exfat_view`'s
  output and the real file bytes, then checks it with the OS's own tools
  (`fsck_exfat -n` and a read-only `hdiutil attach` on macOS;
  `fsck.exfat -n` on Linux) and compares every file.
- QEMU: an in-kernel loopback (`usb share selftest`-style) runs SCSI reads
  through `msc_scsi` and `usb_export` and checks audit rows, the write
  refusal and the not-ready → ready sequence.
- Board gate G4 (new file in `docs/evidence/board/`): Windows 11, macOS 13+,
  Linux; copy a file and compare the sha256 with `rec exported`; try to write
  (refused); unplug mid-copy; `home` scope shows only the allowlisted
  folders (no `/etc`, no `/var/log`); a Clinician sign-in under `home` gets
  `released`; `audit verify`.

## Calls made while writing (builder check, 2026-11-21)

These were settled in the design, not by the operator; flag any you disagree
with: scope change refused mid-session; re-present (new serial) rather than
UNIT ATTENTION under a mount; timers start at medium-ready and preparation
is capped at 30 min; one free cluster between files against readahead; free
space = EFS2's real free space; the date fallbacks above.

## Left to the builder

- Exact cluster-size table, directory order, and how much of the generated
  metadata to cache.
- How `usb_msc_transport` shares code with `usb_mtp_transport`.
- The host round-trip tool's shape (Python under `tools/` is the default).
- How the MTP interface is kept selectable as a fallback until G4 passes (a
  `usb share transport msc|mtp` setting, default `msc`, is the suggested
  shape).

## Related projects

- Project 2, app upload over MTP: production drops a signed app into an MTP
  inbox; the board checks the signature and installs it. This reverses the
  2026-11-15 anti-goal "no write path from the PC into the device" for signed
  apps only, and needs its own design.
- Project 3, USB network link (CDC-NCM): the PC gets a network connection to
  the board over the cable. Needs a DHCP server and a second network
  interface in `net.rs`, which supports one interface today.
