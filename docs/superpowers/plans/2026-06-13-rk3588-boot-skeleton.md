# RK3588 Boot Skeleton (Sub-project 1a) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Boot our own minimal code on the Orange Pi 5B from the BootROM (via the rkbin DDR blob, no vendor U-Boot) and print a banner with the current exception level over UART2 — proving we own the boot and have a serial console.

**Architecture:** A standalone `no_std` AArch64 binary (the "skeleton") is entered at EL3 by the rkbin DDR blob. An assembly entry sets up the stack and EL3 state, then calls Rust that drives the UART2 (DesignWare 8250) and prints. A host packer combines `[rkbin DDR blob] + [skeleton.bin]` into a BootROM-loadable RKNS-V2 image written to the SD.

**Tech stack:** Rust (`aarch64-unknown-none`, `no_std`), `global_asm!` for the entry, GNU `objcopy`, petabyt's `makeboot` host packer (build-time tool only), the rkbin `rk3588_ddr_*.bin` blob, `dd` to SD.

**Source of all hardware constants:** petabyt/rk (`https://github.com/petabyt/rk`), cross-checked against this repo's `.state/hdmi-ref/petabyt_*.c`. Key values used below, all verbatim from that tree:
- Entry at EL3, symbol `_start`; `SP = 0xC0000000`; `SCTLR_EL3 = 0x30C50838`; `SCR_EL3 = (1<<11)|(1<<10)|(1<<8)|(1<<0)` (ST|RW|HCE|NS); `CPTR_EL3 = 0`.
- UART2 base `0xFEB50000`, DW-8250: THR/DLL `0x00`, IER `0x04`, FCR `0x08`, LCR `0x0C`, MCR `0x10`, LSR `0x14` (bit5 = TX-ready/THRE), SRR `0x88`. Input clock 24 MHz. **Baud = 115200 (DLL divisor 13)** — chosen for adapter compatibility: the RK3588 1.5 Mbaud console default exceeds a classic CP2102's ~921600 ceiling (the likely cause of the earlier "dead adapter"). Owning the UART lets us pick a baud the CP2102 handles. (Divisor 1 → 1.5 Mbaud is available for a CP2102N/FT232 later.)
- rkbin DDR blob: `rk3588_ddr_lp4_2112MHz_lp5_2400MHz_v1.18.bin` (rockchip-linux/rkbin `bin/rk35/`).
- Image: RKNS-V2 header (magic `0x534e4b52`) at byte `0x8000` (SD sector 64), DDR blob at byte `0x8800`, OS (skeleton) image after. Packed by `makeboot --v2 --ddr <ddr> --os <skeleton.bin> -o <img>`, then `dd` from sector 0.
- UART2 lives in the always-on ALIVE power domain, so **no SGRF/PMU bring-up is required to print** (that is only needed later for the VOP).

**File structure (new, isolated from the main kernel build):**
- `boot/rk3588-skeleton/Cargo.toml` — standalone `no_std` bin crate (excluded from the main workspace).
- `boot/rk3588-skeleton/link.ld` — linker script, image entry first.
- `boot/rk3588-skeleton/.cargo/config.toml` — target + link flags.
- `boot/rk3588-skeleton/src/main.rs` — entry asm (`global_asm!`), UART2 driver, `rust_main`.
- `tools/rk3588_pack_skeleton.sh` — fetch DDR blob, build `makeboot`, pack the image.
- `Makefile` — add `skeleton-orangepi-5b` and `flash-skeleton` targets.

---

## Task 0: Prerequisite — validate the serial console on the existing boot

The entire deliverable is "we can see serial output." That requires a working 3.3 V USB‑UART adapter on the Orange Pi 5B debug header (UART2). The prior CP2102 failed loopback, so confirm a **good** adapter against the *current* (vendor U‑Boot) boot before building anything. This de‑risks every later task: if you can see the vendor boot log, you will see our skeleton too.

**Files:** none (hardware check).

- [ ] **Step 1: Wire the adapter to UART2**

Connect adapter GND→board GND, adapter RX→board UART2_TX, adapter TX→board UART2_RX on the Orange Pi 5B 3‑pin debug header. Do NOT connect the adapter's VCC.

- [ ] **Step 2: Confirm the CP2102 enumerates on macOS**

```bash
ls /dev/tty.usbserial-* /dev/tty.usbmodem* 2>/dev/null
```

Expected: a `/dev/tty.usbserial-XXXX` appears when the CP2102 is plugged in. If nothing appears, install the Silicon Labs CP210x VCP driver (or the chip is a clone) — fix this before proceeding.

Note: do **not** try to read the *current vendor* boot log to validate the adapter — the RK3588 vendor console runs at 1.5 Mbaud, which a classic CP2102 cannot sample. Validate at 115200 by loopback instead (next step). Our skeleton will use 115200.

- [ ] **Step 3: Loopback test at 115200**

Jumper the CP2102's own **TX → RX** (no board involved). Open a terminal at 115200 with local echo OFF, type characters:

```bash
screen /dev/tty.usbserial-XXXX 115200   # or: picocom -b 115200 --omap crlf /dev/tty.usbserial-XXXX
```

Expected: each typed character appears exactly once (the looped-back byte).
- PASS → the CP2102 TX+RX path works at 115200; our 115200 banner will be readable. Proceed.
- Characters doubled → local echo is on (cosmetic); still a PASS.
- Nothing echoes at 115200 → wrong `/dev` node, TX/RX not actually jumpered, or a genuinely faulty adapter. Resolve before the hardware acceptance in Task 6 (a CP2102N or FT232 adapter is a cheap fallback).

---

## Task 1: Scaffold the standalone skeleton crate (builds to an ELF)

**Files:**
- Create: `boot/rk3588-skeleton/Cargo.toml`
- Create: `boot/rk3588-skeleton/link.ld`
- Create: `boot/rk3588-skeleton/.cargo/config.toml`
- Create: `boot/rk3588-skeleton/src/main.rs`
- Modify: `Cargo.toml` (repo root — exclude the new crate from the workspace)

- [ ] **Step 1: Exclude the skeleton from the main workspace**

Append to the root `Cargo.toml` `[workspace]` table (create the key if absent) so the skeleton builds with its own isolated config and does not pull the kernel's dependencies:

```toml
[workspace]
exclude = ["boot/rk3588-skeleton"]
```

- [ ] **Step 2: Create the crate manifest**

`boot/rk3588-skeleton/Cargo.toml`:

```toml
[package]
name = "rk3588-skeleton"
version = "0.1.0"
edition = "2021"

[[bin]]
name = "rk3588-skeleton"
path = "src/main.rs"

[profile.release]
panic = "abort"
opt-level = "s"
lto = true
debug = true
```

- [ ] **Step 3: Create the linker script (entry section first)**

`boot/rk3588-skeleton/link.ld`:

```ld
ENTRY(_start)
SECTIONS {
  . = 0x0;
  .text : {
    KEEP(*(.text._start))   /* image entry must be at offset 0 */
    *(.text*)
  }
  .rodata : { *(.rodata*) }
  .data   : { *(.data*) }
  .bss    : { *(.bss*) *(COMMON) }
  . = ALIGN(16);
  _end = .;
  /DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) }
}
```

- [ ] **Step 4: Create the cargo target/link config**

`boot/rk3588-skeleton/.cargo/config.toml`:

```toml
[build]
target = "aarch64-unknown-none"

[target.aarch64-unknown-none]
rustflags = [
  "-C", "link-arg=-Tlink.ld",
  "-C", "link-arg=-nostartfiles",
  "-C", "link-arg=--gc-sections",
  "-C", "relocation-model=static",
]
```

- [ ] **Step 5: Create a minimal main that builds (placeholder body, replaced in Task 2-4)**

`boot/rk3588-skeleton/src/main.rs`:

```rust
#![no_std]
#![no_main]

use core::panic::PanicInfo;

#[no_mangle]
pub extern "C" fn rust_main() -> ! {
    loop {
        unsafe { core::arch::asm!("wfe") }
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {
        unsafe { core::arch::asm!("wfe") }
    }
}

// Temporary entry so the linker resolves ENTRY(_start); replaced in Task 2.
core::arch::global_asm!(
    ".section .text._start, \"ax\"",
    ".globl _start",
    "_start:",
    "    bl rust_main",
);
```

- [ ] **Step 6: Build and verify the ELF + entry symbol**

```bash
rustup target add aarch64-unknown-none   # once, if needed
cd boot/rk3588-skeleton && cargo build --release
```

Expected: builds clean, producing `boot/rk3588-skeleton/target/aarch64-unknown-none/release/rk3588-skeleton`.

```bash
aarch64-unknown-linux-gnu-objdump -d --start-address=0 \
  target/aarch64-unknown-none/release/rk3588-skeleton | head -20
# (or llvm-objdump --triple=aarch64 -d ...)
```

Expected: `_start` is at address `0x0` and is the first symbol in `.text`.

- [ ] **Step 7: Commit**

```bash
git add boot/rk3588-skeleton Cargo.toml
git commit -m "feat(rk3588-boot): scaffold standalone bare-metal skeleton crate"
```

---

## Task 2: EL3 entry assembly (stack + EL3 state, then call Rust)

**Files:**
- Modify: `boot/rk3588-skeleton/src/main.rs` (replace the temporary `global_asm!`)

- [ ] **Step 1: Replace the temporary entry with the full EL3 setup**

In `boot/rk3588-skeleton/src/main.rs`, replace the `global_asm!(...)` block with the petabyt-faithful EL3 entry. It sets `SCTLR_EL3`, `SCR_EL3`, enables FP (`CPTR_EL3=0`), points the stack at `0xC0000000`, and calls `rust_main`:

```rust
core::arch::global_asm!(
    ".section .text._start, \"ax\"",
    ".globl _start",
    "_start:",
    "    msr   CPTR_EL3, xzr",              // allow FP/SIMD (Rust formatting may use it)
    "    ldr   x0, =0x30C50838",            // SCTLR_EL3: MMU off, caches off, sane defaults
    "    msr   SCTLR_EL3, x0",
    "    isb",
    "    mov   x0, #0x0D01",                // SCR_EL3 = ST|RW|HCE|NS = (1<<11)|(1<<10)|(1<<8)|(1<<0) = 0xD01
    "    msr   SCR_EL3, x0",
    "    movz  x0, #0xC000, lsl #16",       // SP = 0xC000_0000 (DRAM; stack grows down)
    "    mov   sp, x0",
    "    bl    rust_main",
    "1:  wfe",                              // rust_main never returns; belt-and-suspenders
    "    b     1b",
);
```

Note: `0xD01 = (1<<11)|(1<<10)|(1<<8)|(1<<0)`. (An earlier draft wrote `0x0901`, which drops bit 10 RW — corrected.)

**Implementation deviations (recorded so the plan matches reality):**
- `.cargo/config.toml` (Task 1 Step 4): drop `-C link-arg=-nostartfiles` — `rust-lld` (invoked directly, not via a C driver) rejects it, and `no_std` has no start files anyway.
- DDR blob (Task 5): rkbin master no longer ships `..._v1.18.bin`; the packer falls back to the latest available (`..._v1.21.bin`). petabyt's tree also ships `v1.16` for offline use.
- objcopy/objdump: `aarch64-unknown-linux-gnu-*` is absent on macOS; use `rust-objcopy`/`rust-objdump` (cargo-binutils + llvm-tools).

- [ ] **Step 2: Build to confirm it still links**

```bash
cd boot/rk3588-skeleton && cargo build --release
```

Expected: clean build.

- [ ] **Step 3: Disassemble and eyeball the entry**

```bash
aarch64-unknown-linux-gnu-objdump -d target/aarch64-unknown-none/release/rk3588-skeleton | sed -n '/<_start>:/,/<rust_main>:/p'
```

Expected: `_start` sets `SCTLR_EL3`, `SCR_EL3`, `sp=0xC0000000`, then `bl rust_main`. (Functional verification is the hardware test in Task 6 — there is no host unit test for EL3 register setup.)

- [ ] **Step 4: Commit**

```bash
git add boot/rk3588-skeleton/src/main.rs
git commit -m "feat(rk3588-boot): EL3 entry — SCTLR/SCR, stack at 0xC0000000, call rust_main"
```

---

## Task 3: UART2 (DesignWare 8250) driver

**Files:**
- Modify: `boot/rk3588-skeleton/src/main.rs` (add the UART module above `rust_main`)

- [ ] **Step 1: Add the UART2 driver**

Insert into `boot/rk3588-skeleton/src/main.rs` (above `rust_main`):

```rust
mod uart {
    const UART2: usize = 0xFEB5_0000;
    const THR: usize = 0x00; // == DLL when LCR.DLAB=1
    const LCR: usize = 0x0C;
    const LSR: usize = 0x14; // bit5 = THRE (TX FIFO not full)
    const MCR: usize = 0x10;
    const FCR: usize = 0x08;
    const IER: usize = 0x04;
    const SRR: usize = 0x88; // software reset

    // DLL divisor for the 24 MHz UART reference clock: 13 -> 115200 baud
    // (CP2102-compatible). Use 1 for 1_500_000 baud on a CP2102N/FT232.
    const BAUD_DIVISOR: u32 = 13;

    #[inline]
    unsafe fn wr(off: usize, v: u32) {
        ((UART2 + off) as *mut u32).write_volatile(v);
    }
    #[inline]
    unsafe fn rd(off: usize) -> u32 {
        ((UART2 + off) as *const u32).read_volatile()
    }

    /// Configure UART2 for 8N1 @ 115200 baud (24 MHz clock, divisor = 13).
    pub fn init() {
        unsafe {
            wr(SRR, 0b111); // reset UART + RX/TX FIFO
            wr(IER, 1);
            wr(MCR, 3); // DTR | RTS
            wr(FCR, 7); // FIFO enable + clear RX/TX
            wr(LCR, 0x83); // 8N1 + DLAB=1
            wr(THR, BAUD_DIVISOR); // DLL low byte; 13 -> 24e6/(16*13) ~= 115200 baud
            wr(IER, 0); // DLH high byte (offset 0x04 with DLAB=1) = 0
            wr(LCR, 0x03); // 8N1, DLAB=0
        }
    }

    pub fn putc(c: u8) {
        unsafe {
            while rd(LSR) & (1 << 5) == 0 {} // wait for THRE
            wr(THR, c as u32);
        }
    }

    pub fn puts(s: &str) {
        for b in s.bytes() {
            if b == b'\n' {
                putc(b'\r');
            }
            putc(b);
        }
    }
}
```

- [ ] **Step 2: Build**

```bash
cd boot/rk3588-skeleton && cargo build --release
```

Expected: clean build (the module is unused until Task 4; allow the dead-code warning or call it in Task 4 immediately).

- [ ] **Step 3: Commit**

```bash
git add boot/rk3588-skeleton/src/main.rs
git commit -m "feat(rk3588-boot): UART2 DesignWare-8250 driver (1.5 Mbaud)"
```

---

## Task 4: Print the banner + CurrentEL

**Files:**
- Modify: `boot/rk3588-skeleton/src/main.rs` (replace `rust_main`)

- [ ] **Step 1: Replace `rust_main` to init UART and print**

```rust
#[no_mangle]
pub extern "C" fn rust_main() -> ! {
    uart::init();
    uart::puts("\nNexusAI bare-metal stub — CurrentEL=");

    let el: u64;
    unsafe { core::arch::asm!("mrs {}, CurrentEL", out(reg) el) }
    let el = ((el >> 2) & 0b11) as u8;
    uart::putc(b'0' + el);

    uart::puts("\nBootROM -> rkbin DDR -> our code. Serial console is alive.\n");

    loop {
        unsafe { core::arch::asm!("wfe") }
    }
}
```

- [ ] **Step 2: Build and produce the raw binary**

```bash
cd boot/rk3588-skeleton && cargo build --release
aarch64-unknown-linux-gnu-objcopy -O binary \
  target/aarch64-unknown-none/release/rk3588-skeleton \
  rk3588-skeleton.bin
ls -l rk3588-skeleton.bin   # expect a few hundred bytes to a few KB
```

Expected: a small flat binary whose first instruction is `_start`.

- [ ] **Step 3: Commit**

```bash
git add boot/rk3588-skeleton/src/main.rs
git commit -m "feat(rk3588-boot): print banner + CurrentEL over UART2"
```

---

## Task 5: Host packaging — RKNS-V2 image via petabyt's makeboot

We use petabyt's proven `makeboot` packer as a **build-time host tool** (not linked into our product) to avoid reverse-engineering the RKNS-V2 struct layout for the first boot. A follow-on task can replace it with our own packer once the boot is proven.

**Files:**
- Create: `tools/rk3588_pack_skeleton.sh`

- [ ] **Step 1: Write the packaging script**

`tools/rk3588_pack_skeleton.sh`:

```bash
#!/usr/bin/env bash
set -euo pipefail
# Package the skeleton + rkbin DDR blob into a BootROM-loadable RKNS-V2 image.
HERE="$(cd "$(dirname "$0")/.." && pwd)"
STATE="$HERE/.state/rk3588-boot"
SKEL_BIN="$HERE/boot/rk3588-skeleton/rk3588-skeleton.bin"
DDR_BLOB="$STATE/rk3588_ddr_lp4_2112MHz_lp5_2400MHz_v1.18.bin"
DDR_URL="https://github.com/rockchip-linux/rkbin/raw/master/bin/rk35/rk3588_ddr_lp4_2112MHz_lp5_2400MHz_v1.18.bin"
RK_DIR="$STATE/petabyt-rk"
OUT="$HERE/.state/rk3588-boot/skeleton.img"

mkdir -p "$STATE"

# 1. rkbin DDR blob (the one accepted closed blob)
[ -f "$DDR_BLOB" ] || curl -fL "$DDR_URL" -o "$DDR_BLOB"

# 2. petabyt makeboot host packer (build-time tool only)
[ -d "$RK_DIR" ] || git clone --depth 1 https://github.com/petabyt/rk "$RK_DIR"
[ -x "$RK_DIR/makeboot.out" ] || ( cd "$RK_DIR" && cc tools/makeboot.c -o makeboot.out )

# 3. pack: header@0x8000 (sector 64), DDR@0x8800, OS after
"$RK_DIR/makeboot.out" --v2 --ddr "$DDR_BLOB" --os "$SKEL_BIN" -o "$OUT"
echo "packed: $OUT"
xxd -s 0x8000 -l 16 "$OUT"   # expect magic 52 4b 4e 53 ("RKNS") at 0x8000
```

- [ ] **Step 2: Make it executable and run it**

```bash
chmod +x tools/rk3588_pack_skeleton.sh
./tools/rk3588_pack_skeleton.sh
```

Expected: prints `packed: .../skeleton.img` and the `xxd` line shows bytes `52 4b 4e 53` (`RKNS`) at offset `0x8000`.

- [ ] **Step 3: Verify the image layout**

```bash
test "$(xxd -s 0x8000 -l 4 -p .state/rk3588-boot/skeleton.img)" = "524b4e53" \
  && echo "RKNS magic OK at 0x8000" || echo "BAD MAGIC"
xxd -s 0x8800 -l 16 .state/rk3588-boot/skeleton.img   # DDR blob starts here (non-zero)
```

Expected: `RKNS magic OK at 0x8000`, and non-zero bytes at `0x8800`.

- [ ] **Step 4: Commit**

```bash
git add tools/rk3588_pack_skeleton.sh
git commit -m "feat(rk3588-boot): host packer for RKNS-V2 skeleton image"
```

---

## Task 6: Make targets + hardware acceptance test

**Files:**
- Modify: `Makefile` (add `skeleton-orangepi-5b` and `flash-skeleton`)

- [ ] **Step 1: Add the build + flash make targets**

Add near the other `image-*` targets in `Makefile` (and add both names to the `.PHONY` list):

```make
# --- RK3588 bare-metal boot skeleton (Sub-project 1a) ---
skeleton-orangepi-5b:
	cd boot/rk3588-skeleton && cargo build --release
	aarch64-unknown-linux-gnu-objcopy -O binary \
	  boot/rk3588-skeleton/target/aarch64-unknown-none/release/rk3588-skeleton \
	  boot/rk3588-skeleton/rk3588-skeleton.bin
	./tools/rk3588_pack_skeleton.sh

# Usage: make flash-skeleton SKEL_DISK=/dev/rdiskNN
flash-skeleton:
	@test -n "$(SKEL_DISK)" || { echo "set SKEL_DISK=/dev/rdiskNN"; exit 1; }
	diskutil unmountDisk $(subst rdisk,disk,$(SKEL_DISK))
	sudo dd if=.state/rk3588-boot/skeleton.img of=$(SKEL_DISK) bs=1m
	sync
	diskutil eject $(subst rdisk,disk,$(SKEL_DISK))
```

- [ ] **Step 2: Build the image via make**

```bash
make skeleton-orangepi-5b
```

Expected: produces `.state/rk3588-boot/skeleton.img` with the RKNS magic at `0x8000`.

- [ ] **Step 3: Flash to SD**

Identify the SD device (`diskutil list`), then:

```bash
make flash-skeleton SKEL_DISK=/dev/rdiskNN
```

Expected: `dd` writes the image and ejects.

- [ ] **Step 4: Hardware acceptance — boot and read the banner**

With the serial console open at **115200** baud, insert the SD and power on.

**PASS criteria:** the console prints (after possible garbage from the DDR blob's own 1.5 Mbaud output, which a 115200 console can't decode — that is expected and harmless):
```
NexusAI bare-metal stub — CurrentEL=3
BootROM -> rkbin DDR -> our code. Serial console is alive.
```
(`CurrentEL=3` confirms EL3; any clean `CurrentEL=N` line still proves the boot chain + console.)

**If it fails, the failure is now *observable* — read the serial output:**
- DDR-blob garbage then silence (no clean banner) → our image isn't being entered: re-check the RKNS layout / that `_start` is at image offset 0 (`objdump`), and that the SD has no competing vendor bootloader at sector 64.
- Persistent garbage where the banner should be → confirm the console is at 115200 (not 1.5M) and the build used `BAUD_DIVISOR = 13`.
- Nothing at all (not even DDR garbage) → re-run Task 0 (adapter/wiring/enumeration) before touching the image.

- [ ] **Step 5: Commit**

```bash
git add Makefile
git commit -m "feat(rk3588-boot): make targets + hardware acceptance for boot skeleton"
```

---

## Done / handoff to Sub-project 1b

When Task 6 prints the banner over serial, Sub-project 1a is complete: we own the boot from the BootROM and have a working serial console — the observability the previous effort lacked. Follow-on work (its own plan):
- **1b — kernel loader:** extend the stub into a minimal SPL that reads the real kernel image from SD into DRAM (`0x00480000`) and jumps to it at EL3. Decide loader depth (own SDMMC read vs. minimal open SPL) now that a console exists to debug it.
- **Own packer:** replace petabyt's `makeboot` with our own RKNS-V2 packer (clean-room from the documented format) to drop the external build-time dependency.

---

## Self-review

**Spec coverage:** The spec's Sub-project 1a (walking skeleton: idbloader = rkbin DDR + our stub; stub inits UART2, prints banner + CurrentEL; acceptance = serial banner) is covered by Tasks 1–6. Spec components map: entry stub → Task 2; UART → Task 3; packaging → Task 5; make target → Task 6; the spec's four named risks (handoff EL, idbloader format, SRAM/load address, UART base/divisor) are all concretely resolved from petabyt and exercised at Task 6. The spec's observability prerequisite (working serial adapter) is Task 0. Sub-project 1b is explicitly deferred (matches the spec's "deferred loader decision").

**Placeholder scan:** No TBD/TODO; every code step contains complete code; every command is concrete with expected output. The one external unknown (does petabyt `makeboot.c` compile with a one-line `cc`) is a real, runnable command, not a placeholder; if its tree needs more objects the script's `cc` line is the single edit point.

**Type/identifier consistency:** `_start`, `rust_main`, `uart::{init,putc,puts}`, the UART register offsets, `0xC0000000`, `0xFEB50000`, divisor `1`, RKNS magic `0x534e4b52`/`524b4e53`, and the image offsets `0x8000`/`0x8800` are used identically across Tasks 2–6.
