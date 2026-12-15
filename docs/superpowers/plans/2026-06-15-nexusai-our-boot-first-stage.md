# NexusAI "Our-Boot" First-Stage — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the bare-metal skeleton load and start the real NexusAI kernel on the Orange Pi 5B, reaching the kernel CLI over a continuous UART.

**Architecture:** The kernel rides into DRAM as part of one RKNS-v2 OS payload (`skeleton` at `0x0`, zero-pad, `kernel.bin` at its link address `0x480000`). The skeleton runs at EL3, does its existing bring-up, then `ERET`s EL3→EL2 into `0x480000` with `x0=0`. Both stages share UART2 @ `0xFEB5_0000` @ 1.5 Mbaud, so serial is unbroken.

**Tech Stack:** Rust `no_std` (aarch64-unknown-none), AArch64 EL3 assembly, petabyt `makeboot` RKNS-v2 packer, rkbin DDR blob, Python3 (image combiner), GNU make.

**Spec:** `docs/superpowers/specs/2026-06-15-nexusai-our-boot-first-stage-design.md`

**Verification note:** This is a bare-metal boot transition; there is no meaningful host unit test for the EL change or the packed image at runtime. Verification is (a) build-time offset/size/magic assertions and (b) the on-board UART boot (the real acceptance test), exactly how the skeleton has been validated throughout.

---

## File structure

- **Create** `tools/rk3588_make_combined.py` — builds the combined payload (`skeleton.bin` + zero-pad to `0x480000` + `kernel.bin`); asserts the skeleton fits under `0x480000`.
- **Modify** `tools/rk3588_pack_skeleton.sh` — parameterize the OS-payload input and output path (env overrides) so the same packer can pack either the standalone skeleton or the combined image.
- **Modify** `boot/rk3588-skeleton/Cargo.toml` — add a `boot-kernel` cargo feature.
- **Modify** `boot/rk3588-skeleton/src/main.rs` — feature-gated EL3→EL2 jump to `0x480000` replacing the final `loop { wfe }` when `boot-kernel` is on.
- **Modify** `Makefile` — add `image-orangepi-5b` (build kernel + skeleton-with-boot-kernel + combine + pack) and make `flash-skeleton` accept an image override.

---

### Task 1: Build the kernel flat binary for the 5B and confirm its layout

**Files:** none changed — build + inspect only.

- [ ] **Step 1: Build the kernel flat binary for the Orange Pi 5B**

Run:
```bash
cd /path/to/nexusai-os
make kernel-bin BOARD_FEATURE=board-orangepi-5b
```
Expected: ends with `kernel-bin: .state/kernel.bin (<N> bytes)` where N is roughly 20–35 million.

- [ ] **Step 2: Confirm the kernel's link/load address is 0x480000**

Run:
```bash
grep -n "0x0\?0480000\|. = 0x" linker_rk3588.ld
```
Expected: a line placing the image at `0x00480000` (matches `RK3588_KERNEL_LOAD_ADDR` in the Makefile). If this is NOT `0x480000`, stop — the combine offset in Task 2 must equal the real link address.

- [ ] **Step 3: Record the kernel size for the overlap sanity check**

Run:
```bash
wc -c < .state/kernel.bin
```
Expected: a number `<` (DRAM size − 0x480000). On the 5B (≥4 GB) any kernel up to hundreds of MB is fine. Note the value; Task 5 uses it to reason about the BootROM load-size risk (R1).

---

### Task 2: Combined-payload builder

**Files:**
- Create: `tools/rk3588_make_combined.py`

- [ ] **Step 1: Write the combiner script**

Create `tools/rk3588_make_combined.py`:
```python
#!/usr/bin/env python3
"""Build the RK3588 combined OS payload: [skeleton][zero-pad][kernel @ 0x480000].

The RKNS-v2 OS payload is loaded to DRAM 0x0. We place kernel.bin at file offset
0x480000 so it lands exactly at the kernel link address; the skeleton then just
ERETs to 0x480000 (no copy). The skeleton must be smaller than 0x480000.
"""
import sys

KERNEL_OFF = 0x480000  # MUST equal the kernel link address (linker_rk3588.ld)


def main() -> int:
    if len(sys.argv) != 4:
        print("usage: rk3588_make_combined.py <skeleton.bin> <kernel.bin> <out.bin>",
              file=sys.stderr)
        return 2
    skel_path, kernel_path, out_path = sys.argv[1:4]
    with open(skel_path, "rb") as f:
        skel = f.read()
    with open(kernel_path, "rb") as f:
        kernel = f.read()
    if len(skel) >= KERNEL_OFF:
        print(f"ERROR: skeleton {len(skel)} bytes >= kernel offset {KERNEL_OFF:#x}; "
              f"skeleton/.bss/stack would clobber the kernel", file=sys.stderr)
        return 1
    with open(out_path, "wb") as f:
        f.write(skel)
        f.write(b"\x00" * (KERNEL_OFF - len(skel)))
        f.write(kernel)
    total = KERNEL_OFF + len(kernel)
    print(f"combined: {out_path} = {total} bytes "
          f"(skeleton {len(skel)} B, kernel {len(kernel)} B @ {KERNEL_OFF:#x})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
```

- [ ] **Step 2: Smoke-test the combiner against the current artifacts**

Run (assumes Task 1 produced `.state/kernel.bin`; build the skeleton bin if missing):
```bash
cd /path/to/nexusai-os
test -f boot/rk3588-skeleton/rk3588-skeleton.bin || make skeleton-orangepi-5b
python3 tools/rk3588_make_combined.py \
  boot/rk3588-skeleton/rk3588-skeleton.bin .state/kernel.bin /tmp/combined_test.bin
```
Expected: prints `combined: ... = <N> bytes (skeleton <small> B, kernel <big> B @ 0x480000)`. No `ERROR`.

- [ ] **Step 3: Verify the kernel landed at offset 0x480000**

Run:
```bash
# first 4 bytes of kernel.bin
xxd -l 4 .state/kernel.bin
# bytes at offset 0x480000 in the combined image — must match
xxd -s 0x480000 -l 4 /tmp/combined_test.bin
```
Expected: the two 4-byte dumps are identical (kernel's first instruction sits exactly at `0x480000`).

- [ ] **Step 4: Commit**

```bash
git add tools/rk3588_make_combined.py
git commit -m "feat(rk3588-boot): combined-payload builder (kernel @ 0x480000)"
```

---

### Task 3: Skeleton first-stage EL3→EL2 jump (feature-gated)

**Files:**
- Modify: `boot/rk3588-skeleton/Cargo.toml`
- Modify: `boot/rk3588-skeleton/src/main.rs` (final `loop { wfe }`, currently ~line 2752, inside `rust_main`)

- [ ] **Step 1: Add the `boot-kernel` cargo feature**

In `boot/rk3588-skeleton/Cargo.toml`, add (create the section if it does not exist):
```toml
[features]
# When enabled, rust_main ends by ERETing EL3->EL2 into the NexusAI kernel at
# 0x00480000 instead of looping. Used by `make image-orangepi-5b`.
boot-kernel = []
```

- [ ] **Step 2: Replace the final loop with a feature-gated jump**

In `boot/rk3588-skeleton/src/main.rs`, find the final loop at the end of `rust_main`:
```rust
    loop {
        unsafe { core::arch::asm!("wfe") }
    }
```
Replace it with:
```rust
    // Standalone display-bring-up build: idle forever (original behaviour).
    #[cfg(not(feature = "boot-kernel"))]
    loop {
        unsafe { core::arch::asm!("wfe") }
    }

    // First-stage build: hand off to the NexusAI kernel.
    // The kernel rides in DRAM at its link address 0x00480000 (placed there by
    // tools/rk3588_make_combined.py). We ERET EL3->EL2 (the EL the kernel's
    // boot.S expects) with x0=0 (RK3588 no-FDT path). SCR_EL3 was set to 0x0D01
    // (NS|RW|HCE) in _start, which is already correct for a non-secure aarch64
    // EL2 target. SP (0xC000_0000) and the framebuffer (0x2000_0000) are far
    // above the kernel region, so nothing is clobbered.
    #[cfg(feature = "boot-kernel")]
    unsafe {
        uart::puts("\nfirst-stage: handing off to NexusAI kernel @ 0x00480000 (EL3->EL2)\n");
        core::arch::asm!(
            "msr SCR_EL3, {scr}",     // re-assert NS|RW|HCE for the EL2 target
            "msr SPSR_EL3, {spsr}",   // 0x3C9 = EL2h, DAIF masked
            "msr ELR_EL3, {entry}",   // kernel entry = 0x00480000
            "mov x0, #0",             // no FDT (RK3588 path)
            "dsb sy",
            "isb",
            "eret",
            scr = in(reg) 0x0D01u64,
            spsr = in(reg) 0x3C9u64,
            entry = in(reg) 0x0048_0000u64,
            options(noreturn),
        );
    }
```

- [ ] **Step 3: Verify the standalone build still compiles (no feature)**

Run:
```bash
cd /path/to/nexusai-os/boot/rk3588-skeleton && cargo build --release 2>&1 | tail -3
```
Expected: `Finished \`release\` profile`. (This is the unchanged display-bring-up path — the `loop` branch.)

- [ ] **Step 4: Verify the first-stage build compiles (with feature)**

Run:
```bash
cd /path/to/nexusai-os/boot/rk3588-skeleton && cargo build --release --features boot-kernel 2>&1 | tail -3
```
Expected: `Finished \`release\` profile`, no errors about the `asm!` block.

- [ ] **Step 5: Commit**

```bash
cd /path/to/nexusai-os
git add boot/rk3588-skeleton/Cargo.toml boot/rk3588-skeleton/src/main.rs
git commit -m "feat(rk3588-boot): first-stage EL3->EL2 jump to kernel (feature boot-kernel)"
```

---

### Task 4: Parameterize the packer + add the `image-orangepi-5b` target

**Files:**
- Modify: `tools/rk3588_pack_skeleton.sh`
- Modify: `Makefile`

- [ ] **Step 1: Make the packer accept an OS-payload + output override**

In `tools/rk3588_pack_skeleton.sh`, change the hardcoded `SKEL_BIN` and `OUT` lines so they honor env overrides. Replace:
```bash
SKEL_BIN="$HERE/boot/rk3588-skeleton/rk3588-skeleton.bin"
```
with:
```bash
SKEL_BIN="${PACK_OS_BIN:-$HERE/boot/rk3588-skeleton/rk3588-skeleton.bin}"
```
and replace:
```bash
OUT="$HERE/.state/rk3588-boot/skeleton.img"
```
with:
```bash
OUT="${PACK_OUT:-$HERE/.state/rk3588-boot/skeleton.img}"
```
(The rest of the script — DDR blob fetch, makeboot build, the `makeboot.out --v2 --ddr "$DDR_BLOB" --os "$SKEL_BIN" -o "$OUT"` line — is unchanged and now packs whatever `PACK_OS_BIN`/`PACK_OUT` point at.)

- [ ] **Step 2: Verify the packer still works with no overrides (standalone path)**

Run:
```bash
cd /path/to/nexusai-os && make skeleton-orangepi-5b 2>&1 | tail -3
```
Expected: `packed: .../skeleton.img` and the `RKNS` magic line — unchanged behaviour.

- [ ] **Step 3: Add the `image-orangepi-5b` Make target**

In `Makefile`, near the `skeleton-orangepi-5b` target (around line 4364), add:
```makefile
# --- NexusAI on Orange Pi 5B: skeleton first-stage + real kernel ---
# Builds the kernel flat binary, the skeleton with the boot-kernel jump, combines
# them (kernel @ 0x480000), and packs an RKNS-v2 SD image. Continuous UART.
NEXUSAI_5B_IMG := $(STATE_DIR)/rk3588-boot/nexusai-5b.img
image-orangepi-5b:
	$(MAKE) kernel-bin BOARD_FEATURE=board-orangepi-5b
	cd boot/rk3588-skeleton && cargo build --release --features boot-kernel
	~/.cargo/bin/rust-objcopy -O binary \
	  boot/rk3588-skeleton/target/aarch64-unknown-none/release/rk3588-skeleton \
	  boot/rk3588-skeleton/rk3588-skeleton.bin
	python3 tools/rk3588_make_combined.py \
	  boot/rk3588-skeleton/rk3588-skeleton.bin $(KERNEL_BIN) \
	  $(STATE_DIR)/rk3588-boot/combined.bin
	PACK_OS_BIN=$(STATE_DIR)/rk3588-boot/combined.bin PACK_OUT=$(NEXUSAI_5B_IMG) \
	  ./tools/rk3588_pack_skeleton.sh
	@echo "image-orangepi-5b: $(NEXUSAI_5B_IMG)"
```
Add `image-orangepi-5b` to the `.PHONY` list that contains `skeleton-orangepi-5b flash-skeleton` (the long `.PHONY` line ~355).

- [ ] **Step 4: Make `flash-skeleton` accept an image override**

In `Makefile`, in the `flash-skeleton` target, change the hardcoded `if=.state/rk3588-boot/skeleton.img` to honor an override. Replace:
```makefile
	sudo dd if=.state/rk3588-boot/skeleton.img of=$(SKEL_DISK) bs=1m
```
with:
```makefile
	sudo dd if=$(SKEL_IMG) of=$(SKEL_DISK) bs=1m
```
and add this default near the `flash-skeleton:` target:
```makefile
SKEL_IMG ?= .state/rk3588-boot/skeleton.img
```

- [ ] **Step 5: Build the combined image**

Run:
```bash
cd /path/to/nexusai-os && make image-orangepi-5b 2>&1 | tail -6
```
Expected: ends with `image-orangepi-5b: .state/rk3588-boot/nexusai-5b.img`.

- [ ] **Step 6: Verify the packed image (RKNS magic + size)**

Run:
```bash
xxd -s 0x8000 -l 16 .state/rk3588-boot/nexusai-5b.img   # expect "RKNS" (52 4b 4e 53)
wc -c < .state/rk3588-boot/nexusai-5b.img               # >= 0x480000 + kernel size
```
Expected: `RKNS` magic at `0x8000`; total size larger than the combined payload (header + DDR blob + payload).

- [ ] **Step 7: Commit**

```bash
git add tools/rk3588_pack_skeleton.sh Makefile
git commit -m "build(rk3588-boot): image-orangepi-5b target (skeleton first-stage + kernel)"
```

---

### Task 5: Flash + on-board UART boot verification

**Files:** none — hardware verification (the real acceptance test).

- [ ] **Step 1: Identify the SD card device**

Run:
```bash
diskutil list external physical
```
Note the disk (e.g. `/dev/disk28`). Use the raw node (`/dev/rdisk28`) for `dd`.

- [ ] **Step 2: Flash the combined image**

Run (replace `NN`):
```bash
cd /path/to/nexusai-os
make flash-skeleton SKEL_IMG=.state/rk3588-boot/nexusai-5b.img SKEL_DISK=/dev/rdiskNN
```
Expected: `dd` completes, `Disk ... ejected`.

- [ ] **Step 3: Boot the board and capture UART**

Insert the card, power-cycle the 5B, watch the user's UART monitor (`/dev/cu.usbserial-0001`, 1.5 Mbaud).

**PASS criteria (continuous serial, in order):**
1. The skeleton banner `NexusAI bare-metal stub — CurrentEL=3` and its bring-up logs.
2. `first-stage: handing off to NexusAI kernel @ 0x00480000 (EL3->EL2)`.
3. The kernel's early `BOOT` raw-UART probe (from `src/boot.S`).
4. Kernel boot logs and finally the **CLI prompt**.

Single-core is acceptable (SMP/PSCI is a later sub-project).

- [ ] **Step 4: Diagnose if it does not reach the kernel**

Use the failure map (from the spec's risks):
- Stops right after `handing off …` (no `BOOT`): EL/`ERET` (R3) or the BootROM didn't load the full payload (R1). Confirm image size; if R1, the fallback is an SD/MMC read in the skeleton (separate task, not in this plan).
- `BOOT` then hang: kernel EL2→EL1 drop or early `kmain` (R3/R2). If logs mention PSCI/secondary cores hanging, that's R2 — rebuild the kernel single-core or add a minimal EL3 PSCI shim (follow-on).
- Nothing after the skeleton at all: packing/load — re-check Task 4 Step 6.

- [ ] **Step 5: Record the result in memory**

Once it boots (or with the precise failure mode), update `/path/to/.claude/projects/-Users-oeminaga-OS/memory/hdmi_4k60_edid_driven_2026_06_14.md` (or a new boot memory) with the outcome, then the epic moves to sub-project 2 (kernel owns the display).

---

## Self-review

**Spec coverage:**
- Combined image (skeleton@0x0, pad, kernel@0x480000, no copy) → Task 2 + Task 4. ✓
- EL3→EL2 ERET, x0=0 → Task 3. ✓
- Continuous shared UART → inherent (same base, no re-init); verified in Task 5 Step 3. ✓
- Milestone 1 = kernel CLI over UART, single-core, no display → Task 5 PASS criteria. ✓
- Risks R1 (load size), R2 (no PSCI), R3 (ERET), R4 (overlap) → R4 resolved by SP=0xC000_0000 (Task 2 assert guards the low side); R1/R2/R3 surfaced in Task 5 Step 4 with fallbacks. ✓
- Feature flag to keep the standalone skeleton building → Task 3 (`boot-kernel`), verified both ways (Steps 3–4). ✓

**Placeholder scan:** none — every step has exact commands/code. The SD/MMC fallback (R1) and EL3 PSCI shim (R2) are explicitly out of this plan (follow-on), not placeholders.

**Consistency:** offset `0x480000` is identical in the combiner (`KERNEL_OFF`), the ERET (`entry`), and Task 1 Step 2's check. `PACK_OS_BIN`/`PACK_OUT`/`SKEL_IMG`/`KERNEL_BIN`/`NEXUSAI_5B_IMG` names are used consistently across Tasks 2/4/5.
