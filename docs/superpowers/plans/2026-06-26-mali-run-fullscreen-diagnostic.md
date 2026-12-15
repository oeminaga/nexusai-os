# Mali RUN_FULLSCREEN Diagnostic Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a test-backed RK3588 Mali-G610 `RUN_FULLSCREEN` diagnostic path that can execute a real fullscreen fragment workload instead of the hardware-disproved clear-only `RUN_FRAGMENT` path.

**Architecture:** Extend existing pure modules first: `csf.rs` gets a `RUN_FULLSCREEN` encoder, `desc.rs` gets minimal v10 graphics descriptor packers, and `graphics.rs` gets a fullscreen command-stream builder. Then add hardware-gated plumbing that reuses the existing fixed-scanout mapping, FBD/RT descriptors, sync polling, and sentinel verification. Shader execution is gated on a staged Valhall fragment blob.

**Tech Stack:** Rust `no_std`, RK3588 Mali-G610 Valhall CSF, host tests via `cargo test --target aarch64-apple-darwin --test kernel_unit_tests`, board check via `cargo check --target aarch64-unknown-none --features board-orangepi-5b,single_core,mali-csf`.

## Global Constraints

- Target board is Orange Pi 5B / RK3588 Mali-G610 CSF.
- The live VOP2 framebuffer physical address remains `0xE0000000`.
- Never CPU-fill the framebuffer as fallback.
- Sync-object signalling alone is not success; sampled pixels must change to the requested color.
- Keep the existing clear-only `RUN_FRAGMENT` path as a transport/display diagnostic.
- Do not submit fullscreen work if the Valhall fragment shader blob is missing.
- Use exact v10 offsets from Mesa genxml for new descriptor fields.
- Use `apply_patch` for local file edits.

---

## File Structure

- `src/drivers/mali/csf.rs`
  - Add `OP_RUN_FULLSCREEN`.
  - Add `CsBuilder::run_fullscreen(flags_override: u32, progress_increment: bool, dcd_reg: u8)`.

- `src/drivers/mali/desc.rs`
  - Add pure v10 graphics descriptor constants and structs:
    - `DRAW_DESC_SIZE`
    - `SHADER_ENV_SIZE`
    - `GRAPHICS_SHADER_PROGRAM_SIZE`
    - `DrawDesc`
    - `ShaderEnvDesc`
    - `GraphicsShaderProgramDesc`
  - Add packers:
    - `pack_draw`
    - `pack_shader_env`
    - `pack_graphics_shader_program`

- `src/drivers/mali/graphics.rs`
  - Add fullscreen staging register constants.
  - Add `FullscreenCs`.
  - Add `build_fullscreen_cs`.
  - Later add hardware-gated `fullscreen_physical_to_color`.

- `src/drivers/mali/mod.rs`
  - Add a public hardware-gated `gpu_fullscreen_clear`.

- `src/kernel/cli.rs`
  - Add `gpu fullscreen-clear [<0xRRGGBBAA>]` without changing `gpu clear`.

- `tests/kernel_unit_tests.rs`
  - Add host tests for each pure encoder/packer/stream.

---

### Task 1: Encode `RUN_FULLSCREEN`

**Files:**
- Modify: `src/drivers/mali/csf.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: existing `mali::csf::CsBuilder`.
- Produces:
  - `pub const OP_RUN_FULLSCREEN: u8 = 0x08`
  - `pub fn run_fullscreen(&mut self, flags_override: u32, progress_increment: bool, dcd_reg: u8)`

- [ ] **Step 1: Write the failing test**

Add this test near `mali_cs_fragment_opcodes_encode`:

```rust
#[test]
fn mali_cs_run_fullscreen_encodes_dcd_progress_and_flags() {
    let mut buf = [0u64; 4];
    let mut cb = mali::csf::CsBuilder::new(&mut buf);

    cb.run_fullscreen(0xA5A5_0001, true, 44);

    assert_eq!(cb.len(), 1);
    assert_eq!(buf[0] >> 56, 0x08);
    assert_eq!((buf[0] >> 40) & 0xFF, 44);
    assert_eq!((buf[0] >> 32) & 1, 1);
    assert_eq!(buf[0] & 0xFFFF_FFFF, 0xA5A5_0001);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run:

```sh
cargo test --target aarch64-apple-darwin --test kernel_unit_tests mali_cs_run_fullscreen_encodes_dcd_progress_and_flags
```

Expected: compile failure because `run_fullscreen` is not defined.

- [ ] **Step 3: Implement the encoder**

In `src/drivers/mali/csf.rs`, add the opcode near `OP_RUN_FRAGMENT`:

```rust
pub const OP_RUN_FULLSCREEN: u8 = 0x08;
```

Add this method in `impl<'a> CsBuilder<'a>` after `run_fragment`:

```rust
/// RUN_FULLSCREEN: run a fullscreen draw using a DCD register.
///
/// v10.xml fields:
/// - Flags override: bits [31:0]
/// - Progress increment: bit 32
/// - DCD register selector: bits [47:40]
/// - Opcode: 0x08 at bits [63:56]
pub fn run_fullscreen(&mut self, flags_override: u32, progress_increment: bool, dcd_reg: u8) {
    let progress = if progress_increment { 1u64 << 32 } else { 0 };
    self.push(
        ((OP_RUN_FULLSCREEN as u64) << 56)
            | ((dcd_reg as u64) << 40)
            | progress
            | (flags_override as u64),
    );
}
```

- [ ] **Step 4: Run test to verify it passes**

Run:

```sh
cargo test --target aarch64-apple-darwin --test kernel_unit_tests mali_cs_run_fullscreen_encodes_dcd_progress_and_flags
```

Expected: `1 passed`.

- [ ] **Step 5: Commit**

```sh
git add src/drivers/mali/csf.rs tests/kernel_unit_tests.rs
git commit -m "feat(mali): encode run fullscreen"
```

---

### Task 2: Add pure fullscreen graphics descriptor packers

**Files:**
- Modify: `src/drivers/mali/desc.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: no new runtime state.
- Produces:
  - `pub const DRAW_DESC_SIZE: usize = 96`
  - `pub const SHADER_ENV_SIZE: usize = 64`
  - `pub const GRAPHICS_SHADER_PROGRAM_SIZE: usize = 32`
  - `pub struct DrawDesc`
  - `pub struct ShaderEnvDesc`
  - `pub struct GraphicsShaderProgramDesc`
  - `pub fn pack_draw(d: &DrawDesc, out: &mut [u8])`
  - `pub fn pack_shader_env(d: &ShaderEnvDesc, out: &mut [u8])`
  - `pub fn pack_graphics_shader_program(d: &GraphicsShaderProgramDesc, out: &mut [u8])`

- [ ] **Step 1: Write failing descriptor tests**

Add tests after `mali_desc_compute_roundtrips_dims`:

```rust
#[test]
fn mali_graphics_shader_program_packs_fragment_stage_and_binary() {
    let d = mali::desc::GraphicsShaderProgramDesc {
        binary_gpu_va: 0x0100_4000,
        register_allocation: 1,
    };
    let mut b = [0u8; mali::desc::GRAPHICS_SHADER_PROGRAM_SIZE];

    mali::desc::pack_graphics_shader_program(&d, &mut b);

    let w0 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    assert_eq!(w0 & 0xF, 8, "Descriptor Type = Shader");
    assert_eq!((w0 >> 4) & 0xF, 2, "Shader stage = Fragment");
    assert_eq!((w0 >> 30) & 0x3, 1, "register allocation");
    let binary = u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]);
    assert_eq!(binary, 0x0100_4000);
}

#[test]
fn mali_shader_environment_packs_resources_shader_tls_and_fau() {
    let d = mali::desc::ShaderEnvDesc {
        resources_gpu_va: 0x0100_5000,
        shader_program_gpu_va: 0x0100_6000,
        thread_storage_gpu_va: 0x0100_7000,
        fau_gpu_va: 0x0100_8000,
    };
    let mut b = [0u8; mali::desc::SHADER_ENV_SIZE];

    mali::desc::pack_shader_env(&d, &mut b);

    assert_eq!(u64::from_le_bytes([b[32], b[33], b[34], b[35], b[36], b[37], b[38], b[39]]), 0x0100_5000);
    assert_eq!(u64::from_le_bytes([b[40], b[41], b[42], b[43], b[44], b[45], b[46], b[47]]), 0x0100_6000);
    assert_eq!(u64::from_le_bytes([b[48], b[49], b[50], b[51], b[52], b[53], b[54], b[55]]), 0x0100_7000);
    assert_eq!(u64::from_le_bytes([b[56], b[57], b[58], b[59], b[60], b[61], b[62], b[63]]), 0x0100_8000);
}

#[test]
fn mali_draw_descriptor_packs_clean_fragment_rt_mask_and_shader_env() {
    let d = mali::desc::DrawDesc {
        clean_fragment_write: true,
        sample_mask: 0xFFFF,
        render_target_mask: 0x01,
        blend_gpu_va: 0x0100_9000,
        blend_count: 1,
        shader: mali::desc::ShaderEnvDesc {
            resources_gpu_va: 0x0100_5000,
            shader_program_gpu_va: 0x0100_6000,
            thread_storage_gpu_va: 0x0100_7000,
            fau_gpu_va: 0x0100_8000,
        },
    };
    let mut b = [0u8; mali::desc::DRAW_DESC_SIZE];

    mali::desc::pack_draw(&d, &mut b);

    let flags0 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    assert_eq!((flags0 >> 9) & 1, 1, "Clean Fragment Write");
    let flags1 = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    assert_eq!(flags1 & 0xFFFF, 0xFFFF, "sample mask");
    assert_eq!((flags1 >> 16) & 0xFF, 0x01, "RT mask");
    let blend_word = u64::from_le_bytes([b[48], b[49], b[50], b[51], b[52], b[53], b[54], b[55]]);
    assert_eq!(blend_word & 0xF, 1, "blend count");
    assert_eq!(blend_word >> 4, 0x0100_9000 >> 4, "blend pointer shr(4)");
    assert_eq!(u64::from_le_bytes([b[64], b[65], b[66], b[67], b[68], b[69], b[70], b[71]]), 0x0100_5000);
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run:

```sh
cargo test --target aarch64-apple-darwin --test kernel_unit_tests mali_graphics_shader_program_packs_fragment_stage_and_binary
```

Expected: compile failure because the descriptor types/constants are not defined.

- [ ] **Step 3: Implement descriptor packers**

Append to `src/drivers/mali/desc.rs`:

```rust
pub const GRAPHICS_SHADER_PROGRAM_SIZE: usize = 32;
pub const SHADER_ENV_SIZE: usize = 64;
pub const DRAW_DESC_SIZE: usize = 96;

#[derive(Copy, Clone, Debug)]
pub struct GraphicsShaderProgramDesc {
    pub binary_gpu_va: u64,
    pub register_allocation: u8,
}

#[derive(Copy, Clone, Debug)]
pub struct ShaderEnvDesc {
    pub resources_gpu_va: u64,
    pub shader_program_gpu_va: u64,
    pub thread_storage_gpu_va: u64,
    pub fau_gpu_va: u64,
}

#[derive(Copy, Clone, Debug)]
pub struct DrawDesc {
    pub clean_fragment_write: bool,
    pub sample_mask: u16,
    pub render_target_mask: u8,
    pub blend_gpu_va: u64,
    pub blend_count: u8,
    pub shader: ShaderEnvDesc,
}

pub fn pack_graphics_shader_program(d: &GraphicsShaderProgramDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    let descriptor_type_shader = 8u32;
    let stage_fragment = 2u32;
    let reg_alloc = ((d.register_allocation as u32) & 0x3) << 30;
    wr_u32(out, 0, descriptor_type_shader | (stage_fragment << 4) | reg_alloc);
    wr_u64(out, 8, d.binary_gpu_va);
}

pub fn pack_shader_env(d: &ShaderEnvDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    wr_u64(out, 32, d.resources_gpu_va);
    wr_u64(out, 40, d.shader_program_gpu_va);
    wr_u64(out, 48, d.thread_storage_gpu_va);
    wr_u64(out, 56, d.fau_gpu_va);
}

pub fn pack_draw(d: &DrawDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    let flags0 = if d.clean_fragment_write { 1u32 << 9 } else { 0 };
    wr_u32(out, 0, flags0);
    wr_u32(out, 4, (d.sample_mask as u32) | ((d.render_target_mask as u32) << 16));
    let blend = ((d.blend_gpu_va >> 4) << 4) | ((d.blend_count as u64) & 0xF);
    wr_u64(out, 48, blend);
    pack_shader_env(&d.shader, &mut out[64..64 + SHADER_ENV_SIZE]);
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run:

```sh
cargo test --target aarch64-apple-darwin --test kernel_unit_tests 'mali_.*(shader_environment|draw_descriptor|graphics_shader_program)'
```

Expected: the three descriptor tests pass.

- [ ] **Step 5: Commit**

```sh
git add src/drivers/mali/desc.rs tests/kernel_unit_tests.rs
git commit -m "feat(mali): pack fullscreen draw descriptors"
```

---

### Task 3: Build the pure fullscreen command stream

**Files:**
- Modify: `src/drivers/mali/graphics.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `CsBuilder::run_fullscreen`.
- Produces:
  - `pub struct FullscreenCs`
  - `pub fn build_fullscreen_cs(p: &FullscreenCs, words: &mut [u64]) -> usize`

- [ ] **Step 1: Write failing command-stream test**

Add near `mali_build_clear_cs_sequence`:

```rust
#[test]
fn mali_build_fullscreen_cs_sequence() {
    let mut words = [0u64; 16];
    let n = mali_graphics::build_fullscreen_cs(
        &mali_graphics::FullscreenCs {
            fbd_gpu_va: 0x10FD_2000,
            draw_gpu_va: 0x10FD_4000,
            syncobj_gpu_va: 0x111D_6000,
        },
        &mut words,
    );

    assert_eq!(n, 9);
    assert_eq!(words[0] >> 56, 0x01);
    assert_eq!((words[0] >> 48) & 0xFF, 40);
    assert_eq!(words[0] & 0x0000_FFFF_FFFF_FFFF, 0x10FD_2001);
    assert_eq!(words[1] >> 56, 0x01);
    assert_eq!((words[1] >> 48) & 0xFF, 44);
    assert_eq!(words[1] & 0x0000_FFFF_FFFF_FFFF, 0x10FD_4000);
    assert_eq!(words[2] >> 56, 0x22);
    assert_eq!(words[2] & 0xFF, 0x02);
    assert_eq!(words[3] >> 56, 0x08);
    assert_eq!((words[3] >> 40) & 0xFF, 44);
    assert_eq!((words[3] >> 32) & 1, 1);
    assert_eq!(words[4] >> 56, 0x01);
    assert_eq!((words[4] >> 48) & 0xFF, 48);
    assert_eq!(words[5] >> 56, 0x01);
    assert_eq!((words[5] >> 48) & 0xFF, 50);
    assert_eq!(words[6] >> 56, 0x03);
    assert_eq!(words[7] >> 56, 0x33);
    assert_eq!(words[8] >> 56, 0x2F);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run:

```sh
cargo test --target aarch64-apple-darwin --test kernel_unit_tests mali_build_fullscreen_cs_sequence
```

Expected: compile failure because `FullscreenCs` and `build_fullscreen_cs` do not exist.

- [ ] **Step 3: Implement `build_fullscreen_cs`**

Add near `ClearCs` in `src/drivers/mali/graphics.rs`:

```rust
const SR_DCD_POINTER: u8 = 44;

#[derive(Copy, Clone, Debug)]
pub struct FullscreenCs {
    pub fbd_gpu_va: u64,
    pub draw_gpu_va: u64,
    pub syncobj_gpu_va: u64,
}

pub fn build_fullscreen_cs(p: &FullscreenCs, words: &mut [u64]) -> usize {
    let mut cb = csf::CsBuilder::new(words);
    cb.mov(SR_FBD_POINTER, p.fbd_gpu_va | FBD_POINTER_FLAGS_1RT);
    cb.mov(SR_DCD_POINTER, p.draw_gpu_va);
    cb.endpt_fragment();
    cb.run_fullscreen(0, true, SR_DCD_POINTER);
    cb.mov(SR_SYNC_ADDR, p.syncobj_gpu_va);
    cb.mov(SR_SYNC_VAL, 1);
    cb.wait(0x00FF);
    cb.sync_add64(SR_SYNC_ADDR, SR_SYNC_VAL);
    cb.error_barrier();
    cb.len()
}
```

- [ ] **Step 4: Run test to verify it passes**

Run:

```sh
cargo test --target aarch64-apple-darwin --test kernel_unit_tests mali_build_fullscreen_cs_sequence
```

Expected: `1 passed`.

- [ ] **Step 5: Commit**

```sh
git add src/drivers/mali/graphics.rs tests/kernel_unit_tests.rs
git commit -m "feat(mali): build fullscreen command stream"
```

---

### Task 4: Add shader-blob gating helper

**Files:**
- Modify: `src/drivers/mali/graphics.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `Option<&'static [u8]>` from `mali::blobs::shader("fullscreen_red")` or later selected name.
- Produces:
  - `pub const FULLSCREEN_FRAGMENT_SHADER_NAME: &str = "fullscreen_solid"`
  - `pub fn fullscreen_shader_ready(shader: Option<&[u8]>) -> bool`

- [ ] **Step 1: Write failing tests**

Add:

```rust
#[test]
fn mali_fullscreen_shader_ready_requires_nonempty_blob() {
    assert!(!mali_graphics::fullscreen_shader_ready(None));
    assert!(!mali_graphics::fullscreen_shader_ready(Some(&[])));
    assert!(mali_graphics::fullscreen_shader_ready(Some(&[0x01, 0x02, 0x03, 0x04])));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run:

```sh
cargo test --target aarch64-apple-darwin --test kernel_unit_tests mali_fullscreen_shader_ready_requires_nonempty_blob
```

Expected: compile failure because `fullscreen_shader_ready` is not defined.

- [ ] **Step 3: Implement helper**

Add to `src/drivers/mali/graphics.rs`:

```rust
pub const FULLSCREEN_FRAGMENT_SHADER_NAME: &str = "fullscreen_solid";

pub fn fullscreen_shader_ready(shader: Option<&[u8]>) -> bool {
    shader.is_some_and(|s| !s.is_empty())
}
```

If `Option::is_some_and` is unavailable for the project’s Rust version, use:

```rust
pub fn fullscreen_shader_ready(shader: Option<&[u8]>) -> bool {
    match shader {
        Some(s) => !s.is_empty(),
        None => false,
    }
}
```

- [ ] **Step 4: Run test to verify it passes**

Run:

```sh
cargo test --target aarch64-apple-darwin --test kernel_unit_tests mali_fullscreen_shader_ready_requires_nonempty_blob
```

Expected: `1 passed`.

- [ ] **Step 5: Commit**

```sh
git add src/drivers/mali/graphics.rs tests/kernel_unit_tests.rs
git commit -m "feat(mali): gate fullscreen diagnostic on shader blob"
```

---

### Task 5: Add hardware-gated fullscreen diagnostic entry

**Files:**
- Modify: `src/drivers/mali/graphics.rs`
- Modify: `src/drivers/mali/mod.rs`
- Test: `tests/kernel_unit_tests.rs` for pure helpers only

**Interfaces:**
- Consumes:
  - `build_fullscreen_cs`
  - descriptor packers from `mali::desc`
  - `blobs::shader(FULLSCREEN_FRAGMENT_SHADER_NAME)`
  - existing `csf::run_group_clear`
- Produces:
  - `#[cfg(target_os = "none")] pub fn fullscreen_physical_to_color(...) -> Result<(u64, [u32; 3]), MaliError>`
  - `#[cfg(...)] pub fn gpu_fullscreen_clear(color: u32, uart: &mut Uart) -> bool`

- [ ] **Step 1: Add a pure layout-size test**

Add:

```rust
#[test]
fn mali_fullscreen_descriptor_sizes_are_aligned() {
    assert_eq!(mali::desc::DRAW_DESC_SIZE % 64, 32, "Draw minimum slice is 96 bytes");
    assert_eq!(mali::desc::SHADER_ENV_SIZE, 64);
    assert_eq!(mali::desc::GRAPHICS_SHADER_PROGRAM_SIZE, 32);
}
```

- [ ] **Step 2: Run the test**

Run:

```sh
cargo test --target aarch64-apple-darwin --test kernel_unit_tests mali_fullscreen_descriptor_sizes_are_aligned
```

Expected: pass after Task 2.

- [ ] **Step 3: Implement hardware-gated function skeleton**

In `src/drivers/mali/graphics.rs`, add a hardware-gated function that initially returns `FirmwareAbsent` when the shader blob is missing and uses the existing fixed-scanout setup when present. The implementation must:

```rust
let shader = super::blobs::shader(FULLSCREEN_FRAGMENT_SHADER_NAME);
if !fullscreen_shader_ready(shader) {
    uart.write_line("mali: fullscreen diagnostic SKIP — fragment shader blob not staged");
    return Err(MaliError::FirmwareAbsent);
}
```

Then allocate BOs for:

- shader code;
- graphics shader program descriptor;
- resources placeholder page;
- thread storage placeholder page;
- FAU placeholder page;
- blend placeholder page;
- draw descriptor;
- FBD+RT descriptor;
- ring;
- sync.

Pack descriptors with:

```rust
desc::pack_graphics_shader_program(
    &desc::GraphicsShaderProgramDesc {
        binary_gpu_va: code_bo.gpu_va,
        register_allocation: 1,
    },
    shader_program_slice,
);

desc::pack_draw(
    &desc::DrawDesc {
        clean_fragment_write: true,
        sample_mask: 0xFFFF,
        render_target_mask: 0x01,
        blend_gpu_va: blend_bo.gpu_va,
        blend_count: 1,
        shader: desc::ShaderEnvDesc {
            resources_gpu_va: resources_bo.gpu_va,
            shader_program_gpu_va: shader_program_bo.gpu_va,
            thread_storage_gpu_va: thread_storage_bo.gpu_va,
            fau_gpu_va: fau_bo.gpu_va,
        },
    },
    draw_slice,
);
```

Build the CS with:

```rust
let n = build_fullscreen_cs(
    &FullscreenCs {
        fbd_gpu_va: fbd_rt_bo.gpu_va,
        draw_gpu_va: draw_bo.gpu_va,
        syncobj_gpu_va: sync_bo.gpu_va,
    },
    &mut words,
);
```

Submit with the same `csf::run_group_clear` mechanism used by the current diagnostic.

- [ ] **Step 4: Add `gpu_fullscreen_clear` wrapper**

In `src/drivers/mali/mod.rs`, add a wrapper mirroring `gpu_clear`, but calling `graphics::fullscreen_physical_to_color`. Its failure messages must distinguish missing shader:

```rust
power::MaliError::FirmwareAbsent => "FirmwareAbsent/fullscreen shader missing",
```

Do not change `gpu_clear`.

- [ ] **Step 5: Run board check**

Run:

```sh
cargo check --target aarch64-unknown-none --features board-orangepi-5b,single_core,mali-csf
```

Expected: finishes successfully. Existing `unused_unsafe` warnings in `src/drivers/mali/csf.rs` are acceptable unless this task adds new warnings.

- [ ] **Step 6: Commit**

```sh
git add src/drivers/mali/graphics.rs src/drivers/mali/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(mali): add fullscreen diagnostic entry"
```

---

### Task 6: Expose `gpu fullscreen-clear`

**Files:**
- Modify: `src/kernel/cli.rs`

**Interfaces:**
- Consumes: `crate::drivers::mali::gpu_fullscreen_clear(color, uart) -> bool`.
- Produces: CLI command `gpu fullscreen-clear [<0xRRGGBBAA>]`.

- [ ] **Step 1: Patch CLI branch**

In `handle_gpu_command`, add a branch before `planes`:

```rust
    } else if subcmd == b"fullscreen-clear" {
        let color_arg = trim_spaces(rest);
        let color = parse_u32_ascii_or_hex(if color_arg.is_empty() {
            b"0xFF0000FF"
        } else {
            color_arg
        })
        .unwrap_or(0xFF00_00FF);
        #[cfg(all(
            target_os = "none",
            any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )
        ))]
        {
            let ok = crate::drivers::mali::gpu_fullscreen_clear(color, uart);
            write_bytes(uart, b"gpu fullscreen-clear 0x");
            write_hex_u64(uart, color as u64);
            write_bytes(uart, b": ");
            uart.write_line(if ok { "OK" } else { "FAILED" });
        }
        #[cfg(not(all(
            target_os = "none",
            any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )
        )))]
        {
            let _ = color;
            uart.write_line("gpu fullscreen-clear: display-native-rk3588[s] only");
        }
```

Update usage text to:

```rust
uart.write_line("gpu: usage: gpu clear [<0xRRGGBBAA>] | gpu fullscreen-clear [<0xRRGGBBAA>] | gpu planes [off|probe|anim] | gpu bar <0-100>|off");
```

- [ ] **Step 2: Run board check**

Run:

```sh
cargo check --target aarch64-unknown-none --features board-orangepi-5b,single_core,mali-csf
```

Expected: finishes successfully.

- [ ] **Step 3: Commit**

```sh
git add src/kernel/cli.rs
git commit -m "feat(cli): expose mali fullscreen clear diagnostic"
```

---

### Task 7: Final verification and hardware handoff

**Files:**
- No required source edits unless verification exposes failures.

**Interfaces:**
- Consumes all previous tasks.
- Produces build/test evidence and hardware command instructions.

- [ ] **Step 1: Run full Mali host subset**

Run:

```sh
cargo test --target aarch64-apple-darwin --test kernel_unit_tests mali_
```

Expected: all Mali tests pass.

- [ ] **Step 2: Run RK3588 board-feature check**

Run:

```sh
cargo check --target aarch64-unknown-none --features board-orangepi-5b,single_core,mali-csf
```

Expected: finishes successfully.

- [ ] **Step 3: Build image**

Run:

```sh
NEXUSAI_FS_KEY_SEED_PATH=.state/fs_key_seed.bin \
NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
make kernel-bin BOARD_FEATURE=board-orangepi-5b,single_core,mali-csf

python3 tools/rk3588_make_sdimage.py \
  .state/rk3588-boot/nexusai-5b-skel.img \
  .state/kernel.bin \
  .state/rk3588-boot/nexusai-5b.img
```

Expected: image created at `.state/rk3588-boot/nexusai-5b.img`.

- [ ] **Step 4: Hardware command**

On the board:

```sh
gpu fullscreen-clear 0xff0000
```

Expected first-run outcomes:

- If shader blob is missing:

```text
mali: fullscreen diagnostic SKIP — fragment shader blob not staged
gpu fullscreen-clear 0x...: FAILED
```

- If shader blob is present but descriptors are incomplete, collect the ring dump, `DIAG_CS_FATAL`, `AS1_FAULTSTATUS`, and sampled pixels.

- If successful, sampled pixels must no longer be `0x0000FFFF` and the visible display should change.

- [ ] **Step 5: Commit any verification-only doc update**

If hardware results are captured, update the relevant spec with exact log signatures and commit:

```sh
git add docs/superpowers/specs/2026-06-26-mali-run-fullscreen-diagnostic-design.md
git commit -m "docs: record mali fullscreen diagnostic hardware result"
```

---

## Self-Review

- Spec coverage: encoder, descriptors, shader gating, diagnostic stream, CLI exposure, verification, and hardware handoff are covered.
- Placeholder scan: passed; the plan contains concrete code, commands, and expected outcomes.
- Type consistency: `FullscreenCs`, `build_fullscreen_cs`, `fullscreen_shader_ready`, `FULLSCREEN_FRAGMENT_SHADER_NAME`, `fullscreen_physical_to_color`, and `gpu_fullscreen_clear` names are consistent across tasks.
