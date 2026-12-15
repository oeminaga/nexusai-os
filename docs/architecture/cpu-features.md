# CPU Feature Detection and Hardware Acceleration

## Overview

NexusAI OS probes ARM64 CPU identification registers at boot to discover
hardware capabilities, then transparently selects hardware-accelerated
code paths for cryptographic operations, memory operations, and
side-channel mitigations.  All accelerated paths include a software
fallback so the kernel boots correctly on any ARMv8.0+ implementation.

**Source:** `src/kernel/cpufeatures.rs`

## Boot Sequence Integration

`cpufeatures::init()` runs once on the primary core during early boot,
immediately after FP/SIMD is enabled and before interrupts are unmasked:

```
enable_fp_simd()       ← ensure NEON/FP available
cpufeatures::init()    ← probe ID registers, store feature flags
disable_interrupts()   ← continue boot sequence
...
cpufeatures::print_summary()  ← log detected features to UART
```

The BSS zeroing path (`zero_bss` in `src/arch/aarch64.rs`) uses the
STP-based fast zero before `init()` is called, since DC ZVA availability
is not yet known at that point.

## Feature Detection

Six system registers are read to populate an `AtomicU32` bitfield:

| Register              | Features Extracted                                                  |
|-----------------------|---------------------------------------------------------------------|
| `ID_AA64ISAR0_EL1`   | AES, PMULL, SHA1, SHA256, SHA512, CRC32, LSE (atomics), SHA3, DotProd, FlagM, RNG |
| `ID_AA64ISAR1_EL1`   | SB (Speculation Barrier)                                            |
| `ID_AA64PFR0_EL1`    | FP16, SVE, DIT                                                     |
| `ID_AA64PFR1_EL1`    | SSBS, BTI                                                          |
| `ID_AA64MMFR2_EL1`   | I8MM (Int8 matrix multiply)                                        |
| `DCZID_EL0`          | DC ZVA block size (log₂ words)                                     |

### Detected Features (18 flags)

| Flag       | ARM Feature   | Description                                      |
|------------|---------------|--------------------------------------------------|
| `CRC32`    | FEAT_CRC32    | Hardware CRC32/CRC32C instructions               |
| `SHA1`     | FEAT_SHA1     | SHA-1 NEON acceleration                          |
| `SHA256`   | FEAT_SHA256   | SHA-256 NEON acceleration (SHA256H, SHA256SU0…)  |
| `SHA3`     | FEAT_SHA3     | SHA-3 NEON acceleration                          |
| `SHA512`   | FEAT_SHA512   | SHA-512 NEON acceleration                        |
| `AES`      | FEAT_AES      | AES single-round NEON instructions               |
| `PMULL`    | FEAT_PMULL    | Polynomial multiply long (GCM acceleration)      |
| `LSE`      | FEAT_LSE      | Large System Extensions (atomic CAS, SWP, …)     |
| `RNG`      | FEAT_RNG      | Hardware random number (RNDR/RNDRRS)             |
| `DIT`      | FEAT_DIT      | Data Independent Timing mode                     |
| `FP16`     | FEAT_FP16     | Half-precision floating point                    |
| `DotProd`  | FEAT_DotProd  | SDOT/UDOT integer dot product                    |
| `SVE`      | FEAT_SVE      | Scalable Vector Extension                        |
| `I8MM`     | FEAT_I8MM     | Int8 matrix multiply (ML inference acceleration) |
| `FlagM`    | FEAT_FlagM    | Condition flag manipulation                      |
| `SB`       | FEAT_SB       | Speculation Barrier instruction                  |
| `SSBS`     | FEAT_SSBS     | Speculative Store Bypass Safe                    |
| `BTI`      | FEAT_BTI      | Branch Target Identification                     |

## Hardware Acceleration Paths

### SHA-256 (OTA verification, HMAC, integrity checks)

When FEAT_SHA256 is detected, `cpufeatures::sha256()` uses four ARM
NEON SHA-2 instructions to process 64-byte blocks:

- `SHA256H`  — four rounds of hash state update
- `SHA256H2` — complementary state update
- `SHA256SU0` — partial message schedule
- `SHA256SU1` — complete message schedule

This yields roughly 3–5× throughput versus the software fallback on
Cortex-A72 class cores.  Assembly requires `.arch_extension crypto`
because these instructions are not in the ARMv8.0 base.

`cpufeatures::hmac_sha256()` delegates to the same accelerated SHA-256,
so OTA integrity and filesystem HMAC benefit automatically.

**Callers:** `src/kernel/ota.rs` (artifact verification, state HMAC),
`src/kernel/fs.rs` (encrypted block HMAC).

### CRC32C (data integrity)

When FEAT_CRC32 is detected, `cpufeatures::crc32c()` uses:

- `CRC32CX` — 8-byte Castagnoli CRC
- `CRC32CW` — 4-byte
- `CRC32CH` — 2-byte
- `CRC32CB` — 1-byte (trailing)

The software fallback uses a 256-entry lookup table with the standard
CRC32C polynomial (0x82F63B78).

### Fast Memory Zeroing (BSS, page clearing)

Three tiers, selected automatically:

1. **DC ZVA** — when `DCZID_EL0` reports a non-prohibited block size,
   `fast_zero_zva()` writes cache-line-sized blocks of zeros with no
   read-allocate.  Typical block size is 64 bytes on Cortex-A72.
2. **STP loop** — `fast_zero_stp()` stores 128 bytes per iteration
   (8 × STP xzr,xzr), ~16× faster than byte-by-byte.  Used as
   fallback, and also for BSS zeroing before `init()` runs.
3. **Byte loop** — only for unaligned head/tail regions.

`zero_bss()` in `src/arch/aarch64.rs` calls `fast_zero_stp_pub()`
directly since it runs before feature detection.

## Side-Channel Mitigations

### Data Independent Timing (DIT)

`enable_dit()` / `disable_dit()` set PSTATE.DIT via the raw system
register encoding `S3_3_C4_C2_5` (the assembler's `dit` mnemonic
requires `-march=armv8.4-a+`, which conflicts with our ARMv8.0 base
target).

When DIT is active, the CPU guarantees that the timing of certain
data-processing instructions does not depend on operand values.  This
hardens crypto paths against timing side-channels.

**Guarded paths:**
- `src/kernel/fs.rs` — `crypt_block()` enables DIT around ChaCha20
  keystream generation and XOR
- `src/kernel/rng/mod.rs` — enables DIT around hardware
  random number reads

Both enable DIT at entry, perform the sensitive operation, then disable
DIT before returning so non-crypto code is not penalized.

### Speculation Barrier

`speculation_barrier()` issues:
- **SB** (encoding `0xD50330FF`) — if FEAT_SB is detected
- **ISB** — fallback on pre-v8.5 cores

### SSBS / BTI

Detected and reported at boot.  Policy enforcement (e.g., SCTLR_EL1
BTI enable) is deferred until branch protection is wired end-to-end.

## Prefetch Integration

Cache-line prefetches are injected into hot paths to overlap memory
latency with computation:

| Call Site                    | Prefetch Type        | Rationale                      |
|------------------------------|----------------------|--------------------------------|
| `fs.rs` — `read_block()`    | `PLDL1KEEP` × 4     | Prefetch source block before copy |
| `fs.rs` — `crypt_block()`   | `PLDL1KEEP`          | Prefetch next chunk during keystream |
| `net.rs` — `process_frame()`| `PLDL1KEEP`          | Prefetch IP header while parsing Ethernet |

## QEMU Behavior

On QEMU virt with `-cpu cortex-a72` (ARMv8.0):

Detected: CRC32, SHA1, SHA256, AES, PMULL
Not available: LSE, RNG, DIT, SHA3, SHA512, FP16, DotProd, SVE, I8MM, SB, SSBS, BTI

DC ZVA is typically available with a 64-byte block size, so both the
fast-zero and SHA-256 hardware paths are exercised during normal QEMU
boot testing.

## Query API

All feature checks are single atomic loads and are intended to be
inlined at call sites:

```rust
use crate::kernel::cpufeatures;

if cpufeatures::has_sha2() {
    // hardware SHA-256 path
}

let hash = cpufeatures::sha256(data);     // auto-selects HW or SW
let crc  = cpufeatures::crc32c(0, data);  // auto-selects HW or SW
let hmac = cpufeatures::hmac_sha256(&key, data);

cpufeatures::enable_dit();
// ... timing-sensitive work ...
cpufeatures::disable_dit();

cpufeatures::prefetch_read(addr);
cpufeatures::speculation_barrier();
```
