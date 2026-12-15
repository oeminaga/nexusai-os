# OTA updates

## Model

A/B slots with signed artifacts, a rollback guard, and replay protection.
The rollback guard is backed by a monotonic counter abstraction
(`kernel::arch::monotonic`) with TPM / secure-element / eFuse / simulated
backends — an older, legitimately-signed image must not be able to replace
a newer one, and OTA state cannot be replayed.

## Console commands

- `ota status` — slot state, versions, update progress.
- `ota fetch <ipv4> <port> <artifact-path> <image-path>` — pull a signed
  artifact from a host server and stage it into the inactive slot.

## Operational notes

- Updates land in the INACTIVE slot; the boot flow swaps slots only after
  the artifact verifies.
- A failed or rejected boot leaves the previous slot bootable — the guard
  plus A/B layout is the recovery story, do not bypass it.
- OTA state is replay-protected: re-feeding an old state blob is rejected.

## Threat-model context

OTA rollback and OTA state replay are explicitly in scope in the threat
model (SECURITY.md); the signature check + monotonic counter + A/B layout
are the corresponding controls. Artifacts are signed Ed25519 + ML-DSA-65
(hybrid); a classical-only artifact is refused by default.
