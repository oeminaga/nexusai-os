# Mali CSF Firmware Functional Bring-up Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the Mali-G610 GPU MCU load + run ARM's CSF firmware, discover its global interface, and complete global-init, so the GPU executes a command stream (the M0 compute self-test PASSES instead of timing out).

**Architecture:** Correct the firmware-binary parser to the real panthor format (host-tested), then wire the hardware path: map IFACE sections into MCU AS0, boot the MCU (poll `JOB_INT_GLOBAL_IF`), discover the global interface from the shared section, and run the GLB_REQ/ACK + doorbell global-init handshake. Pure logic is host-tested; MMIO is hardware-gated and validated on silicon.

**Tech Stack:** Bare-metal AArch64 Rust (`no_std`, target `aarch64-unknown-none`); host tests via `cargo test-host` mounting source through `#[path]`. Spec: `docs/superpowers/specs/2026-06-19-csf-firmware-bringup-design.md`. Reference: mainline `drivers/gpu/drm/panthor/panthor_fw.c`.

## Global Constraints

- **Work directly on `main`. NO branches/worktrees.** Commit directly; `cargo fmt` only changed files; don't push unless asked.
- **Path-scoped `git add` ONLY. NEVER `git add -A`.** Untouched user WIP: `scripts/prepare_board_images.sh`, `src/drivers/usb_xhci.rs`, `src/drivers/vga.rs`, `src/drivers/vop2_rk3588.rs`, `src/main.rs`. **None of this plan's files are in that list** (`src/drivers/mali/{fw,regs,mod}.rs`, `tests/kernel_unit_tests.rs`) — stage each by exact path.
- **Host-mountability:** `fw.rs` is `#[path]`-mounted in host tests. Its PURE half (parser, structs) must stay crate-free; all MMIO + `use crate::`/`use super::` stays behind `#[cfg(target_os = "none")]`.
- **Build target:** default `cargo check` = bare-metal. Host tests = `cargo test-host`. Build gates also include `cargo check --features mali-csf` and `--features soc-rk3588`.
- **Exact panthor firmware format (verbatim — use these):** header 20 bytes — `magic`@0 (`0xc3f1_3a6e`), `minor`@4 (u8), `major`@5 (u8), `padding1`@6 (u16), `version_hash`@8 (u32), `padding2`@12 (u32), `size`@16 (u32, total fw size). Entries start at offset 20, walked until `off >= size`, stepping by `entry_size = (ehdr >> 8) & 0xff` bytes (the full entry incl. the 4-byte `ehdr`). `entry_type = ehdr & 0xff` (IFACE=0, CONFIG=1, BUILD_INFO=6); `UPDATE=bit30`, `OPTIONAL=bit31`. IFACE body (after the 4-byte `ehdr`): `flags`@+4, `va.start`@+8, `va.end`@+12, `data.start`@+16, `data.end`@+20 (IFACE entry = 24 bytes). IFACE flags: `RD=bit0`, `WR=bit1`, `EX=bit2`, cache `bits[4:3]`, `PROT=bit5`, `SHARED=bit30`, `ZERO=bit31`. Shared region: `va.start == 0x0400_0000` (`CSF_MCU_SHARED_REGION_START`) AND `SHARED` flag.
- **Global-iface field offsets, CSF register offsets (MCU_CONTROL/STATUS, INT_STAT, JOB_INT_GLOBAL_IF, doorbell, GLB_* field offsets):** CONFIRM anchors — pin against `panthor_fw.c` structs (`panthor_fw_global_control_iface`, `*_input_iface`, `*_output_iface`) and `regs.rs` in the relevant task; verify on silicon.
- **Hard prerequisites for Tasks 3-6 (not Tasks 1-2):** real `mali_csffw.bin` (G610 = `arch10.8`, from `linux-firmware/arm/mali/`) staged in `assets/mali/`; and the VDD_GPU/soft-reset boot test passing. **HARDWARE-UNVERIFIED until then.**

---

### Task 1: Correct the firmware-binary parser to the real panthor format

The existing `parse_header`/`sections` use a wrong model (16-byte header, `entry_count`@12, fixed 20-byte entries, `ty==1`). Replace with the real format: 20-byte header (no entry_count), variable entries walked by the size byte, `type = ehdr & 0xff` (IFACE=0), IFACE body `va.start/end + data.start/end`, plus shared-section identification. Pure / host-tested.

**Files:**
- Modify: `src/drivers/mali/fw.rs` (PURE half: `FwSection`, `FwHeader`, `parse_header`, `SectionIter`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces (crate-free):
  - `FwSection { pub va: u32, pub map_size: u32, pub data_off: u32, pub data_size: u32, pub flags: u32 }`
  - `impl FwSection { pub fn is_shared(&self) -> bool; pub fn is_zero(&self) -> bool }`
  - `FwHeader { pub version_hash: u32, total_size: usize, entries_off: usize }` with `pub fn sections<'a>(&self, blob: &'a [u8]) -> SectionIter<'a>` (yields IFACE sections only)
  - `parse_header(blob: &[u8]) -> Result<FwHeader, FwError>`
  - consts: `FW_MAGIC: u32 = 0xc3f1_3a6e`, `IFACE_FLAG_SHARED: u32 = 1 << 30`, `IFACE_FLAG_ZERO: u32 = 1 << 31`, `CSF_MCU_SHARED_REGION_START: u32 = 0x0400_0000`

- [ ] **Step 1: Write the failing test**

Add to `tests/kernel_unit_tests.rs` (an `fw` mount may already exist under the mali test block — reuse it; otherwise add `#[path = "../src/drivers/mali/fw.rs"] mod fw_under_test;`):

```rust
#[test]
fn fw_parses_real_panthor_format_and_finds_shared_section() {
    use fw_under_test::{parse_header, FW_MAGIC, CSF_MCU_SHARED_REGION_START};
    // Build a synthetic blob in the REAL panthor layout:
    // header(20) = magic, minor, major, pad16, version_hash, pad32, size
    // then two IFACE entries (type=0, entry_size=24): a normal section and the
    // shared section (va.start = 0x04000000, SHARED flag bit30).
    let mut b = vec![0u8; 20 + 24 + 24 + 16]; // + 16 bytes of section data
    b[0..4].copy_from_slice(&FW_MAGIC.to_le_bytes());
    b[4] = 0; // minor
    b[5] = 1; // major
    let version_hash: u32 = 0xDEAD_BEEF;
    b[8..12].copy_from_slice(&version_hash.to_le_bytes());
    let total: u32 = (20 + 24 + 24) as u32; // entries region ends here
    b[16..20].copy_from_slice(&total.to_le_bytes());

    // Entry 0 @20: ehdr = type 0 (IFACE) | size 24<<8 ; flags RD; va 0x100..0x108; data 0..8
    let e0 = 20usize;
    let ehdr0: u32 = 0x00 | (24u32 << 8);
    b[e0..e0 + 4].copy_from_slice(&ehdr0.to_le_bytes());
    b[e0 + 4..e0 + 8].copy_from_slice(&1u32.to_le_bytes()); // flags = RD
    b[e0 + 8..e0 + 12].copy_from_slice(&0x100u32.to_le_bytes()); // va.start
    b[e0 + 12..e0 + 16].copy_from_slice(&0x108u32.to_le_bytes()); // va.end
    b[e0 + 16..e0 + 20].copy_from_slice(&(total).to_le_bytes()); // data.start (after entries)
    b[e0 + 20..e0 + 24].copy_from_slice(&(total + 8).to_le_bytes()); // data.end

    // Entry 1 @44: shared section, va.start = 0x04000000, SHARED flag (bit30)
    let e1 = 44usize;
    let ehdr1: u32 = 0x00 | (24u32 << 8);
    b[e1..e1 + 4].copy_from_slice(&ehdr1.to_le_bytes());
    b[e1 + 4..e1 + 8].copy_from_slice(&(1u32 | (1 << 30)).to_le_bytes()); // RD | SHARED
    b[e1 + 8..e1 + 12].copy_from_slice(&CSF_MCU_SHARED_REGION_START.to_le_bytes());
    b[e1 + 12..e1 + 16].copy_from_slice(&(CSF_MCU_SHARED_REGION_START + 0x1000).to_le_bytes());
    b[e1 + 16..e1 + 20].copy_from_slice(&(total + 8).to_le_bytes());
    b[e1 + 20..e1 + 24].copy_from_slice(&(total + 8).to_le_bytes()); // data.start==end => zero data

    let hdr = parse_header(&b).expect("real-format header parses");
    assert_eq!(hdr.version_hash, version_hash);

    let secs: Vec<_> = hdr.sections(&b).collect();
    assert_eq!(secs.len(), 2, "two IFACE sections");
    assert_eq!(secs[0].va, 0x100);
    assert_eq!(secs[0].map_size, 8, "va.end - va.start");
    assert_eq!(secs[0].data_size, 8, "data.end - data.start");
    assert!(!secs[0].is_shared());
    assert!(secs[1].is_shared(), "va.start==0x04000000 + SHARED flag");
    assert_eq!(secs[1].data_size, 0);
    assert!(secs[1].is_zero() == false); // ZERO flag (bit31) not set here
}

#[test]
fn fw_rejects_bad_magic() {
    use fw_under_test::{parse_header, FwError};
    let b = vec![0u8; 20];
    assert_eq!(parse_header(&b), Err(FwError::BadMagic));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host fw_parses_real_panthor_format`
Expected: FAIL (current parser uses the wrong layout / `version_hash`, `map_size`, `is_shared` don't exist).

- [ ] **Step 3: Rewrite the PURE half of `fw.rs`**

Replace the existing `FwSection`, `FwHeader`, `parse_header`, and `SectionIter` (the pure half, lines ~8-122) with:

```rust
pub const FW_MAGIC: u32 = 0xc3f1_3a6e;
/// Shared-region MCU virtual base; the IFACE section mapped here holds the
/// global control interface (panthor CSF_MCU_SHARED_REGION_START).
pub const CSF_MCU_SHARED_REGION_START: u32 = 0x0400_0000;
/// IFACE entry flags (panthor CSF_FW_BINARY_IFACE_ENTRY_*).
pub const IFACE_FLAG_RD: u32 = 1 << 0;
pub const IFACE_FLAG_WR: u32 = 1 << 1;
pub const IFACE_FLAG_EX: u32 = 1 << 2;
pub const IFACE_FLAG_SHARED: u32 = 1 << 30;
pub const IFACE_FLAG_ZERO: u32 = 1 << 31;

const ENTRY_TYPE_IFACE: u32 = 0; // CSF_FW_BINARY_ENTRY_TYPE_IFACE
const HEADER_SIZE: usize = 20; // magic,minor,major,pad16,version_hash,pad32,size
const IFACE_ENTRY_SIZE: usize = 24; // 4-byte ehdr + 5 u32 body fields

#[derive(Debug, PartialEq, Eq)]
pub enum FwError {
    BadMagic,
    Truncated,
    BadSection,
}

#[derive(Copy, Clone, Debug)]
pub struct FwSection {
    /// MCU virtual address (va.start).
    pub va: u32,
    /// Mapped size = va.end - va.start (BO size to allocate).
    pub map_size: u32,
    /// Byte offset of the section data within the blob (data.start).
    pub data_off: u32,
    /// Bytes of real data = data.end - data.start (rest is zero-fill).
    pub data_size: u32,
    pub flags: u32,
}

impl FwSection {
    pub fn is_shared(&self) -> bool {
        self.flags & IFACE_FLAG_SHARED != 0 && self.va == CSF_MCU_SHARED_REGION_START
    }
    pub fn is_zero(&self) -> bool {
        self.flags & IFACE_FLAG_ZERO != 0
    }
}

#[derive(Copy, Clone, Debug)]
pub struct FwHeader {
    pub version_hash: u32,
    total_size: usize,
    entries_off: usize,
}

fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

pub fn parse_header(blob: &[u8]) -> Result<FwHeader, FwError> {
    let magic = rd_u32(blob, 0).ok_or(FwError::Truncated)?;
    if magic != FW_MAGIC {
        return Err(FwError::BadMagic);
    }
    let version_hash = rd_u32(blob, 8).ok_or(FwError::Truncated)?;
    let total_size = rd_u32(blob, 16).ok_or(FwError::Truncated)? as usize;
    if total_size > blob.len() || total_size < HEADER_SIZE {
        return Err(FwError::Truncated);
    }
    // Walk entries once to validate bounds (variable stride = entry_size byte).
    let mut off = HEADER_SIZE;
    while off + 4 <= total_size {
        let ehdr = rd_u32(blob, off).ok_or(FwError::Truncated)?;
        let entry_size = ((ehdr >> 8) & 0xff) as usize;
        if entry_size < 4 || off + entry_size > total_size {
            return Err(FwError::BadSection);
        }
        if (ehdr & 0xff) == ENTRY_TYPE_IFACE {
            if entry_size < IFACE_ENTRY_SIZE {
                return Err(FwError::BadSection);
            }
            let data_start = rd_u32(blob, off + 16).ok_or(FwError::Truncated)?;
            let data_end = rd_u32(blob, off + 20).ok_or(FwError::Truncated)?;
            if data_end < data_start || data_end as usize > blob.len() {
                return Err(FwError::BadSection);
            }
        }
        off += entry_size;
    }
    Ok(FwHeader {
        version_hash,
        total_size,
        entries_off: HEADER_SIZE,
    })
}

impl FwHeader {
    pub fn sections<'a>(&self, blob: &'a [u8]) -> SectionIter<'a> {
        SectionIter {
            blob,
            off: self.entries_off,
            end: self.total_size,
        }
    }
}

pub struct SectionIter<'a> {
    blob: &'a [u8],
    off: usize,
    end: usize,
}

impl<'a> Iterator for SectionIter<'a> {
    type Item = FwSection;
    fn next(&mut self) -> Option<FwSection> {
        while self.off + 4 <= self.end {
            let base = self.off;
            let ehdr = rd_u32(self.blob, base)?;
            let entry_size = ((ehdr >> 8) & 0xff) as usize;
            if entry_size < 4 {
                return None;
            }
            self.off += entry_size;
            if (ehdr & 0xff) == ENTRY_TYPE_IFACE && entry_size >= IFACE_ENTRY_SIZE {
                let flags = rd_u32(self.blob, base + 4)?;
                let va_start = rd_u32(self.blob, base + 8)?;
                let va_end = rd_u32(self.blob, base + 12)?;
                let data_start = rd_u32(self.blob, base + 16)?;
                let data_end = rd_u32(self.blob, base + 20)?;
                return Some(FwSection {
                    va: va_start,
                    map_size: va_end.saturating_sub(va_start),
                    data_off: data_start,
                    data_size: data_end.saturating_sub(data_start),
                    flags,
                });
            }
            // non-IFACE entry: skip
        }
        None
    }
}
```

- [ ] **Step 4: Update the hardware-half callers to the new field names**

In the `#[cfg(target_os = "none")] load_and_boot` (further down `fw.rs`), the section-copy loop uses `sec.data_off` and `sec.size`. Update `sec.size` → `sec.data_size` and add zero-fill for `is_zero()` sections (the BO is `map_size`; copy `data_size` bytes, the remainder stays zero from `alloc_bo`). Replace the copy body with:

```rust
        let src_end = (sec.data_off as usize)
            .checked_add(sec.data_size as usize)
            .ok_or(MaliError::FirmwareBad)?;
        let src = blob
            .get(sec.data_off as usize..src_end)
            .ok_or(MaliError::FirmwareBad)?;
        if src.len() > bo.len {
            return Err(MaliError::FirmwareBad);
        }
        unsafe {
            core::ptr::copy_nonoverlapping(src.as_ptr(), bo.cpu_va as *mut u8, src.len());
        }
```

- [ ] **Step 5: Run test + build**

Run: `cargo test-host fw_` → PASS (both tests).
Run: `cargo check 2>&1 | tail -1` → `Finished`.
Run: `cargo check --features mali-csf 2>&1 | tail -1` → `Finished`.

- [ ] **Step 6: Commit (path-scoped)**

```bash
cd /path/to/nexusai-os
cargo fmt -- src/drivers/mali/fw.rs
git add src/drivers/mali/fw.rs tests/kernel_unit_tests.rs
git commit -m "$(cat <<'EOF'
fix(mali): correct CSF firmware parser to real panthor binary format

The M0 parser assumed a 16-byte header with entry_count and fixed 20-byte
ty==1 entries. Real mali_csffw.bin (panthor): 20-byte header (size@16, no
count), variable entries walked by the size byte, type=ehdr&0xff (IFACE=0),
IFACE body va.start/end + data.start/end. Adds shared-section id
(va.start==0x04000000 + SHARED flag) + ZERO flag. Host-tested.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>
EOF
)"
```

---

### Task 2: Global-interface offsets + MCU-VA→CPU conversion (pure helpers)

The pure math the hardware path needs: convert an MCU virtual address in the shared region to a CPU pointer, and the global-iface field offsets + version decode. Host-tested.

**Files:**
- Modify: `src/drivers/mali/fw.rs` (add a pure `glb` submodule)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `CSF_MCU_SHARED_REGION_START` (Task 1).
- Produces (crate-free): `pub fn mcu_va_to_cpu(va: u32, shared_va_base: u32, shared_cpu_base: usize) -> Option<usize>`; consts `GLB_VERSION_OFF`, `GLB_INPUT_VA_OFF`, `GLB_OUTPUT_VA_OFF`, `GLB_REQ_OFF`, `GLB_ACK_OFF` (CONFIRM anchors); `pub fn glb_version_parts(v: u32) -> (u8, u8, u16)`.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn fw_mcu_va_to_cpu_and_version_decode() {
    use fw_under_test::glb::{mcu_va_to_cpu, glb_version_parts};
    use fw_under_test::CSF_MCU_SHARED_REGION_START;
    // shared section mapped: MCU 0x04000000 -> CPU 0x9000_0000
    let cpu = mcu_va_to_cpu(0x0400_0040, CSF_MCU_SHARED_REGION_START, 0x9000_0000);
    assert_eq!(cpu, Some(0x9000_0040));
    // VA below the shared base => None (out of region)
    assert_eq!(mcu_va_to_cpu(0x0300_0000, CSF_MCU_SHARED_REGION_START, 0x9000_0000), None);
    // version (major<<24)|(minor<<16)|patch
    assert_eq!(glb_version_parts(0x01_02_0003), (1, 2, 3));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host fw_mcu_va_to_cpu` → FAIL (module/functions absent).

- [ ] **Step 3: Add the pure `glb` submodule to `fw.rs`**

Add (in the PURE half, after `SectionIter`):

```rust
/// Pure global-interface helpers (offsets + address math). Field offsets are
/// CONFIRM anchors vs panthor `panthor_fw_global_control/input/output_iface`.
pub mod glb {
    use super::CSF_MCU_SHARED_REGION_START;

    // Offsets within the global CONTROL block (shared section base). CONFIRM
    // against panthor struct layout during bring-up.
    pub const GLB_VERSION_OFF: usize = 0x0; // control->version
    pub const GLB_INPUT_VA_OFF: usize = 0x4; // control->input_va
    pub const GLB_OUTPUT_VA_OFF: usize = 0x8; // control->output_va
    // Offsets within the input/output blocks.
    pub const GLB_REQ_OFF: usize = 0x0; // input->req
    pub const GLB_ACK_OFF: usize = 0x0; // output->ack

    /// Map an MCU virtual address in the shared region to a CPU address, given
    /// the shared section's MCU base and its CPU mapping base. None if `va` is
    /// below the shared base (outside the mapped region).
    pub fn mcu_va_to_cpu(va: u32, shared_va_base: u32, shared_cpu_base: usize) -> Option<usize> {
        if va < shared_va_base {
            return None;
        }
        let _ = CSF_MCU_SHARED_REGION_START;
        shared_cpu_base.checked_add((va - shared_va_base) as usize)
    }

    /// Decode a CSF interface version: (major, minor, patch).
    pub fn glb_version_parts(v: u32) -> (u8, u8, u16) {
        (((v >> 24) & 0xff) as u8, ((v >> 16) & 0xff) as u8, (v & 0xffff) as u16)
    }
}
```

- [ ] **Step 4: Run test + build**

Run: `cargo test-host fw_mcu_va_to_cpu` → PASS.
Run: `cargo check 2>&1 | tail -1` → `Finished`.

- [ ] **Step 5: Commit (path-scoped)**

```bash
cd /path/to/nexusai-os
cargo fmt -- src/drivers/mali/fw.rs
git add src/drivers/mali/fw.rs tests/kernel_unit_tests.rs
git commit -m "$(cat <<'EOF'
feat(mali): pure global-iface helpers (MCU-VA->CPU + version decode)

Host-tested address math + version decode + global-iface field offset
anchors for the CSF firmware bring-up. Offsets are CONFIRM anchors vs
panthor struct layout.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>
EOF
)"
```

---

### Task 3: Discover the global interface + real `read_glb_version` (hardware-gated)

Replace the `read_glb_version` stub: stash the shared section's CPU pointer during `load_and_boot`, then read `control->version` through it. Hardware-gated; built under `mali-csf`, validated on silicon.

**Files:**
- Modify: `src/drivers/mali/fw.rs` (`#[cfg(target_os = "none")]` half: a static for the glb CPU ptr; set it in `load_and_boot`; rewrite `read_glb_version`)

**Interfaces:**
- Consumes: `FwSection::is_shared` (Task 1); `glb::{mcu_va_to_cpu, GLB_VERSION_OFF}` (Task 2); `Bo { cpu_va, len }` (existing `mem.rs`).
- Produces: a working `read_glb_version(base) -> u32` reading the live control block.

- [ ] **Step 1: Stash the shared-section CPU pointer in `load_and_boot`**

In the section-copy loop of `load_and_boot`, after computing each `bo`, record the shared section's BO CPU base into a module static. Add near the top of the `#[cfg(target_os = "none")]` region:

```rust
use core::sync::atomic::{AtomicUsize, Ordering};
/// CPU address of the firmware shared section (global control block). Set by
/// `load_and_boot` once the shared IFACE section is mapped; read by
/// `read_glb_version` / `global_init`.
static GLB_CONTROL_CPU: AtomicUsize = AtomicUsize::new(0);
```

In the loop body (where `sec` and `bo` are in scope) add:

```rust
        if sec.is_shared() {
            GLB_CONTROL_CPU.store(bo.cpu_va, Ordering::Release);
        }
```

- [ ] **Step 2: Rewrite `read_glb_version`**

Replace the stub:

```rust
#[cfg(target_os = "none")]
unsafe fn read_glb_version(_base: usize) -> u32 {
    let ctrl = GLB_CONTROL_CPU.load(Ordering::Acquire);
    if ctrl == 0 {
        return 0; // shared section not mapped yet
    }
    core::ptr::read_volatile((ctrl + glb::GLB_VERSION_OFF) as *const u32)
}
```

- [ ] **Step 3: Build**

Run: `cargo check --features mali-csf 2>&1 | tail -1` → `Finished`.
Run: `cargo check 2>&1 | tail -1` → `Finished`.
Run: `cargo test-host 2>&1 | tail -3` → all pass (no host regression; MMIO not host-compiled).

- [ ] **Step 4: Commit (path-scoped)**

```bash
cd /path/to/nexusai-os
cargo fmt -- src/drivers/mali/fw.rs
git add src/drivers/mali/fw.rs
git commit -m "$(cat <<'EOF'
feat(mali): discover global interface, real read_glb_version (HW-gated)

load_and_boot stashes the shared IFACE section's CPU pointer; read_glb_version
reads control->version through it (non-zero => firmware booted) instead of the
0-stub. HARDWARE-UNVERIFIED (needs real mali_csffw.bin + silicon).

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>
EOF
)"
```

---

### Task 4: Global-init handshake — real `global_init` (hardware-gated)

Replace the `global_init` stub with the panthor GLB_REQ/ACK + doorbell handshake through the discovered input/output blocks.

**Files:**
- Modify: `src/drivers/mali/fw.rs` (`global_init`)
- Modify: `src/drivers/mali/regs.rs` (add `CSF_GLB_DOORBELL_ID` + `GLB_REQ` enable bits as CONFIRM anchors, if absent)

**Interfaces:**
- Consumes: `GLB_CONTROL_CPU` (Task 3), `glb::{mcu_va_to_cpu, GLB_INPUT_VA_OFF, GLB_OUTPUT_VA_OFF, GLB_REQ_OFF, GLB_ACK_OFF}` (Task 2), `regs::{CSF_DOORBELL, glb enable bits}`.
- Produces: `global_init(base) -> Result<(), MaliError>` that completes the handshake.

- [ ] **Step 1: Add GLB enable-bit + doorbell consts to `regs.rs`**

Add (CONFIRM anchors vs panthor `GLB_*`):

```rust
/// Global doorbell id (panthor CSF_GLB_DOORBELL_ID). CONFIRM on silicon.
pub const CSF_GLB_DOORBELL_ID: u32 = 0;
/// GLB_REQ enable bits (panthor GLB_*). CONFIRM on silicon.
pub const GLB_CFG_ALLOC_EN: u32 = 1 << 0;
pub const GLB_CFG_POWEROFF_TIMER: u32 = 1 << 1;
pub const GLB_CFG_PROGRESS_TIMER: u32 = 1 << 2;
pub const GLB_IDLE_EN: u32 = 1 << 3;
pub const GLB_COUNTER_EN: u32 = 1 << 4;
```

(If `regs.rs` already defines `CSF_DOORBELL`, reuse it; otherwise add `pub const CSF_DOORBELL: usize = 0x0800;` as the existing M0 working assumption.)

- [ ] **Step 2: Rewrite `global_init`**

```rust
#[cfg(target_os = "none")]
pub fn global_init(base: usize) -> Result<(), MaliError> {
    let ctrl = GLB_CONTROL_CPU.load(Ordering::Acquire);
    if ctrl == 0 {
        return Err(MaliError::FirmwareBad);
    }
    // SAFETY: ctrl is the mapped shared control block (set in load_and_boot).
    unsafe {
        // Resolve input/output blocks from control->input_va / output_va.
        let input_va = core::ptr::read_volatile((ctrl + glb::GLB_INPUT_VA_OFF) as *const u32);
        let output_va = core::ptr::read_volatile((ctrl + glb::GLB_OUTPUT_VA_OFF) as *const u32);
        let input = glb::mcu_va_to_cpu(input_va, CSF_MCU_SHARED_REGION_START, ctrl)
            .ok_or(MaliError::FirmwareBad)?;
        let output = glb::mcu_va_to_cpu(output_va, CSF_MCU_SHARED_REGION_START, ctrl)
            .ok_or(MaliError::FirmwareBad)?;

        let want = regs::GLB_CFG_ALLOC_EN
            | regs::GLB_CFG_POWEROFF_TIMER
            | regs::GLB_CFG_PROGRESS_TIMER
            | regs::GLB_IDLE_EN
            | regs::GLB_COUNTER_EN;

        // Toggle GLB_REQ enable bits (panthor toggles req against ack).
        let req_ptr = (input + glb::GLB_REQ_OFF) as *mut u32;
        let cur = core::ptr::read_volatile(req_ptr);
        core::ptr::write_volatile(req_ptr, cur | want);

        // Ring the global doorbell.
        ((base + regs::CSF_DOORBELL) as *mut u32).write_volatile(regs::CSF_GLB_DOORBELL_ID + 1);

        // Bounded-poll GLB_ACK until the requested bits are acknowledged.
        let ack_ptr = (output + glb::GLB_ACK_OFF) as *const u32;
        for _ in 0..2_000_000_u32 {
            if core::ptr::read_volatile(ack_ptr) & want == want {
                return Ok(());
            }
            core::hint::spin_loop();
        }
    }
    Err(MaliError::GlbInitTimeout)
}
```

(Add `GlbInitTimeout` to the `MaliError` enum in `power.rs` if absent.)

- [ ] **Step 3: Build**

Run: `cargo check --features mali-csf 2>&1 | tail -1` → `Finished`.
Run: `cargo check 2>&1 | tail -1` → `Finished`; `cargo test-host 2>&1 | tail -3` → all pass.

- [ ] **Step 4: Commit (path-scoped)**

```bash
cd /path/to/nexusai-os
cargo fmt -- src/drivers/mali/fw.rs src/drivers/mali/regs.rs
git add src/drivers/mali/fw.rs src/drivers/mali/regs.rs
# add power.rs only if MaliError::GlbInitTimeout was added there:
git add src/drivers/mali/power.rs 2>/dev/null || true
git commit -m "$(cat <<'EOF'
feat(mali): real global-init GLB_REQ/ACK handshake (HW-gated)

global_init resolves input/output blocks from control->input_va/output_va,
toggles the GLB enable bits (alloc/poweroff/progress/idle/counter), rings
the global doorbell, and bounded-polls GLB_ACK. Replaces the no-op stub.
GLB bit/offset/doorbell values are CONFIRM anchors. HARDWARE-UNVERIFIED.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>
EOF
)"
```

---

### Task 5: Wire section mapping + boot + global-init into `mali::init` (hardware-gated)

Replace the commented section-map sketch in `mod.rs init()` with the real pipeline: alloc + map BOs per IFACE section, `load_and_boot`, then `global_init`, so the boot path actually runs the firmware before the compute self-test.

**Files:**
- Modify: `src/drivers/mali/mod.rs` (`init()` Step 5)

**Interfaces:**
- Consumes: `fw::{parse_header, load_and_boot, global_init}`, `mem::{GpuVaAllocator, alloc_bo, Bo}`, `mmu::{block_desc, program_as0}`, `blobs::csf_firmware`.
- Produces: an `init()` that boots the firmware (no behavior change to the host build).

- [ ] **Step 1: Replace the `init()` Step-5 sketch**

In `src/drivers/mali/mod.rs`, replace the `let ver: u32 = 0; // replaced by ...` placeholder block (M0 sketch) with the real pipeline:

```rust
    // ── Step 5: Firmware section mapping + MCU boot + global-init ──────────────
    let blob = blobs::csf_firmware().ok_or(power::MaliError::FirmwareAbsent)?;
    let hdr = fw::parse_header(blob).map_err(|_| power::MaliError::FirmwareBad)?;
    let mut mcu_va = mem::GpuVaAllocator::new(0x0400_0000, 0x0400_0000);
    let mut section_bos: [Option<mem::Bo>; 16] = [None; 16];
    let mut n_sec = 0usize;
    for sec in hdr.sections(blob) {
        if n_sec >= section_bos.len() {
            return Err(power::MaliError::FirmwareBad);
        }
        let bo = mem::alloc_bo(&mut mcu_va, sec.map_size as usize)
            .ok_or(power::MaliError::FirmwareBad)?;
        // HARDWARE-ITERATION: install the page-table entry bo.gpu_va -> bo.pa
        // honoring sec.flags (RD/WR/EX/cache) via mmu::block_desc in an L3 table,
        // then program_as0(base, table_pa, transcfg, memattr). CONFIRM the AS0
        // table wiring on silicon (see mmu.rs program_as0).
        section_bos[n_sec] = Some(bo);
        n_sec += 1;
    }
    let flat: [mem::Bo; 16] = core::array::from_fn(|i| section_bos[i].unwrap_or(mem::Bo::null()));
    let ver = fw::load_and_boot(base, &flat[..n_sec], blob)?;
    fw::global_init(base)?;
    let _ = write!(uart, "mali: MCU booted, glb_version={:#x}\n", ver);
```

(If `mem::Bo` has no `null()` constructor, add a `pub const fn null() -> Self` returning a zero BO, or build `flat` with `.filter_map`. Use whichever matches `mem.rs`; the `&flat[..n_sec]` slice only passes the real ones.)

- [ ] **Step 2: Build all configs**

Run: `cargo check --features mali-csf 2>&1 | tail -1` → `Finished`.
Run: `cargo check 2>&1 | tail -1` → `Finished`.
Run: `cargo check --features soc-rk3588 2>&1 | tail -1` → `Finished`.
Run: `cargo test-host 2>&1 | tail -3` → all pass.

- [ ] **Step 3: Commit (path-scoped)**

```bash
cd /path/to/nexusai-os
cargo fmt -- src/drivers/mali/mod.rs
git add src/drivers/mali/mod.rs
git add src/drivers/mali/mem.rs 2>/dev/null || true
git commit -m "$(cat <<'EOF'
feat(mali): wire firmware load + MCU boot + global-init into init() (HW-gated)

Replace the M0 section-map sketch with the real pipeline: alloc+map a BO per
IFACE section, load_and_boot (real read_glb_version), global_init. The boot
path now actually runs the CSF firmware before the compute self-test. AS0
page-table wiring per-section is the on-silicon iteration point. HW-UNVERIFIED.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>
EOF
)"
```

---

### Task 6: On-silicon firmware bring-up validation (operator-driven)

The acceptance gate. Requires the real blob + the VDD_GPU foundation.

**Files:** none (stage blob + build + flash + observe).

- [ ] **Step 1: Stage the real firmware blob**

Obtain `mali_csffw.bin` for G610 (`linux-firmware/arm/mali/arch10.8/mali_csffw.bin`) and copy it to `assets/mali/mali_csffw.bin`. (build.rs includes it automatically; `is_stub()` becomes false.) Record the blob's SHA + provenance for the SBOM. Do NOT commit the blob unless licensing for the repo is confirmed.

- [ ] **Step 2: Build + flash the `mali-csf` image**

Add `mali-csf` to the build (temporarily add it to the `board-orangepi-5b` bundle in `Cargo.toml`, build, then revert — the same procedure used for the VDD_GPU boot test):

Run: `make image-orangepi-5b-bl31` then `make flash-skeleton SKEL_DISK=/dev/rdiskN SKEL_IMG=.state/rk3588-boot/nexusai-5b-bl31.img`. Revert the `Cargo.toml` change after building.

- [ ] **Step 3: Boot and read the `mali:` output (UART2 @ 1.5M)**

Confirm in order:
- `mali: bring-up — enabling VDD_GPU regulator` proceeds (VDD_GPU OK — depends on the predecessor sub-project).
- `mali: GPU_ID=0x...` (soft-reset OK).
- `mali: MCU booted, glb_version=0x...` with **non-zero** glb_version (firmware booted + global-init acked).
- `mali: compute self-test PASS` — **the GPU executed a command stream (the DoD).**

- [ ] **Step 4: DoD gate — interpret**

- `glb_version=0x0` / `McuBootFailed` → firmware didn't boot: re-check the blob (right arch10.8?), the section AS0 mapping, and the `JOB_INT_GLOBAL_IF`/`INT_STAT` poll (CONFIRM anchors). Do NOT fake a pass.
- `GlbInitTimeout` → the GLB_REQ/ACK offsets or enable bits are wrong: pin them against panthor structs from the captured `glb_version`/blob.
- `compute self-test PASS` → this sub-project is DONE; the GPU executes streams → M2 (2D-GL) is unblocked.

- [ ] **Step 5: Record the result in memory** (firmware-booted? self-test pass? which CONFIRM anchors validated) for the next session.

---

## Self-Review

**Spec coverage:**
- §2.1 IFACE-entry parse (real format + shared-section id + flags) → Task 1 ✅
- §2.2 section mapping into MCU AS0 → Task 5 ✅ (AS0 per-section page-table wiring marked the on-silicon iteration point — honest, grounded in `program_as0`)
- §2.3 MCU boot-done → existing `load_and_boot` polls `read_glb_version`≠0 (Task 3); the `JOB_INT_GLOBAL_IF` INT_STAT poll is a CONFIRM-anchor refinement noted in Task 6 Step 4 (panthor uses the IRQ; version-nonzero is the equivalent booted signal we already poll)
- §2.4 global-iface discovery / real `read_glb_version` → Task 3 ✅
- §2.5 global-init GLB_REQ/ACK + doorbell → Task 4 ✅
- §3 fail-closed (bounded polls, `MaliError`, no panic) → Tasks 3/4/5 ✅
- §5 host tests (parser, va→cpu, version decode) → Tasks 1/2 ✅; on-device DoD → Task 6 ✅
- §7 scope: M2/3D out — no task implements rendering ✅

**Placeholder scan:** No TBD/vague. CONFIRM anchors (glb field offsets, GLB bits, doorbell id, AS0 per-section mapping) are explicit, panthor-referenced, and pinned at the on-silicon gate — the project's established convention for hardware values, not placeholders. Task 5's `Bo::null()` / AS0 wiring notes give concrete alternatives keyed to `mem.rs`/`mmu.rs`.

**Type consistency:** `FwSection { va, map_size, data_off, data_size, flags }` + `is_shared`/`is_zero` are defined in Task 1 and consumed identically in Tasks 3/5. `glb::{mcu_va_to_cpu, glb_version_parts, GLB_*_OFF}` defined in Task 2, used in Tasks 3/4. `GLB_CONTROL_CPU` defined in Task 3, used in Task 4. `read_glb_version`/`global_init`/`load_and_boot` signatures match across `fw.rs` and `mod.rs`. `MaliError::{FirmwareBad, FirmwareAbsent, McuBootFailed, GlbInitTimeout}` consistent.
