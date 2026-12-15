# Mali-G610 Fixed Scanout Clear Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the Mali-G610 clear the live VOP2 framebuffer at physical `0xE0000000` without a CPU full-frame fill or plane flip.

**Architecture:** Represent the reserved scanout range as a non-owning Mali BO, assign it a GPU virtual address, and include it in the existing AS1 page-table build. Point the existing linear RT descriptor at that BO, preserve the clear-only fragment command stream, and classify success from both CS completion and changed diagnostic pixels.

**Tech Stack:** Rust `no_std`; host unit tests through `cargo test-host`; RK3588 Mali-G610 Valhall CSF; VOP2 identity-mapped scanout memory.

**Spec:** `docs/superpowers/specs/2026-06-25-mali-fixed-scanout-clear-design.md`

---

## File Structure

- `src/drivers/mali/mem.rs`: construct and validate non-owning fixed-physical BOs.
- `src/drivers/mali/graphics.rs`: target the fixed scanout BO, seed/read diagnostic pixels, and classify actual writeback.
- `src/drivers/mali/mod.rs`: remove the CPU fill, validate the live VOP2 address, and invoke the fixed-target graphics path.
- `tests/kernel_unit_tests.rs`: host tests for fixed BO validation, RT linkage, and render-result classification.

### Task 1: Non-owning fixed physical BO

**Files:**
- Modify: `src/drivers/mali/mem.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write failing fixed-BO tests**

Add:

```rust
#[test]
fn mali_fixed_bo_allocates_gpu_va_for_reserved_physical_memory() {
    let mut va = mali::mem::GpuVaAllocator::new(0x1000_0000, 0x0100_0000);
    let bo = mali::mem::fixed_phys_bo(
        &mut va,
        0xE000_0000,
        0xE000_0000,
        1920 * 2160 * 4,
    )
    .expect("aligned fixed BO");
    assert_eq!(bo.cpu_va, 0xE000_0000);
    assert_eq!(bo.pa, 0xE000_0000);
    assert_eq!(bo.gpu_va, 0x1000_0000);
    assert_eq!(bo.len, 1920 * 2160 * 4);
}

#[test]
fn mali_fixed_bo_rejects_unaligned_or_empty_ranges() {
    let mut va = mali::mem::GpuVaAllocator::new(0x1000_0000, 0x0100_0000);
    assert!(mali::mem::fixed_phys_bo(&mut va, 0xE000_0001, 0xE000_0000, 0x1000).is_none());
    assert!(mali::mem::fixed_phys_bo(&mut va, 0xE000_0000, 0xE000_0001, 0x1000).is_none());
    assert!(mali::mem::fixed_phys_bo(&mut va, 0xE000_0000, 0xE000_0000, 0).is_none());
}
```

- [ ] **Step 2: Verify RED**

Run:

```bash
cargo test-host --test kernel_unit_tests mali_fixed_bo
```

Expected: compile failure because `fixed_phys_bo` does not exist.

- [ ] **Step 3: Implement the minimal constructor**

Add to `src/drivers/mali/mem.rs`:

```rust
pub fn fixed_phys_bo(
    va_alloc: &mut GpuVaAllocator,
    cpu_va: usize,
    pa: u64,
    len: usize,
) -> Option<Bo> {
    if len == 0 || cpu_va & 0xFFF != 0 || pa & 0xFFF != 0 {
        return None;
    }
    let gpu_va = va_alloc.alloc(len as u64, 0x1000)?;
    Some(Bo {
        cpu_va,
        pa,
        gpu_va,
        len,
    })
}
```

- [ ] **Step 4: Verify GREEN**

Run:

```bash
cargo test-host --test kernel_unit_tests mali_fixed_bo
```

Expected: both fixed-BO tests pass.

- [ ] **Step 5: Commit**

```bash
git add src/drivers/mali/mem.rs tests/kernel_unit_tests.rs
git commit -m "feat(mali): map reserved physical memory as a GPU BO"
```

### Task 2: Pure fixed-target validation and render-result classification

**Files:**
- Modify: `src/drivers/mali/graphics.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write failing validation tests**

Add:

```rust
#[test]
fn mali_scanout_surface_size_accepts_reserved_window() {
    assert_eq!(
        mali_graphics::scanout_surface_bytes(1920, 2160, 1920 * 4),
        Some(1920 * 2160 * 4)
    );
}

#[test]
fn mali_scanout_surface_size_rejects_invalid_or_oversized_geometry() {
    assert_eq!(mali_graphics::scanout_surface_bytes(0, 2160, 7680), None);
    assert_eq!(mali_graphics::scanout_surface_bytes(1920, 0, 7680), None);
    assert_eq!(mali_graphics::scanout_surface_bytes(1920, 2160, 0), None);
    assert_eq!(
        mali_graphics::scanout_surface_bytes(65535, 65535, u32::MAX),
        None
    );
}

#[test]
fn mali_clear_result_requires_both_probe_pixels_to_change() {
    assert!(!mali_graphics::clear_pixels_match(0xA5A5_A5A5, 0x5A5A_5A5A, 0x00FF_0000));
    assert!(!mali_graphics::clear_pixels_match(0x00FF_0000, 0x5A5A_5A5A, 0x00FF_0000));
    assert!(mali_graphics::clear_pixels_match(0x00FF_0000, 0x00FF_0000, 0x00FF_0000));
}
```

- [ ] **Step 2: Verify RED**

Run:

```bash
cargo test-host --test kernel_unit_tests mali_scanout_surface_size
cargo test-host --test kernel_unit_tests mali_clear_result
```

Expected: compile failure for the missing helpers.

- [ ] **Step 3: Implement pure helpers**

Add near the pure descriptor code:

```rust
pub const SCANOUT_WINDOW_BYTES: usize = 0x1000_0000;

pub fn scanout_surface_bytes(width: u16, height: u16, stride_bytes: u32) -> Option<usize> {
    if width == 0 || height == 0 || stride_bytes == 0 {
        return None;
    }
    let min_stride = (width as usize).checked_mul(4)?;
    let stride = stride_bytes as usize;
    if stride < min_stride {
        return None;
    }
    let bytes = stride.checked_mul(height as usize)?;
    (bytes <= SCANOUT_WINDOW_BYTES).then_some(bytes)
}

pub fn clear_pixels_match(first: u32, center: u32, expected: u32) -> bool {
    first == expected && center == expected
}
```

- [ ] **Step 4: Verify GREEN**

Run:

```bash
cargo test-host --test kernel_unit_tests mali_scanout_surface_size
cargo test-host --test kernel_unit_tests mali_clear_result
```

Expected: all new tests pass.

- [ ] **Step 5: Commit**

```bash
git add src/drivers/mali/graphics.rs tests/kernel_unit_tests.rs
git commit -m "test(mali): define fixed scanout clear success criteria"
```

### Task 3: Render directly into the fixed scanout BO

**Files:**
- Modify: `src/drivers/mali/graphics.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing RT-linkage test**

Add:

```rust
#[test]
fn mali_fixed_scanout_rt_descriptor_uses_bo_gpu_va() {
    let bo = mali::mem::Bo {
        cpu_va: 0xE000_0000,
        pa: 0xE000_0000,
        gpu_va: 0x1000_0000,
        len: 0x0100_0000,
    };
    let mut out = [0u8; mali_graphics::RT_DESC_SIZE];
    mali_graphics::pack_scanout_render_target(&bo, 7680, 0x0100_0000, 0x00FF_0000, &mut out);
    assert_eq!(
        u64::from_le_bytes(out[32..40].try_into().unwrap()),
        0x1000_0000
    );
}
```

- [ ] **Step 2: Verify RED**

Run:

```bash
cargo test-host --test kernel_unit_tests mali_fixed_scanout_rt_descriptor
```

Expected: compile failure because `pack_scanout_render_target` does not exist.

- [ ] **Step 3: Add the RT wrapper**

Add:

```rust
pub fn pack_scanout_render_target(
    scanout_bo: &super::mem::Bo,
    row_stride_bytes: u32,
    surface_stride_bytes: u32,
    clear_color: u32,
    out: &mut [u8],
) {
    pack_render_target(
        &RtDesc {
            surface_gpu_va: scanout_bo.gpu_va,
            row_stride_bytes,
            surface_stride_bytes,
            clear_color,
        },
        out,
    );
}
```

- [ ] **Step 4: Verify GREEN**

Run:

```bash
cargo test-host --test kernel_unit_tests mali_fixed_scanout_rt_descriptor
```

Expected: test passes.

- [ ] **Step 5: Replace the allocated RT in `clear_to_color`**

Change the signature to accept `scanout_pa: u64`. Compute `surf_bytes` through
`scanout_surface_bytes`, create the target using:

```rust
let rt_bo = mem::fixed_phys_bo(
    va,
    scanout_pa as usize,
    scanout_pa,
    surf_bytes,
)
.ok_or(MaliError::FirmwareBad)?;
```

Use `pack_scanout_render_target` instead of constructing `RtDesc` inline.
Retain `rt_bo` in the `bos` array so `map_bos` maps every page to the fixed
physical range.

- [ ] **Step 6: Add sentinel diagnostics**

Before submission:

```rust
const SENTINEL_FIRST: u32 = 0xA5A5_A5A5;
const SENTINEL_CENTER: u32 = 0x5A5A_5A5A;
let center_pixel = (height as usize / 2) * (stride_bytes as usize / 4)
    + width as usize / 2;
unsafe {
    (rt_bo.cpu_va as *mut u32).write_volatile(SENTINEL_FIRST);
    (rt_bo.cpu_va as *mut u32)
        .add(center_pixel)
        .write_volatile(SENTINEL_CENTER);
}
crate::arch::aarch64::flush_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + 64);
crate::arch::aarch64::flush_data_cache_range(
    rt_bo.cpu_va + center_pixel * 4,
    rt_bo.cpu_va + center_pixel * 4 + 64,
);
```

After completion, invalidate the complete target, read both probes, log them,
and return `CsTimeout` if `clear_pixels_match` is false. Return both probe values
on success for caller diagnostics.

- [ ] **Step 7: Run host and bare-metal checks**

Run:

```bash
cargo test-host --test kernel_unit_tests mali_
cargo check
```

Expected: Mali host tests pass and the bare-metal crate checks successfully.

- [ ] **Step 8: Commit**

```bash
git add src/drivers/mali/graphics.rs tests/kernel_unit_tests.rs
git commit -m "feat(mali): render clear directly into fixed scanout BO"
```

### Task 4: Remove CPU fill and require the live fixed framebuffer

**Files:**
- Modify: `src/drivers/mali/mod.rs`

- [ ] **Step 1: Remove the full-frame CPU fill**

Delete the `pixel_count` loop, its cache flush, and the
`CPU fill complete` message.

- [ ] **Step 2: Validate the live VOP2 address**

Immediately after reading `fb_pa`, require:

```rust
let expected_fb = crate::kernel::memory::VGA_MMIO_BASE;
if fb_pa != expected_fb {
    uart.write_line("mali: gpu_clear ERR — live VOP2 framebuffer is not fixed scanout");
    return false;
}
```

- [ ] **Step 3: Invoke the fixed-target clear**

Pass `fb_pa as u64` into `graphics::clear_to_color`. On success report:

```text
mali: GPU wrote fixed scanout framebuffer
```

On failure, do not claim that the display remains CPU-filled.

- [ ] **Step 4: Verify**

Run:

```bash
cargo fmt -- src/drivers/mali/mem.rs src/drivers/mali/graphics.rs src/drivers/mali/mod.rs tests/kernel_unit_tests.rs
cargo test-host --test kernel_unit_tests mali_
cargo check
git diff --check
```

Expected: all commands succeed.

- [ ] **Step 5: Commit**

```bash
git add src/drivers/mali/mod.rs
git commit -m "feat(mali): remove CPU fallback from GPU clear milestone"
```

### Task 5: Hardware validation

**Files:**
- No source change unless hardware evidence requires a separately reviewed patch.

- [ ] **Step 1: Build and deploy using the repository’s normal RK3588 image workflow**

- [ ] **Step 2: Run**

```text
gpu clear 0xff0000
```

- [ ] **Step 3: Verify required evidence**

Expected serial evidence:

```text
mali: vop2_fb_pa   =0x00000000E0000000
ptw rt_bo    : ... => PA=0xe0000000
mali: syncobj SIGNALLED — clear complete
mali: RT pixel[0]  =0x0000000000FF0000
mali: RT pixel[mid]=0x0000000000FF0000
mali: GPU wrote fixed scanout framebuffer
```

Expected display result: solid red without any `CPU fill complete` message and
without changing the VOP2 plane address.

- [ ] **Step 4: If completion occurs but probes remain sentinels**

Capture the complete serial trace and stop. The next investigation is FBD/RT
clear-writeback semantics or `RUN_FULLSCREEN`; do not add IDVS without that
evidence.
