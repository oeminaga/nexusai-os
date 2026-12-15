# On-device OMOP Vocabulary (`omop::vocab`) — Design

**Date:** 2026-06-19
**Status:** Approved (brainstorming) — pending implementation plan
**Module owner:** `src/kernel/omop.rs` (new submodule `omop::vocab`)

## Problem

`src/kernel/omop.rs` implements OMOP CDM v5.4 table structs, FHIR→OMOP mappers,
and small **hardcoded** vocabulary subsets (LOINC, ICD-10-CM, SNOMED, RxNorm,
CPT, units). Codes outside those subsets resolve to `concept_id 0` (unmapped),
preserving the raw `code|system` in `*_source_value` for downstream Athena
resolution.

The standardized OMOP vocabulary tables (`concept`, `concept_relationship`,
`concept_ancestor`) were deliberately scoped out because the full Athena
download is ~5 GiB — too large to **bundle into the kernel image**. That
constraint is about the image, not the device: the Orange Pi 5B has NVMe/eMMC
and the OS already loads multi-GB LLM weights from a raw block-device region.

This design adds real on-device vocabulary support — code→concept_id
resolution, concept-name display, hierarchy/ancestor queries, and concept
validation — without bloating the kernel image and without a network
dependency.

## Goals

All four capabilities, on-device and offline:

1. **Resolve** source codes (SNOMED/ICD-10-CM/LOINC/RxNorm/CPT) → standard
   `concept_id`, so exported OMOP rows arrive pre-mapped instead of
   `concept_id 0`.
2. **Name / display** — look up `concept_name`, `domain_id`, `concept_class_id`,
   `standard_concept` for a `concept_id`.
3. **Hierarchy** — `concept_ancestor` queries: `is_ancestor(a, d)` and
   descendant expansion (cohort logic).
4. **Validation** — confirm a `concept_id` / code is a real, standard,
   non-deprecated OMOP concept.

## Non-goals

- Bundling the vocabulary into the kernel image (it lives on the block device).
- A network/remote vocabulary service (offline operation is required).
- Vocabulary editing on-device (read-only; rebuilt on the host).
- `concept_synonym` / fuzzy name search (YAGNI for v1).

## Architecture

```
Athena CSVs ──(host: tools/omop_vocab_build/)──> vocab.nxvocab + manifest
                                                       │
  device:  raw region on NVMe/eMMC  (disk-blob:<lba>, LLM-pack staging pattern)
                  │ block reads (blk_nvme/blk_emmc/blk_virtio::read_blocks)
                  │ on-disk binary search + small LRU block cache
  kernel:  omop::vocab::resolve(vocab, code)   -> Option<i64>
           omop::vocab::name(concept_id)       -> Option<&str>
           omop::vocab::is_standard/is_valid(concept_id) -> bool
           omop::vocab::is_ancestor(a, d)      -> bool
           omop::vocab::descendants_of(cid, &mut buf) -> usize
```

The blob is read on demand. The index is searched **on-disk** via block reads
(O(log n) ≈ 20-25 reads per query), bounding RAM regardless of vocabulary size
— no full RAM load. A small LRU block cache absorbs repeated lookups.

When no blob is present, the existing hardcoded subsets remain the fallback —
current behavior is preserved (graceful degradation), and the FHIR→OMOP mappers
gain a **resolve-via-vocab-first → bundled-subset → `concept_id 0`** path.

## On-disk format (`.nxvocab`)

LBA-aligned sections, 64-bit offsets. Mirrors the existing `llm_pack_header`
discipline (magic + fixed header + section table + interned string heap).

```
[Header]   magic "NXVOCAB1", format_ver u32, vocab_release string
           (e.g. "v5.0 31-AUG-2024"), build_sha256 [32]u8,
           section table {offset u64, len u64} × N, row counts
[CONCEPT]  fixed-size records:
             concept_id        i64
             domain_id         u16  (interned enum → string heap)
             vocabulary_id     u16  (interned enum)
             concept_class_id  u16  (interned enum)
             standard_concept  u8   ('S' / 'C' / unset)
             valid_flags       u8   (valid / deprecated)
             name_off          u32  → string heap
             code_off          u32  → string heap
[IDX concept_id]    sorted (concept_id → row#)            ← name / validate / domain
[IDX code+vocab]    sorted ((vocab_id, code_hash) → row#) ← source → concept
[REL "Maps to"]     sorted (concept_id_1 → concept_id_2)  ← non-standard → standard
[ANCESTOR]          sorted (ancestor_id, descendant_id) + min/max separation levels
[STRING HEAP]       concatenated UTF-8 names + codes
```

Code lookup uses `(vocabulary_id, code_hash)` with the row pointing at the
CONCEPT record; the record's `code_off` holds the verbatim code for
hash-collision verification.

## Resolution algorithm (`resolve`)

Standard OMOP source→standard mapping:

1. `(vocabulary_id, concept_code)` → `concept_id` via the code+vocab index.
2. If `standard_concept == 'S'`, return it.
3. Else follow the `"Maps to"` relationship → standard `concept_id`.
4. On any miss, return `None` (caller falls back to bundled subset, else
   `concept_id 0` with source preserved).

## Host build tool — `tools/omop_vocab_build/`

Python, **vocabulary-agnostic**: ingests whatever Athena CSVs are provided,
filters to standard concepts + the vocabularies present, builds the sorted
indexes + string heap, and writes `vocab.nxvocab` plus a sidecar manifest
(release string, SHA-256, row counts, vocabulary list). Coverage is the
operator's choice at download time — no hardcoded vocabulary set.

A `make stage-omop-vocab` target writes the blob to the device region, mirroring
the `stage-rknpu-blobs` / LLM-pack staging targets.

## Kernel query API (`omop::vocab`)

- `resolve(vocab_id: &str, code: &str) -> Option<i64>`
- `name(concept_id: i64) -> Option<&str>` + `domain` / `class` / `standard`
  accessors
- `is_standard(concept_id) -> bool`, `is_valid(concept_id) -> bool`
- `is_ancestor(ancestor: i64, descendant: i64) -> bool`
- `descendants_of(concept_id: i64, out: &mut [i64]) -> usize`

The FHIR→OMOP mappers (`fhir_observation_to_measurement`,
`fhir_condition_to_condition_occurrence`, `fhir_medication_to_drug_exposure`,
`fhir_patient_to_person`) call `resolve` first, then the bundled subset, then 0.

## Python `_omop` + CLI surface

New FFI entries following the existing `_omop` registration pattern
(`python.rs` `#[no_mangle]` wrappers + `nexusai_mp.c` module table):

- `_omop.vocab_resolve(vocab, code) -> int`
- `_omop.vocab_name(concept_id) -> str`
- `_omop.vocab_is_ancestor(a, d) -> bool`
- `_omop.vocab_descendants(concept_id) -> list[int]`
- `_omop.vocab_status() -> str`

CLI: extend the existing `omop` verb —
- `omop vocab status` → release, row counts, SHA, present/absent
- `omop vocab resolve <vocab> <code>` → resolved concept_id + name

## FDA / HIPAA provenance

Vocabulary release string + build SHA-256 live in the header, are surfaced via
`omop vocab status`, and are logged to `AUDIT_LOG` at mount (resource
`"omop_vocab"`) for reproducible cohort definitions under 21 CFR Part 11.

Codes and concept_ids are **not PHI**, so this path takes **no** `validate_hipaa`
gate — consistent with the project's local-inference rule (HIPAA gates are for
remote/off-device flows only).

## Testing

Host tests (`#[path]`-mounted, like the rest of `omop`):

- Build a tiny synthetic `.nxvocab` in-test; assert `resolve` / `name` /
  `is_valid` / `is_ancestor` round-trips against known concept_ids.
- Non-standard → standard `"Maps to"` resolution.
- Missing-blob fallback returns the bundled-subset result, then `0`.
- Hash-collision verification path (two codes hashing equal resolve correctly).
- Header parse / version / truncation rejection (mirror `llm_pack_header` tests).

## Phasing

- **Phase 1** — blob format + host tool + `resolve` / `name` / `is_valid`
  (+ "Maps to"). Gets pre-mapped FHIR→OMOP exports working.
- **Phase 2** — `concept_ancestor` (largest table) + `is_ancestor` /
  `descendants_of` for cohort/hierarchy logic.

Each phase ships independently; Phase 1 delivers the bulk of ETL value before
the heavy ancestor data is taken on.

## Open questions / risks

- **Block device selection** — Phase 1 reuses the LLM `disk-blob:<lba>`
  convention; confirm the storage abstraction picks NVMe/eMMC on real hardware
  vs. `blk_virtio` under QEMU.
- **`concept_ancestor` size** — full SNOMED ancestor is the dominant cost;
  on-disk binary search keeps RAM flat but blob size on the device region must
  be budgeted at staging time.
- **Hardware-unverified until boot-tested on Orange Pi 5B** (consistent with the
  rest of the storage/LLM-blob paths).
