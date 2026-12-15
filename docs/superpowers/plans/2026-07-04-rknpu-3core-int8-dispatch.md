# RKNPU 3-Core INT8 Dispatch Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add fallback-safe 3-core row-slice dispatch for RK3588 INT8 LLM matvecs.

**Architecture:** Keep the existing single-core INT8 path as the compatibility path. Add a pure slice planner, then a grouped submit primitive that strobes all selected RKNPU cores before polling completion, then call it from `rknpu_run_llm_int8_matvec` only when all planned slices are valid.

**Tech Stack:** Rust `no_std`, RK3588 RKNPU2 MMIO, existing `RKNPU2_MATVEC_BLOBS`, existing host tests in `tests/kernel_unit_tests.rs`.

## Global Constraints

- Keep existing CPU fallback behavior unchanged.
- Do not change model numerics beyond existing INT8 offload behavior.
- Do not change IRQ completion or polling behavior.
- Do not require INT4/mode-11 blob coverage.
- Preserve `npu bench-matvec 2048 2048 64` as the primary hardware baseline.
- Do not touch unrelated dirty `.claude/worktrees/*` files.

---

## File Structure

- `src/drivers/rknpu/int8_plan.rs`: pure 3-core slice planning types and function, importable by host tests without MMIO dependencies.
- `src/drivers/rknpu/mod.rs`: expose the pure planner module.
- `src/drivers/npu.rs`: allocate per-core regcmd scratch, convert bundled blobs into planner shapes, and call the grouped submit helper.
- `src/drivers/rknpu/job.rs`: add grouped multi-core submit/wait while keeping `submit_and_wait` callable for existing paths.
- `tests/kernel_unit_tests.rs`: mirror and test the planner rules with representative blob tables.

---

### Task 1: Add 3-Core Slice Planning Tests and Helper

**Files:**
- Create: `src/drivers/rknpu/int8_plan.rs`
- Modify: `src/drivers/rknpu/mod.rs`
- Modify: `tests/kernel_unit_tests.rs`
- Modify: `src/drivers/npu.rs`

**Interfaces:**
- Produces: `rknpu::int8_plan::Int8CoreSlice { core, row_start, rows, weight_offset_bytes, output_offset_bytes, blob_index }`
- Produces: `rknpu::int8_plan::Int8BlobShape { rows, cols, row_bytes, mode }`
- Produces: `rknpu::int8_plan::plan_3core_slices(rows, cols, row_bytes, blobs, int8_mode, max_single_task_rows) -> Option<[Int8CoreSlice; 3]>`
- Consumes: existing `RknpuRegcmdBlob`, `RKNPU2_INT8_MODE`, `RKNPU2_SINGLE_TASK_MAX_ROWS`

- [ ] **Step 1: Write the failing host tests**

Add this import near the top of the existing `rknpu_int8_lookup_tests` module in `tests/kernel_unit_tests.rs`:

```rust
#[path = "../src/drivers/rknpu/int8_plan.rs"]
mod int8_plan;
use int8_plan::{plan_3core_slices, Int8BlobShape, Int8CoreSlice};
```

Add these tests after `int8_chunked_dispatch_serves_tall_shapes_via_chunk_blobs`:

```rust
fn shape(rows: u32, cols: u32, row_bytes: u32, mode: u32) -> Int8BlobShape {
    Int8BlobShape {
        rows,
        cols,
        row_bytes,
        mode,
    }
}

#[test]
fn int8_3core_planner_splits_exact_6144x2048_into_three_2048_row_jobs() {
    let blobs = &[shape(2048, 2048, 2048, 2)];
    let slices =
        plan_3core_slices(6144, 2048, 2048, blobs, RKNPU2_INT8_MODE, RKNPU2_SINGLE_TASK_MAX_ROWS)
            .unwrap();
    assert_eq!(
        slices,
        [
            Int8CoreSlice {
                core: 0,
                row_start: 0,
                rows: 2048,
                weight_offset_bytes: 0,
                output_offset_bytes: 0,
                blob_index: 0,
            },
            Int8CoreSlice {
                core: 1,
                row_start: 2048,
                rows: 2048,
                weight_offset_bytes: 2048 * 2048,
                output_offset_bytes: 2048 * 4,
                blob_index: 0,
            },
            Int8CoreSlice {
                core: 2,
                row_start: 4096,
                rows: 2048,
                weight_offset_bytes: 4096 * 2048,
                output_offset_bytes: 4096 * 4,
                blob_index: 0,
            },
        ]
    );
}

#[test]
fn int8_3core_planner_rejects_rows_without_exact_per_core_blob() {
    let blobs = &[shape(2048, 2048, 2048, 2)];
    assert!(
        plan_3core_slices(5632, 2048, 2048, blobs, RKNPU2_INT8_MODE, RKNPU2_SINGLE_TASK_MAX_ROWS)
            .is_none()
    );
    assert!(
        plan_3core_slices(4096, 2048, 2048, blobs, RKNPU2_INT8_MODE, RKNPU2_SINGLE_TASK_MAX_ROWS)
            .is_none()
    );
    assert!(
        plan_3core_slices(6144, 2048, 1024, blobs, RKNPU2_INT8_MODE, RKNPU2_SINGLE_TASK_MAX_ROWS)
            .is_none()
    );
}
```

- [ ] **Step 2: Run the tests and verify they fail**

Run:

```bash
cargo test --test kernel_unit_tests int8_3core_planner -- --nocapture
```

Expected: FAIL with an error that `../src/drivers/rknpu/int8_plan.rs` cannot be read, because the production planner module does not exist yet. If the command cannot compile the whole test target due unrelated existing host-test issues, record the first unrelated compile error and run the narrower command after resolving only issues caused by this task.

- [ ] **Step 3: Add the production planner**

Create `src/drivers/rknpu/int8_plan.rs`:

```rust
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Int8BlobShape {
    pub rows: u32,
    pub cols: u32,
    pub row_bytes: u32,
    pub mode: u32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Int8CoreSlice {
    pub core: usize,
    pub row_start: usize,
    pub rows: usize,
    pub weight_offset_bytes: usize,
    pub output_offset_bytes: usize,
    pub blob_index: usize,
}

pub fn plan_3core_slices(
    rows: usize,
    cols: usize,
    row_bytes: usize,
    blobs: &[Int8BlobShape],
    int8_mode: u32,
    max_single_task_rows: usize,
) -> Option<[Int8CoreSlice; 3]> {
    if rows == 0 || cols == 0 || row_bytes == 0 || rows % 96 != 0 {
        return None;
    }
    let slice_rows = rows / 3;
    if slice_rows == 0 || slice_rows % 32 != 0 || slice_rows > max_single_task_rows {
        return None;
    }
    let (blob_index, _) = blobs.iter().enumerate().find(|(_, b)| {
        b.mode == int8_mode
            && b.rows as usize == slice_rows
            && b.cols as usize == cols
            && b.row_bytes as usize == row_bytes
    })?;
    Some([
        Int8CoreSlice {
            core: 0,
            row_start: 0,
            rows: slice_rows,
            weight_offset_bytes: 0,
            output_offset_bytes: 0,
            blob_index,
        },
        Int8CoreSlice {
            core: 1,
            row_start: slice_rows,
            rows: slice_rows,
            weight_offset_bytes: slice_rows.checked_mul(row_bytes)?,
            output_offset_bytes: slice_rows.checked_mul(4)?,
            blob_index,
        },
        Int8CoreSlice {
            core: 2,
            row_start: slice_rows.checked_mul(2)?,
            rows: slice_rows,
            weight_offset_bytes: slice_rows.checked_mul(2)?.checked_mul(row_bytes)?,
            output_offset_bytes: slice_rows.checked_mul(2)?.checked_mul(4)?,
            blob_index,
        },
    ])
}
```

In `src/drivers/rknpu/mod.rs`, add:

```rust
pub mod int8_plan;
```

- [ ] **Step 4: Run the tests and verify they pass**

Run:

```bash
cargo test --test kernel_unit_tests int8_3core_planner -- --nocapture
```

Expected: PASS for the new planner tests.

- [ ] **Step 5: Commit**

```bash
git add src/drivers/rknpu/int8_plan.rs src/drivers/rknpu/mod.rs tests/kernel_unit_tests.rs
git commit -m "Add RKNPU INT8 3-core slice planner"
```

---

### Task 2: Add Grouped RKNPU Core Submit

**Files:**
- Modify: `src/drivers/rknpu/job.rs`

**Interfaces:**
- Consumes: `regs::{PC_CORE_ENABLE0, PC_CORE_ENABLE1, PC_DATA_ADDR, PC_DATA_AMOUNT, INT_MASK, INT_CLEAR, PC_TASK_CONTROL, PC_DMA_BASE_ADDR, PC_OP_EN, DPU_DONE_MASK}`
- Produces: `submit_group_and_wait(jobs: &[CoreSubmitJob<'_>]) -> Result<(), ()>`
- Produces: `CoreSubmitJob { core, base, regcmd, regcmd_pa, input_pa }`

- [ ] **Step 1: Write the characterization host test for pure register amount math**

If `tests/kernel_unit_tests.rs` already has a test for `PC_DATA_AMOUNT`, extend it with this case. Otherwise add a small pure helper in the RKNPU test section:

```rust
fn pc_data_amount_for_regcmd_len(regcmd_len: usize) -> u32 {
    let regcfg_amount: u32 = ((regcmd_len / 8) as u32).saturating_sub(8);
    let pc_data_amount_scale: u32 = 2;
    (regcfg_amount + 4 + pc_data_amount_scale - 1) / pc_data_amount_scale - 1
}

#[test]
fn pc_data_amount_for_896_byte_int8_blob_is_53() {
    assert_eq!(pc_data_amount_for_regcmd_len(896), 53);
}
```

- [ ] **Step 2: Run the test and verify it passes before refactor**

Run:

```bash
cargo test --test kernel_unit_tests pc_data_amount_for_896_byte_int8_blob_is_53 -- --nocapture
```

Expected: PASS. This pins the math before moving it into a shared helper.

- [ ] **Step 3: Add grouped submit types and helpers**

In `src/drivers/rknpu/job.rs`, replace the single mailbox with core-aware state and add grouped submit support. Keep `submit_and_wait` as a wrapper.

Add near the top:

```rust
use crate::kernel::memory;

const MAX_RKNPU_CORES: usize = 3;

static MAILBOX_BUSY: [AtomicBool; MAX_RKNPU_CORES] = [
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
];

pub struct CoreSubmitJob<'a> {
    pub core: usize,
    pub base: usize,
    pub regcmd: &'a [u8],
    pub regcmd_pa: u32,
    pub input_pa: u32,
}

struct ClaimedCores {
    claimed: [bool; MAX_RKNPU_CORES],
}

impl Drop for ClaimedCores {
    fn drop(&mut self) {
        for core in 0..MAX_RKNPU_CORES {
            if self.claimed[core] {
                MAILBOX_BUSY[core].store(false, Ordering::Release);
            }
        }
    }
}
```

Replace `force_mmu_bypass_if_paging()` with a per-core version:

```rust
fn force_mmu_bypass_for_core(core: usize) {
    let mut mask = 0u32;
    if core >= memory::RK3588_NPU_CORE_MMU_BANKS.len() {
        LAST_MMU_PAGING_MASK.store(0, Ordering::Relaxed);
        return;
    }
    for (i, &bank) in memory::RK3588_NPU_CORE_MMU_BANKS[core].iter().enumerate() {
        unsafe {
            let status = ((bank + 0x04) as *const u32).read_volatile();
            if status & 0x1 != 0 {
                mask |= 1 << i;
            }
            ((bank + 0x08) as *mut u32).write_volatile(3);
            ((bank + 0x08) as *mut u32).write_volatile(1);
        }
    }
    LAST_MMU_PAGING_MASK.store(mask, Ordering::Relaxed);
}
```

Add pure helpers:

```rust
fn claim_cores(jobs: &[CoreSubmitJob<'_>]) -> Result<ClaimedCores, ()> {
    let mut claimed = [false; MAX_RKNPU_CORES];
    for job in jobs {
        if job.core >= MAX_RKNPU_CORES || job.regcmd.is_empty() {
            return Err(());
        }
        if claimed[job.core] {
            return Err(());
        }
        if MAILBOX_BUSY[job.core]
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(());
        }
        claimed[job.core] = true;
    }
    Ok(ClaimedCores { claimed })
}

fn pc_data_amount(regcmd: &[u8]) -> u32 {
    let pc_data_amount_scale: u32 = 2;
    let regcfg_amount: u32 = ((regcmd.len() / 8) as u32).saturating_sub(8);
    (regcfg_amount + regs::PC_DATA_EXTRA_AMOUNT + pc_data_amount_scale - 1)
        / pc_data_amount_scale
        - 1
}

unsafe fn program_core(base: usize, regcmd: &[u8], regcmd_pa: u32) {
    let task_number: u32 = 1;
    let task_pp_en: u32 = 1;
    let pc_task_control = ((0x6 | task_pp_en) << regs::PC_TASK_NUMBER_BITS) | task_number;
    write32(base + regs::PC_CORE_ENABLE0, regs::PC_CORE_ENABLE_VAL);
    write32(base + regs::PC_CORE_ENABLE1, regs::PC_CORE_ENABLE_VAL);
    write32(base + regs::PC_DATA_ADDR, regcmd_pa);
    write32(base + regs::PC_DATA_AMOUNT, pc_data_amount(regcmd));
    write32(base + regs::INT_MASK, regs::DPU_DONE_MASK);
    write32(base + regs::INT_CLEAR, regs::INT_CLEAR_ALL);
    write32(base + regs::PC_TASK_CONTROL, pc_task_control);
    write32(base + regs::PC_DMA_BASE_ADDR, 0);
}

unsafe fn strobe_core(base: usize) {
    write32(base + regs::PC_OP_EN, 0x1);
    write32(base + regs::PC_OP_EN, 0x0);
}
```

Add grouped submit:

```rust
pub fn submit_group_and_wait(jobs: &[CoreSubmitJob<'_>]) -> Result<(), ()> {
    if jobs.is_empty() || jobs.len() > MAX_RKNPU_CORES {
        return Err(());
    }
    let _claims = claim_cores(jobs)?;
    LAST_SUBMIT_USED_LEGACY.store(0, Ordering::Relaxed);
    for job in jobs {
        let _ = job.input_pa;
        force_mmu_bypass_for_core(job.core);
        irq::arm_completion_wait();
        unsafe {
            program_core(job.base, job.regcmd, job.regcmd_pa);
        }
    }
    unsafe {
        for job in jobs {
            strobe_core(job.base);
        }
    }
    const POLL_BUDGET: usize = 2_000_000;
    let mut done = [false; MAX_RKNPU_CORES];
    for _ in 0..POLL_BUDGET {
        let mut all_done = true;
        for job in jobs {
            if done[job.core] {
                continue;
            }
            let status = unsafe { ((job.base + regs::INT_STATUS) as *const u32).read_volatile() };
            if status & regs::DPU_DONE_MASK != 0 {
                done[job.core] = true;
                unsafe {
                    write32(job.base + regs::INT_CLEAR, regs::INT_CLEAR_ALL);
                }
            } else {
                all_done = false;
            }
        }
        if all_done {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(())
}
```

Update `submit_and_wait` to call `submit_group_and_wait` for one job and return a DPU-done status:

```rust
pub fn submit_and_wait(
    base: usize,
    regcmd: &[u8],
    regcmd_pa: u32,
    input_pa: u32,
    max_wait_iters: usize,
) -> Result<u32, ()> {
    let _ = max_wait_iters;
    submit_group_and_wait(&[CoreSubmitJob {
        core: 0,
        base,
        regcmd,
        regcmd_pa,
        input_pa,
    }])?;
    Ok(regs::DPU_DONE_MASK)
}
```

- [ ] **Step 4: Run formatting and unit tests**

Run:

```bash
cargo fmt --check
cargo test --test kernel_unit_tests pc_data_amount_for_896_byte_int8_blob_is_53 -- --nocapture
```

Expected: both pass.

- [ ] **Step 5: Commit**

```bash
git add src/drivers/rknpu/job.rs tests/kernel_unit_tests.rs
git commit -m "Add grouped RKNPU core submit primitive"
```

---

### Task 3: Integrate 3-Core Dispatch into INT8 Matvec

**Files:**
- Modify: `src/drivers/npu.rs`

**Interfaces:**
- Consumes: `crate::drivers::rknpu::int8_plan::{plan_3core_slices, Int8BlobShape}`
- Consumes: `crate::drivers::rknpu::job::{CoreSubmitJob, submit_group_and_wait}`
- Preserves: `rknpu_run_llm_int8_matvec(base, caps, req) -> Result<LlmOffloadMode, ()>`

- [ ] **Step 1: Add the offset-invariant host test**

Add this host test beside the planner tests in `tests/kernel_unit_tests.rs`:

```rust
#[test]
fn int8_3core_planner_maps_each_core_to_disjoint_output_offsets() {
    let blobs = &[shape(1024, 2048, 2048, 2)];
    let slices =
        plan_3core_slices(3072, 2048, 2048, blobs, RKNPU2_INT8_MODE, RKNPU2_SINGLE_TASK_MAX_ROWS)
            .unwrap();
    assert_eq!(slices[0].output_offset_bytes + slices[0].rows * 4, slices[1].output_offset_bytes);
    assert_eq!(slices[1].output_offset_bytes + slices[1].rows * 4, slices[2].output_offset_bytes);
    assert_eq!(slices[2].output_offset_bytes + slices[2].rows * 4, 3072 * 4);
}
```

- [ ] **Step 2: Run the test and verify it passes**

Run:

```bash
cargo test --test kernel_unit_tests int8_3core_planner_maps_each_core_to_disjoint_output_offsets -- --nocapture
```

Expected: PASS. This pins the offset invariant before integration.

- [ ] **Step 3: Allocate per-core regcmd scratch and call grouped submit**

In `rknpu_run_llm_int8_matvec`, after resolving `input_pa`, `weight_pa`, `output_pa`, and `scratch_pa`, attempt the 3-core path before the existing `for chunk in 0..n_chunks` loop:

```rust
let blob_shapes: alloc::vec::Vec<crate::drivers::rknpu::int8_plan::Int8BlobShape> =
    RKNPU2_MATVEC_BLOBS
        .iter()
        .map(|b| crate::drivers::rknpu::int8_plan::Int8BlobShape {
            rows: b.rows,
            cols: b.cols,
            row_bytes: b.row_bytes,
            mode: b.mode,
        })
        .collect();
let three_core = crate::drivers::rknpu::int8_plan::plan_3core_slices(
    req.rows,
    req.cols,
    req.row_bytes,
    &blob_shapes,
    RKNPU2_INT8_MODE,
    RKNPU2_SINGLE_TASK_MAX_ROWS,
);
let mut grouped_submit_failed = false;
let grouped_ok = if let Some(slices) = three_core {
    let regcmds = [
        RKNPU2_MATVEC_BLOBS[slices[0].blob_index].regcmd,
        RKNPU2_MATVEC_BLOBS[slices[1].blob_index].regcmd,
        RKNPU2_MATVEC_BLOBS[slices[2].blob_index].regcmd,
    ];
    match (
        crate::drivers::rknpu::mem::alloc_coherent(regcmds[1].len()),
        crate::drivers::rknpu::mem::alloc_coherent(regcmds[2].len()),
    ) {
        (Some(mut regcmd1), Some(mut regcmd2)) => {
            let regcmd1_buf =
                unsafe { core::slice::from_raw_parts_mut(regcmd1.va(), regcmd1.len()) };
            let regcmd2_buf =
                unsafe { core::slice::from_raw_parts_mut(regcmd2.va(), regcmd2.len()) };
            let mut bufs: [&mut [u8]; 3] = [&mut *regcmd_buf, regcmd1_buf, regcmd2_buf];
            let regcmd_pas = [scratch_pa, regcmd1.pa(), regcmd2.pa()];
            for (i, slice) in slices.iter().enumerate() {
                if regcmds[i].len() > bufs[i].len() || regcmds[i].len() < INT8_OUTPUT_ADDR_BYTE + 4 {
                    return Err(());
                }
                bufs[i][..regcmds[i].len()].copy_from_slice(regcmds[i]);
                patch_le32(bufs[i], INT8_INPUT_ADDR_BYTE, input_pa)?;
                patch_le32(
                    bufs[i],
                    INT8_WEIGHT_ADDR_BYTE,
                    weight_pa
                        .checked_add(u32::try_from(slice.weight_offset_bytes).map_err(|_| ())?)
                        .ok_or(())?,
                )?;
                patch_le32(
                    bufs[i],
                    INT8_OUTPUT_ADDR_BYTE,
                    output_pa
                        .checked_add(u32::try_from(slice.output_offset_bytes).map_err(|_| ())?)
                        .ok_or(())?,
                )?;
            }
            dma_regcmd.sync_to_device();
            regcmd1.sync_to_device();
            regcmd2.sync_to_device();
            let core_bases = crate::kernel::memory::RK3588_NPU_CORE_BASES;
            let ok = {
                let jobs = [
                    crate::drivers::rknpu::job::CoreSubmitJob {
                        core: slices[0].core,
                        base: core_bases[slices[0].core],
                        regcmd: &bufs[0][..regcmds[0].len()],
                        regcmd_pa: regcmd_pas[0],
                        input_pa,
                    },
                    crate::drivers::rknpu::job::CoreSubmitJob {
                        core: slices[1].core,
                        base: core_bases[slices[1].core],
                        regcmd: &bufs[1][..regcmds[1].len()],
                        regcmd_pa: regcmd_pas[1],
                        input_pa,
                    },
                    crate::drivers::rknpu::job::CoreSubmitJob {
                        core: slices[2].core,
                        base: core_bases[slices[2].core],
                        regcmd: &bufs[2][..regcmds[2].len()],
                        regcmd_pa: regcmd_pas[2],
                        input_pa,
                    },
                ];
                crate::drivers::rknpu::job::submit_group_and_wait(&jobs).is_ok()
            };
            if !ok {
                grouped_submit_failed = true;
            }
            ok
        }
        _ => false,
    }
} else {
    false
};
if grouped_ok {
        dma_output.sync_from_device();
        req.output_int32[..req.rows].copy_from_slice(&output_buf[..req.rows]);
        return Ok(LlmOffloadMode::Hardware);
}
if grouped_submit_failed {
    rearm_npu_reset();
}
```

Then keep the existing single-core loop exactly after this block. If the grouped path cannot plan or allocate scratch, execution reaches the current single-core behavior. If grouped submit runs and fails, re-arm reset before the single-core fallback.

- [ ] **Step 4: Run formatting and host tests**

Run:

```bash
cargo fmt --check
cargo test --test kernel_unit_tests int8_3core_planner -- --nocapture
```

Expected: PASS.

- [ ] **Step 5: Build the board image**

Run the established board build command for the current DigiCyst image:

```bash
make image-orangepi-5b-llm
```

Expected: build completes without Rust errors.

- [ ] **Step 6: Commit**

```bash
git add src/drivers/npu.rs tests/kernel_unit_tests.rs
git commit -m "Use 3 RKNPU cores for eligible INT8 matvecs"
```

---

### Task 4: Hardware Verification and Follow-Up Gate

**Files:**
- Modify: `docs/superpowers/plans/2026-07-04-rknpu-3core-int8-dispatch.md`

**Interfaces:**
- Consumes: flashed DigiCyst board with new image.
- Produces: measured comparison against baseline `9143 us/submit` for `2048x2048`.

- [ ] **Step 1: Flash and boot the new image**

Use the normal DigiCyst flashing path for this repository. Do not change board settings during this verification.

- [ ] **Step 2: Run baseline commands on the flashed board**

Run:

```sh
npu status
npu bench-matvec 2048 2048 64
npu bench-matvec 4096 2048 32
npu bench-matvec 5632 2048 32
```

Expected: no dispatch errors. `2048x2048` may remain single-core if no valid three-way split exists; larger eligible shapes should improve if slice blobs exist.

- [ ] **Step 3: Run LLM benchmark**

Run:

```sh
npu offload on
llm infer 128 hello
npu status
```

Expected: output remains coherent. `tok_per_sec` should not regress from the current NPU baseline of about `0.58 tok/sec`.

- [ ] **Step 4: Record the result in the plan**

Append a section:

```markdown
## Hardware Results

- Date:
- Image/build id:
- `npu bench-matvec 2048 2048 64`:
- `npu bench-matvec 4096 2048 32`:
- `npu bench-matvec 5632 2048 32`:
- `llm infer 128 hello`:
- Decision: proceed to fused QKV / fix 3-core / rollback
```

- [ ] **Step 5: Commit the hardware notes**

```bash
git add docs/superpowers/plans/2026-07-04-rknpu-3core-int8-dispatch.md
git commit -m "Record RKNPU 3-core hardware verification"
```
