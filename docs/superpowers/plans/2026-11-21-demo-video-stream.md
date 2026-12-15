# Demo Video Stream (1080p / 2K / 4K at 30 and 60 fps) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Show the scripted endoscopy picture on the monitor screens as a real native-size video stream at 1920x1080, 2560x1440 or 3840x2160, at 30 or 60 fps, with a measured-rate tag, and meet 4K60 through hardware.

**Architecture:** A pure leaf holds formats, geometry, pacing and the rate meter. On RK3588 the producer renders the script small on the CPU, RGA2 scales it into a native-size back buffer as a submitted (not waited-for) job, and a VOP2 Cluster0 overlay window scans the finished buffer out, flipped at vsync. Where the overlay cannot be used the `video` widget blits the stream into the pane with RGA2; without RGA2 it upscales on the CPU and says `simulated`.

**Tech Stack:** Rust `no_std` kernel (toolchain 1.95.0), RK3588 RGA2 and VOP2 MMIO drivers, NXUI engine, host test crates on `--target host-tuple`, `tools/qemu_harness` scenarios, agentic seed data under `.agents/nexusai/medical/`.

**Spec:** `docs/superpowers/specs/2026-11-21-demo-video-stream-design.md` (revision 2). Read it first; this plan argues from it.

## Global Constraints

- Work in a git worktree on branch `feat/demo-video-stream`. The main checkout is shared with another session; never commit files you did not change.
- Formats: 1920x1080, 2560x1440, 3840x2160; rates 30 and 60 only. "2K" is 2560x1440.
- The tag always ends in `DEMO` and never states a rate that was not measured.
- Vitals drawing wins over video: the video drops frames, the vitals do not.
- No per-frame or per-format allocation. Stream buffers are allocated once, below 4 GiB, and kept.
- The producer runs on the GUI thread only. No new cross-core shared state.
- RK3588 MMIO behind `soc-rk3588` (RGA2 also behind `rga-2d`); other builds get inert stubs and the `simulated` path.
- Presets and scenarios without a `stream` key behave exactly as today.
- `endo_demo::render` output at 320x240 stays byte-identical.
- Register values come from the TRM or the Linux reference in `.state/hdmi-ref/linux/`; cite the source in a comment.
- Comments follow the repo style: dated, explain the hardware reason.
- Host tests run with `cargo test --locked --target host-tuple --test <crate>`; never on the default target.
- Lean loop: one focused test run per task; the full suite once, in Task 8.
- Board steps (G0, G1, G2) need the operator at the Orange Pi 5B. Stop and hand over at each; do not mark them passed from the desk.

## Review Focus

1. A menu, sheet or toast opens over the video pane while the overlay is on: the menu must be fully visible at once (overlay off, pane on the blit path), and the overlay must come back when the pane is clear. Test in Task 6.
2. The format is switched while an RGA2 job is in flight: no flip to a half-written buffer, bars rewritten on both buffers, pacer and meter reset. Test in Task 5.
3. The monitor window closes, or the scenario changes, while the stream runs: overlay off before the buffers are reused, no stale picture left on screen over the next window. Test in Task 6.
4. RGA2 is busy with a present blit when a stream frame is due (and the reverse): the stream skips that frame and counts a drop; the GUI present never times out into a visible glitch. Test in Task 5.
5. The panel is 1080p or 30 Hz and the operator selects 4K60: the stream runs, the tag shows the panel-limited rate, nothing hangs waiting for a flip. Test in Task 5 (flip-wait timeout) and the G2 table.

---

### Task 1: Pure leaf — formats, geometry, pacing, meter, tag

**Files:**
- Create: `src/kernel/demo_stream_fmt.rs`
- Modify: `src/kernel/mod.rs` (declare the module, unconditional)
- Test: `tests/medical_gui_tests.rs` (mount with `#[path = "../src/kernel/demo_stream_fmt.rs"] mod demo_stream_fmt;` next to the `endo_demo` mount at line 41)

**Interfaces:**
- Produces:
  ```rust
  pub enum Res { P1080, P1440, P2160 }
  impl Res {
      pub fn dims(self) -> (u32, u32);
      pub fn parse(s: &str) -> Option<Res>;      // "1080p" | "2k" | "1440p" | "4k" | "2160p", ASCII case-insensitive
      pub fn short(self) -> &'static str;        // "1080p" | "2K" | "4K"
  }
  #[derive(Clone, Copy, PartialEq, Eq, Debug)]
  pub struct Format { pub res: Res, pub fps: u32 }
  pub fn parse_format(res: &str, fps: &str) -> Option<Format>;   // fps "30" | "60" only
  #[derive(Clone, Copy, PartialEq, Eq, Debug)]
  pub struct Place { pub x: i32, pub y: i32, pub w: u32, pub h: u32 }
  pub fn fit(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32, cover: bool) -> Place;
  pub fn inner(outer: Place, src_w: u32, src_h: u32, pic: Place) -> Place; // where sub-rect `pic` of a src lands inside `outer`
  pub struct Pacer { /* private */ pub dropped: u32 }
  impl Pacer {
      pub fn new(fps: u32, now_us: u64) -> Pacer;
      pub fn due(&mut self, now_us: u64) -> bool;     // at most one true per call
      pub fn wait_us(&self, now_us: u64) -> u64;      // 0 when due
  }
  pub struct FpsMeter { /* ring of the last 64 stamps */ }
  impl FpsMeter {
      pub fn new() -> FpsMeter;
      pub fn note(&mut self, now_us: u64);
      pub fn x10(&self, now_us: u64) -> u32;          // frames in the last 1_000_000 us, times 10
      pub fn reset(&mut self);
  }
  #[derive(Clone, Copy, PartialEq, Eq, Debug)]
  pub enum Path { Overlay, Rga, Simulated }
  pub fn tag(f: Format, measured_x10: u32, path: Path, source_1080: bool) -> alloc::string::String;
  pub fn phases(fps: u32) -> u32;                     // 30 -> 3, 60 -> 6
  ```
- `fit`: even `w`/`h`, centred, aspect kept; `cover` may return negative `x`/`y`.
- `Pacer`: period is `1_000_000 / fps` us with the remainder carried, so 600 calls spaced 16_667 us give exactly 600 frames per 10 s. More than one period late: jump to now, add the skipped count to `dropped`.

- [ ] **Step 1: Write the failing tests** in `tests/medical_gui_tests.rs`, module `demo_stream_fmt_tests`:

```rust
#[test] fn res_parse_and_dims() {
    assert_eq!(Res::parse("4K").map(Res::dims), Some((3840, 2160)));
    assert_eq!(Res::parse("2k").map(Res::dims), Some((2560, 1440)));
    assert_eq!(Res::parse("1080p").map(Res::dims), Some((1920, 1080)));
    assert!(Res::parse("8k").is_none());
    assert!(parse_format("4k", "24").is_none());
    assert_eq!(parse_format("2160p", "60"), Some(Format { res: Res::P2160, fps: 60 }));
}
#[test] fn fit_pillarboxes_4_3_into_16_9() {
    assert_eq!(fit(480, 360, 3840, 2160, false), Place { x: 480, y: 0, w: 2880, h: 2160 });
    assert_eq!(fit(480, 360, 1920, 1080, false), Place { x: 240, y: 0, w: 1440, h: 1080 });
    let c = fit(3840, 2160, 800, 600, true);
    assert_eq!((c.h, c.y), (600, 0));
    assert!(c.x < 0 && c.w > 800);
}
#[test] fn inner_maps_the_picture_into_the_pane() {
    let outer = fit(3840, 2160, 1280, 720, false);              // whole pane
    let pic = fit(480, 360, 3840, 2160, false);
    assert_eq!(inner(outer, 3840, 2160, pic), Place { x: 160, y: 0, w: 960, h: 720 });
}
#[test] fn pacer_holds_60_exactly_and_counts_drops() {
    let mut p = Pacer::new(60, 0);
    let mut n = 0;
    let mut t = 0u64;
    while t < 10_000_000 { if p.due(t) { n += 1; } t += 1_000; }
    assert_eq!(n, 600);
    assert_eq!(p.dropped, 0);
    assert!(p.due(t + 100_000));                                // 6 periods late
    assert!(p.dropped >= 5);
    assert!(!p.due(t + 100_001));
}
#[test] fn meter_reports_tenths() {
    let mut m = FpsMeter::new();
    for i in 0..60u64 { m.note(i * 16_667); }
    assert_eq!(m.x10(1_000_000), 600);
    assert_eq!(m.x10(3_000_000), 0);
}
#[test] fn tag_text() {
    let f = Format { res: Res::P2160, fps: 60 };
    assert_eq!(tag(f, 587, Path::Overlay, false), "4K60  58.7 fps  DEMO");
    assert_eq!(tag(f, 410, Path::Simulated, false), "4K60 simulated  41.0 fps  DEMO");
    assert_eq!(tag(f, 600, Path::Overlay, true), "4K60 (1080p source)  60.0 fps  DEMO");
    assert_eq!((phases(30), phases(60)), (3, 6));
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --locked --target host-tuple --test medical_gui_tests demo_stream_fmt`
Expected: compile error, module not found.

- [ ] **Step 3: Implement `demo_stream_fmt.rs`** to the interfaces above. No hardware, no clock; `alloc` only for `tag`.

- [ ] **Step 4: Run to verify it passes**

Run: same command. Expected: 6 passed.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/demo_stream_fmt.rs src/kernel/mod.rs tests/medical_gui_tests.rs
git commit -m "demo video stream: pure format, geometry, pacing and meter leaf"
```

---

### Task 2: Sized, phased script render and burned-in boxes

**Files:**
- Modify: `src/kernel/endo_demo.rs`
- Test: `tests/medical_gui_tests.rs` (existing `endo_demo` mount)

**Interfaces:**
- Produces:
  ```rust
  /// `phase` in `0..phases` subdivides the 100 ms between `frame_no` and `frame_no + 1`.
  pub fn render_sized(buf: &mut [u8], w: usize, h: usize, style: Style,
                      frame_no: u32, phase: u32, phases: u32, seed: u32);
  pub fn lut(p: Palette) -> [u32; 256];                 // colorize(p, v) for every v
  /// 2-px (scaled by w/320) outlines, colour 0xFFFF_C400, on each finding of `frame_no`.
  pub fn burn_boxes(xrgb: &mut [u32], w: usize, h: usize, style: Style, frame_no: u32);
  /// Labels of the findings in view, for the widget's title row.
  pub fn finding_labels(style: Style, frame_no: u32) -> [Option<&'static str>; MAX_FINDINGS];
  ```
- `render` becomes a call to `render_sized(buf, W, H, style, frame_no, 0, 1, seed)`. The script keeps its 320x240 coordinate space; internal script time is `frame_no * phases + phase` in units of `1 / (10 * phases)` s. `findings()` is not changed.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn sized_render_at_320x240_is_byte_identical() {
    for style in [Style::Gi, Style::Uro, Style::Gastro, Style::Turp] {
        for f in [0u32, 7, 333, 1199] {
            let (mut a, mut b) = (vec![0u8; W * H], vec![0u8; W * H]);
            render(&mut a, style, f, 41);
            render_sized(&mut b, W, H, style, f, 0, 1, 41);
            assert_eq!(a, b, "{style:?} {f}");
            render_sized(&mut b, W, H, style, f, 0, 6, 41);
            assert_eq!(a, b, "phase 0 of 6, {style:?} {f}");
        }
    }
}
#[test] fn phases_are_new_content_between_two_frames() {
    let mut f0 = vec![0u8; 480 * 360]; let mut mid = f0.clone(); let mut f1 = f0.clone();
    render_sized(&mut f0, 480, 360, Style::Gi, 100, 0, 6, 41);
    render_sized(&mut mid, 480, 360, Style::Gi, 100, 3, 6, 41);
    render_sized(&mut f1, 480, 360, Style::Gi, 101, 0, 6, 41);
    assert_ne!(mid, f0); assert_ne!(mid, f1);
}
#[test] fn burned_box_sits_on_the_finding() {
    // pick the first frame of the Gi loop that has a finding
    let f = (0..LOOP_FRAMES).find(|&f| findings(Style::Gi, f)[0].is_some()).unwrap();
    let fi = findings(Style::Gi, f)[0].unwrap();
    let mut px = vec![0u32; 480 * 360];
    burn_boxes(&mut px, 480, 360, Style::Gi, f);
    let (x, y) = ((fi.cx - fi.r).max(0) as usize * 480 / W, fi.cy.clamp(0, H as i32 - 1) as usize * 360 / H);
    assert_eq!(px[y * 480 + x], 0xFFFF_C400);
    assert_eq!(lut(Palette::Gi)[200], colorize(Palette::Gi, 200));
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --locked --target host-tuple --test medical_gui_tests sized_render phases_are burned_box`
Expected: compile error, `render_sized` not found.

- [ ] **Step 3: Implement** the four functions. Boxes clipped to the buffer; a finding's `label` field supplies `finding_labels`.

- [ ] **Step 4: Run to verify it passes**, then run the whole crate once because `render` changed shape:

Run: `cargo test --locked --target host-tuple --test medical_gui_tests`
Expected: all pass, including the pre-existing `endo_demo` tests.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/endo_demo.rs tests/medical_gui_tests.rs
git commit -m "endo demo: sized and phased render, colour table, burned-in finding boxes"
```

---

### Task 3: RGA2 submit / collect, stream buffers, and the G0 bench

**Files:**
- Modify: `src/drivers/rga_rk3588.rs` (hardware module and its non-RK3588 stub)
- Create: `src/kernel/demo_stream_hd.rs` (buffers and bench only in this task)
- Modify: `src/kernel/mod.rs`, `src/kernel/cli.rs` (`handle_monitor_command`, line 51954)
- Test: `tests/kernel_unit_tests.rs` (existing `rga_rk3588` mount, line 91)

**Interfaces:**
- Produces, in `rga_rk3588`:
  ```rust
  /// Start a scaled XRGB8888 blit and return without waiting. False when RGA2 is
  /// unavailable, busy, or the geometry is outside limits (see `blit`).
  /// Flushes the source range; the caller owns destination cache state.
  pub fn blit_submit(src_phys: usize, src_stride: usize, src_w: u32, src_h: u32,
                     dst_phys: usize, dst_stride: usize, dst_x: u32, dst_y: u32,
                     dst_w: u32, dst_h: u32) -> bool;
  pub fn busy() -> bool;                       // STATUS_BUSY; false when unavailable
  pub fn geometry_ok(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> bool;  // pure: size + 8x limits of `blit`
  ```
  `blit_submit` does not wait for a busy device (the existing calls do); it returns false so the caller drops the frame. Split the register writes of `Rga2::blit` into a shared `start` so both paths program identical registers.
- Produces, in `demo_stream_hd`:
  ```rust
  pub const SMALL_W: usize = 480; pub const SMALL_H: usize = 360;
  pub const MAX_W: usize = 3840;  pub const MAX_H: usize = 2160;
  pub struct Buffers { pub small: &'static mut [u32], pub small_pa: usize,
                       pub stream_pa: [usize; 2] }      // stride MAX_W * 4
  /// Allocated once, kept for the boot. None when either allocation fails or a PA is >= 4 GiB.
  pub fn buffers() -> Option<&'static mut Buffers>;
  pub fn bench(uart: &mut Uart);                         // prints the G0 lines
  ```
  Allocation follows `drivers/rkvdec/mod.rs::alloc_dma` (line 38): page-aligned, physically contiguous, low heap, checked with `memory::dma_pa_assert`'s rule. Total: 0.7 MiB + 2 x 31.6 MiB.
- Console: `monitor video bench` (RK3588 only; elsewhere prints `monitor video bench: needs RGA2`).

- [ ] **Step 1: Write the failing test**

```rust
#[test] fn rga_geometry_limits() {
    use rga_rk3588::geometry_ok;
    assert!(geometry_ok(480, 360, 2880, 2160));      // 6x
    assert!(!geometry_ok(320, 240, 2880, 2160));     // 9x
    assert!(geometry_ok(3840, 2160, 480, 270));      // 8x down
    assert!(!geometry_ok(3840, 2160, 400, 225));
    assert!(!geometry_ok(1, 360, 480, 360));
    assert!(!geometry_ok(480, 360, 4098, 2160));
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests rga_geometry_limits`
Expected: compile error.

- [ ] **Step 3: Implement** `geometry_ok`, `blit_submit`, `busy` (and stubs), `Buffers`/`buffers()`, and `bench`.

`bench` output, exact shape (times from the generic timer, 100 iterations each, min / avg / max in microseconds):

```
monitor video bench: render 480x360   min <n> avg <n> max <n> us
monitor video bench: colour+boxes     min <n> avg <n> max <n> us
monitor video bench: rga 480x360->2880x2160  min <n> avg <n> max <n> us
monitor video bench: rga 480x360->1920x1440  min <n> avg <n> max <n> us
monitor video bench: rga 480x360->1440x1080  min <n> avg <n> max <n> us
monitor video bench: G0 <PASS|FAIL> (rga4k avg <= 12000 us, render+colour avg <= 4000 us)
```

The RGA rows time `blit_submit` to `!busy()`.

- [ ] **Step 4: Run to verify it passes**, and type-check both targets:

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests rga_geometry_limits` → 1 passed.
Run: `cargo check --target aarch64-unknown-none` and `cargo check --target aarch64-unknown-none --features board-orangepi-5b` → both finish with no new warnings.

- [ ] **Step 5: Commit**

```bash
git add src/drivers/rga_rk3588.rs src/kernel/demo_stream_hd.rs src/kernel/mod.rs src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "demo video stream: RGA2 submit/collect, stream buffers, G0 bench verb"
```

---

### Task 4: Cluster0 overlay — scale, show, flip, and the G1 test verb

**Files:**
- Modify: `src/drivers/vop2_planes.rs` (pure scale factor), `src/drivers/vop2_rk3588.rs` (around `enable_cluster0_video`, line 1726)
- Modify: `src/kernel/cli.rs` (`monitor video overlay-test`)
- Test: `tests/kernel_unit_tests.rs` (existing `vop2_planes` mount, line 38031)

**Interfaces:**
- Produces, in `vop2_planes` (pure, ported from `vop2_scale_factor` and the Cluster branch of `vop2_setup_scale`, `.state/hdmi-ref/linux/rockchip_drm_vop2.c:672-762`):
  ```rust
  pub fn scale_factor(src: u32, dst: u32) -> u16;       // 0 when equal, as the reference
  #[derive(Clone, Copy, PartialEq, Eq, Debug)]
  pub struct ClusterScale { pub fac_x: u16, pub fac_y: u16,
                            pub hor_mode: u8, pub ver_mode: u8, pub gt2: bool, pub gt4: bool }
  /// None outside the Cluster scaler's limits in the reference.
  pub fn cluster_scale(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Option<ClusterScale>;
  ```
- Produces, in `vop2_rk3588` (RK3588 only, stubs elsewhere returning false):
  ```rust
  /// Show `fb` (XRGB8888, stride_px words) through Cluster0 above the UI: source
  /// `src_w x src_h`, on screen at `dst` (active-relative). False when the scale is
  /// out of range or the native VOP2 scanout is not owned.
  pub fn cluster0_video_show(fb_phys: usize, stride_px: u32, src_w: u32, src_h: u32,
                             dst_x: u32, dst_y: u32, dst_w: u32, dst_h: u32) -> bool;
  /// Repoint at another buffer of the same geometry; commit at the next vsync.
  pub fn cluster0_video_flip(fb_phys: usize);
  /// True once the last flip has latched (frame boundary passed).
  pub fn cluster0_flip_latched() -> bool;
  pub fn cluster0_video_hide();
  pub fn cluster0_video_on() -> bool;
  ```
  `cluster0_video_show` is `enable_cluster0_video` generalised: `VIR` from `stride_px`, `DSP_INFO` from the destination, scale registers from `cluster_scale`. Keep `enable_cluster0_video`/`disable_cluster0_video` as thin callers so nothing else changes. Flip uses the same register write as `repoint_plane_fb` on `CLUSTER_WIN0_YRGB_MST`; latch detection follows `wait_flip_latched` but non-blocking.
- Console: `monitor video overlay-test [flip]` (RK3588 only). Fills both stream buffers with different test cards on the CPU, shows buffer 0 at 1:1 in the top-left for 3 s, then scaled into a 960x540 rectangle at (200,150) for 3 s, then with `flip` alternates the two buffers every vsync for 5 s and prints `flips <n> latched <n> missed <n>`, then hides.

- [ ] **Step 1: Write the failing test.** The reference computes `DIV_ROUND_UP((src-1) << shift, dst-1) - 1` with shift 12 when shrinking and 16 when enlarging, saturating at `U16_MAX`; vertical shrink of 2x or more first halves (`gt2`) or quarters (`gt4`) the source height. `cluster_scale` returns `None` when a side is below 2 or a factor saturates.

```rust
#[test] fn cluster_scale_matches_the_linux_reference() {
    use vop2_planes::{scale_factor, cluster_scale};
    assert_eq!(scale_factor(1920, 1920), 0);
    assert_eq!(scale_factor(3840, 1920), 8194);    // ceil(3839 * 4096 / 1919) - 1
    assert_eq!(scale_factor(1920, 3840), 32759);   // ceil(1919 * 65536 / 3839) - 1
    let s = cluster_scale(3840, 2160, 1280, 720).unwrap();
    assert!(s.gt2 && !s.gt4);                      // 2160 >= 2 * 720, < 4 * 720
    assert_eq!((s.fac_x, s.fac_y), (scale_factor(3840, 1280), scale_factor(1080, 720)));
    let same = cluster_scale(3840, 2160, 3840, 2160).unwrap();
    assert_eq!((same.fac_x, same.fac_y, same.gt2, same.gt4), (0, 0, false, false));
    assert!(cluster_scale(3840, 2160, 16, 9).is_none());
    assert!(cluster_scale(1, 2160, 1280, 720).is_none());
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests cluster_scale_matches`
Expected: compile error.

- [ ] **Step 3: Implement** the pure functions, the five `cluster0_*` functions, and the test verb.

- [ ] **Step 4: Run to verify it passes** and type-check:

Run: the test above → 1 passed. `cargo check --target aarch64-unknown-none --features board-orangepi-5b` → clean.

- [ ] **Step 5: Commit**

```bash
git add src/drivers/vop2_planes.rs src/drivers/vop2_rk3588.rs src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "vop2: Cluster0 video overlay with scale and vsync flip, overlay test verb"
```

- [ ] **Step 6: BOARD GATES G0 and G1 — stop and hand to the operator.** One flash covers both.

Create `docs/evidence/board/2026-11-21-demo-video-g0-g1.md` with the commands and empty result fields:

```
monitor video bench                 -> paste the six lines
monitor video overlay-test          -> test card visible top-left? scaled card in the rectangle? UI visible around it?
monitor video overlay-test flip     -> paste the flips/latched/missed line; any tearing?
```

Build with `make image-orangepi-5b-moe-smp` (the demo image) and ask the operator to flash, run and paste. Decisions, per the spec:
- G0 RGA 4K avg > 12000 us → tell the operator; 4K60 uses approach 2c (`source_1080 = true`: RGA2 fills 1920x1080, Cluster scales 2x). Record the choice in the evidence file.
- G0 render+colour avg > 4000 us → drop `SMALL_W/H` to 320x240 (4K picture then 2560x1920 centred) and note it.
- G1 fails → continue with Tasks 5–8 on path `rga`; report goal 7 as not met. Do not build Task 6's overlay branch on an unproven overlay.

---

### Task 5: Producer state machine and scenario key

**Files:**
- Modify: `src/kernel/demo_stream_fmt.rs` (pure producer core), `src/kernel/demo_stream_hd.rs` (glue)
- Modify: `src/kernel/vitals_sim.rs` (scenario key at line 306, `FrameGen` at line 609), `src/kernel/vitals.rs` (line 380, the `sim.advance` call site), `src/kernel/ui_runtime.rs` (`idle_budget_ms`, line 840), `src/kernel/ui_engine.rs` (line 587, its caller)
- Modify: `.agents/nexusai/medical/scenarios/{endoscopy_gi,uro_endoscopy,gastroscopy,colonoscopy,urethrocystoscopy,turbt,turp}.json`
- Test: `tests/medical_gui_tests.rs`

**Interfaces:**
- Consumes: Task 1 (`Format`, `Pacer`, `FpsMeter`, `Path`, `fit`, `phases`), Task 2 (`render_sized`, `lut`, `burn_boxes`), Task 3 (`blit_submit`, `busy`, `buffers`), Task 4 (`cluster0_video_flip`, `cluster0_flip_latched`).
- Produces, pure, in `demo_stream_fmt`:
  ```rust
  #[derive(Clone, Copy, PartialEq, Eq, Debug)]
  pub enum Do { Nothing, Render { back: usize, phase: u32 }, Flip { to: usize } }
  pub struct Core { /* format, pacer, meter, front/back index, in_flight, submitted_us, produced, shown */ }
  impl Core {
      pub fn new(f: Format, now_us: u64) -> Core;
      /// One call per GUI tick. `rga_busy` and `flip_latched` are the hardware's answers.
      pub fn step(&mut self, now_us: u64, rga_busy: bool, flip_latched: bool) -> Do;
      pub fn submitted(&mut self, ok: bool, now_us: u64);    // after a Render: did blit_submit start?
      pub fn set_format(&mut self, f: Format, now_us: u64);  // resets pacer and meter; abandons an in-flight frame
      pub fn wait_us(&self, now_us: u64) -> u64;
      pub fn stats(&self, now_us: u64) -> Stats;             // format, shown_x10, produced, dropped, last job us
      pub fn bars_dirty(&mut self, buf: usize) -> bool;      // true once per buffer after new/set_format
  }
  ```
  Rules: a `Render` is issued only when the pacer is due, no job is in flight and the previous flip has latched; `rga_busy` at a due time (someone else's job) → no render, `dropped += 1`. A `Flip` is issued on the first tick where the in-flight job is no longer busy; the frame is noted on the meter when its flip latches. A flip that has not latched 100 ms after issue is treated as latched (panel without vsync progress) so nothing hangs. After `set_format` a job still in flight is never flipped.
- Produces, glue, in `demo_stream_hd`:
  ```rust
  pub fn start(sig_cat_idx: usize, style: endo_demo::Style, palette_lut: &[u32; 256], f: Format) -> Path;
  pub fn stop();
  pub fn set_format(f: Format) -> bool;                  // false when not running
  pub fn tick(now_us: u64, bus_frame_no: u32);           // drives Core; called from the GUI thread
  pub fn running_for(sig_cat_idx: usize) -> Option<View>;
  pub struct View { pub format: Format, pub path: Path, pub front_pa: usize, pub pic: Place,
                    pub frame_no: u32, pub shown_x10: u32, pub source_1080: bool }
  pub fn stats() -> Option<Stats>;
  pub fn wait_us(now_us: u64) -> Option<u64>;
  pub fn latch_simulated(reason: &'static str);          // one status_note, path becomes Simulated
  ```
  `phase` for a render is the number of stream frames since `bus_frame_no` last changed, capped at `phases - 1`.
- Scenario key, parsed next to `"frames"`: `"stream": {"id": "<frame id>", "res": "1080p", "fps": 30}` → `Scenario.stream: Option<(String, Format)>`. Errors use the existing `err("bad-stream", ...)` shape: unknown id (not in `frames`), bad `res`, `fps` not 30/60. Only `endo_*` styles may be streamed.
- `Sim` gains `pub fn stream_source(&self) -> Option<(usize, endo_demo::Style, u32)>` (catalog index, style, current bus frame number). `vitals.rs` calls `demo_stream_hd::start` when a bed with a `stream` scenario comes to the foreground, `tick` after each `advance`, `stop` when it leaves.
- `idle_budget_ms(had_input: bool, now_ms: u32, stream_wait_ms: Option<u32>) -> u32`: the existing value, further limited by `stream_wait_ms`.
- The seven endoscopy scenario files get `"stream": {"id": "<their frame id>", "res": "1080p", "fps": 30}`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn core_renders_flips_and_measures_60() {
    let f = Format { res: Res::P2160, fps: 60 };
    let mut c = Core::new(f, 0);
    let (mut t, mut renders, mut flips, mut busy_until) = (0u64, 0, 0, 0u64);
    while t < 2_000_000 {
        match c.step(t, t < busy_until, true) {
            Do::Render { .. } => { renders += 1; c.submitted(true, t); busy_until = t + 9_000; }
            Do::Flip { .. } => flips += 1,
            Do::Nothing => {}
        }
        t += 1_000;
    }
    assert!((119..=120).contains(&renders));
    assert!(renders - flips <= 1);
    assert_eq!(c.stats(t).shown_x10, 600);
    assert_eq!(c.stats(t).dropped, 0);
}
#[test] fn core_drops_when_the_job_is_slower_than_the_period() {      // Review Focus 4 / goal honesty
    let mut c = Core::new(Format { res: Res::P2160, fps: 60 }, 0);
    let (mut t, mut busy_until) = (0u64, 0u64);
    while t < 2_000_000 {
        if let Do::Render { .. } = c.step(t, t < busy_until, true) { c.submitted(true, t); busy_until = t + 25_000; }
        t += 1_000;
    }
    let s = c.stats(t);
    assert!(s.shown_x10 < 450 && s.shown_x10 > 250);
    assert!(s.dropped > 0);
}
#[test] fn foreign_rga_job_costs_a_drop_not_a_wait() {               // Review Focus 4
    let mut c = Core::new(Format { res: Res::P1080, fps: 30 }, 0);
    assert_eq!(c.step(0, true, true), Do::Nothing);
    assert_eq!(c.stats(0).dropped, 1);
}
#[test] fn format_switch_never_flips_the_abandoned_frame() {          // Review Focus 2
    let mut c = Core::new(Format { res: Res::P1080, fps: 60 }, 0);
    assert!(matches!(c.step(0, false, true), Do::Render { .. }));
    c.submitted(true, 0);
    c.set_format(Format { res: Res::P2160, fps: 60 }, 5_000);
    assert!(c.bars_dirty(0) && c.bars_dirty(1) && !c.bars_dirty(0));
    for t in (5_000..40_000).step_by(1_000) { assert!(!matches!(c.step(t, t < 9_000, true), Do::Flip { .. }) || t > 20_000); }
    assert_eq!(c.stats(40_000).format.res, Res::P2160);
}
#[test] fn unlatched_flip_times_out_after_100_ms() {                  // Review Focus 5
    let mut c = Core::new(Format { res: Res::P2160, fps: 60 }, 0);
    assert!(matches!(c.step(0, false, true), Do::Render { .. })); c.submitted(true, 0);
    assert!(matches!(c.step(10_000, false, false), Do::Flip { .. }));
    assert_eq!(c.step(50_000, false, false), Do::Nothing);
    assert!(matches!(c.step(120_000, false, false), Do::Render { .. }));
}
#[test] fn scenario_stream_key() {
    let ok = r#"{"name":"x","seed":1,"signals":{},"frames":{"endo_video":"endo_gi"},
                 "stream":{"id":"endo_video","res":"4k","fps":60}}"#;
    assert_eq!(Scenario::parse(ok).unwrap().stream,
               Some(("endo_video".into(), Format { res: Res::P2160, fps: 60 })));
    for bad in [r#""stream":{"id":"nope","res":"4k","fps":60}"#,
                r#""stream":{"id":"endo_video","res":"8k","fps":60}"#,
                r#""stream":{"id":"endo_video","res":"4k","fps":24}"#] {
        let doc = format!(r#"{{"name":"x","seed":1,"signals":{{}},"frames":{{"endo_video":"endo_gi"}},{bad}}}"#);
        assert_eq!(Scenario::parse(&doc).unwrap_err().code, "bad-stream");
    }
}
#[test] fn idle_budget_respects_the_stream_deadline() {
    assert_eq!(ui_runtime::idle_budget_ms(false, 100, Some(4)), 4);
    assert_eq!(ui_runtime::idle_budget_ms(false, 100, None), 16);
    assert_eq!(ui_runtime::idle_budget_ms(true, 100, Some(4)), 0);
}
```

Adapt `Scenario::parse` / the error field name to the crate's existing parse entry point and error type (see the existing `bad-frame` tests in this file); use the real frame id of a scenario file in place of `endo_video`. Also add one test that all seven shipped endoscopy scenario files parse with `stream == Some((_, Format { res: Res::P1080, fps: 30 }))`, modelled on the existing shipped-scenario test in this crate.

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --locked --target host-tuple --test medical_gui_tests core_ foreign_rga format_switch unlatched_flip scenario_stream idle_budget`
Expected: compile errors.

- [ ] **Step 3: Implement** `Core`, the glue, the scenario key, `stream_source`, the `vitals.rs` calls, the idle budget change and the seven data files. In the glue, a `Render` does: `render_sized` → `lut` pass into `small` → `burn_boxes` → bars on the back buffer if `bars_dirty` → `blit_submit` → `Core::submitted`. A `Flip` on path `Overlay` calls `cluster0_video_flip`; on other paths it only swaps the front index. Any `blit_submit` false with `geometry_ok` true and `!busy()` before the call → `latch_simulated("rga2 failed")`.

- [ ] **Step 4: Run to verify it passes**; then `make lint-agentic` (scenario data changed).

Expected: tests pass; lint prints no error.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/demo_stream_fmt.rs src/kernel/demo_stream_hd.rs src/kernel/vitals_sim.rs src/kernel/vitals.rs \
        src/kernel/ui_runtime.rs src/kernel/ui_engine.rs .agents/nexusai/medical/scenarios tests/medical_gui_tests.rs
git commit -m "demo video stream: producer state machine, scenario stream key, deadline-aware GUI idle"
```

---

### Task 6: The `video` widget — overlay, blit and simulated paths

**Files:**
- Modify: `src/kernel/ui_engine.rs` (`draw_image` line 5150, `draw_ai_overlay` line 5009, `refresh_frames` line 5064, `Ext` near line 2484), `src/drivers/vga.rs` (new helper)
- Modify: `src/kernel/demo_stream_fmt.rs` (pure pane decision)
- Test: `tests/medical_gui_tests.rs`

**Interfaces:**
- Consumes: Task 5 `running_for`, `View`, `latch_simulated`; Task 4 `cluster0_video_show/hide/on`, `cluster_scale`; Task 3 `geometry_ok`, `rga_rk3588::blit`; Task 2 `finding_labels`.
- Produces, pure:
  ```rust
  #[derive(Clone, Copy, PartialEq, Eq, Debug)]
  pub enum PaneMode { Overlay { dst: Place }, Blit { dst: Place }, BlitSmall { dst: Place }, Cpu { dst: Place } }
  /// `clear` = nothing else covers the plot and its window is in the foreground.
  /// `overlay_scale_ok` / `rga_scale_ok` are the drivers' answers for stream -> dst.
  pub fn pane_mode(path: Path, clear: bool, overlay_scale_ok: bool, rga_scale_ok: bool,
                   stream: (u32, u32), plot: Place, cover: bool) -> PaneMode;
  ```
  `Overlay` needs path `Overlay`, `clear` and `overlay_scale_ok`. Otherwise `Blit` when RGA can scale stream → dst, `BlitSmall` (from the 480x360 buffer, picture rectangle only) when the pane is too small, `Cpu` on path `Simulated`. A `cover` placement that leaves the plot is clipped to the plot for `Overlay` (crop the source instead).
- Produces, in `vga.rs`: `pub fn blit_scaled_phys(src_pa: usize, src_stride: usize, src_w: u32, src_h: u32, x: usize, y: usize, w: usize, h: usize) -> bool` — writes the surface `restore_rect` writes (same clipping, same dirty tracking); false when RGA2 declines.
- Widget behaviour while `running_for(sig)` is `Some(view)`:
  - title row: `label`, then `finding_labels` joined with `, ` when `ai`, then `tag(...)` right-aligned;
  - `Overlay`: plot filled black once, `cluster0_video_show(view.front_pa, 3840, sw, sh, dst…)` when not on or when `dst` changed; no per-frame widget draw;
  - `Blit` / `BlitSmall` / `Cpu`: overlay hidden if on; picture drawn each produced frame; on `Blit`/`BlitSmall` boxes are already burned in; on `Cpu` the existing `draw_ai_overlay`, remapped with `inner(...)` to the picture rectangle;
  - the redraw is partial (plot rectangle only), once per `view.frame` change.
- `clear` is computed by the engine: its window is the foreground window and no popup, sheet, menu or toast rectangle intersects the plot. Find how the engine tracks those (it already restores under them); if a popup kind has no rectangle available, treat any open popup as "not clear".
- With no stream the widget takes today's code path unchanged.
- Window close, scenario change, `stop()`: `cluster0_video_hide()` before anything else.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn pane_mode_decisions() {
    let plot = Place { x: 100, y: 80, w: 1280, h: 720 };
    let dst = Place { x: 100, y: 80, w: 1280, h: 720 };
    assert_eq!(pane_mode(Path::Overlay, true, true, true, (3840, 2160), plot, false), PaneMode::Overlay { dst });
    assert_eq!(pane_mode(Path::Overlay, false, true, true, (3840, 2160), plot, false), PaneMode::Blit { dst }); // Review Focus 1
    assert_eq!(pane_mode(Path::Overlay, true, false, true, (3840, 2160), plot, false), PaneMode::Blit { dst });
    assert_eq!(pane_mode(Path::Rga, true, true, true, (3840, 2160), plot, false), PaneMode::Blit { dst });
    let tiny = Place { x: 0, y: 0, w: 320, h: 180 };
    assert!(matches!(pane_mode(Path::Rga, true, true, false, (3840, 2160), tiny, false), PaneMode::BlitSmall { .. }));
    assert!(matches!(pane_mode(Path::Simulated, true, true, true, (3840, 2160), plot, false), PaneMode::Cpu { .. }));
    // 4:3 plot, contain: letterboxed inside the plot
    let p43 = Place { x: 0, y: 0, w: 800, h: 600 };
    assert_eq!(pane_mode(Path::Rga, true, true, true, (1920, 1080), p43, false),
               PaneMode::Blit { dst: Place { x: 0, y: 75, w: 800, h: 450 } });
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --locked --target host-tuple --test medical_gui_tests pane_mode_decisions`
Expected: compile error.

- [ ] **Step 3: Implement** `pane_mode`, `blit_scaled_phys`, and the widget changes. Keep the no-stream path byte-for-byte as it is.

- [ ] **Step 4: Run to verify it passes**, then check goal 6 with the existing QEMU monitor test (it screenshots presets that have no stream):

Run: the host test → 1 passed. `make test-medical-gui` → PASS.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/ui_engine.rs src/kernel/demo_stream_fmt.rs src/drivers/vga.rs tests/medical_gui_tests.rs
git commit -m "nxui video widget: stream paths (overlay, RGA blit, simulated), tag and remapped overlay"
```

---

### Task 7: Console verb `monitor video`

**Files:**
- Modify: `src/kernel/cli.rs` (`handle_monitor_command` line 51954, `monitor_usage`, the chat-versus-command test near line 11961, the help table near line 5108)
- Create: `tools/qemu_harness/scenarios/monitor_video.py`
- Modify: `Makefile` (target `test-monitor-video`, modelled on `test-medical-gui` at line 4475; add it to the `test-qemu-ci` list)

**Interfaces:**
- Consumes: Task 1 `parse_format`, Task 5 `set_format`, `stats`, `stop`.
- Console, exact text:
  ```
  > monitor video 4k 60
  monitor video: 3840x2160 @ 60, path=<overlay|rga|simulated>
  > monitor video status
  monitor video: 3840x2160 @ 60  measured 58.7 fps  produced 59.9  dropped 14  path=overlay
    render <n> us  colour <n> us  rga <n> us  flip-wait <n> us
  > monitor video off
  monitor video: off
  > monitor video 8k 60
  monitor video: usage monitor video [status|off|bench|overlay-test [flip]|<1080p|2k|4k> <30|60>]
  > monitor video 4k 60        (no stream scenario in the foreground)
  monitor video: no video stream is running (open an endoscopy preset in demo mode)
  ```
- `video` is added to the verb forms that are never chat (beside `last` / `save`).
- Not persisted, writes no file, no audit row. The existing agent-access check at the top of `handle_monitor_command` already covers it.

- [ ] **Step 1: Write the failing scenario** `monitor_video.py`, modelled on `medical_monitor.py`: boot, `monitor endoscopy_gi demo`, wait for the window, then:
  - send `monitor video status` → expect `1920x1080 @ 30` and `path=simulated`;
  - send `monitor video 4k 60` → expect `monitor video: 3840x2160 @ 60, path=simulated`;
  - wait 3 s, send `monitor video status` → expect `measured ` followed by a number greater than `0.0`;
  - send `monitor video 8k 60` → expect the usage line;
  - send `monitor video off` → expect `monitor video: off`;
  - close the window, send `monitor video 4k 60` → expect the `no video stream is running` line.

  If the console is not reachable while the monitor window runs in this harness, drive the same lines through the path `medical_monitor.py` uses to talk to a running monitor; say in the scenario's docstring which one was used.

- [ ] **Step 2: Run to verify it fails**

Run: `make test-monitor-video`
Expected: FAIL on the first `monitor video` expectation.

- [ ] **Step 3: Implement** the verb, the usage line, the chat exclusion and the help entry.

- [ ] **Step 4: Run to verify it passes**

Run: `make test-monitor-video` → PASS.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/cli.rs tools/qemu_harness/scenarios/monitor_video.py Makefile
git commit -m "console: monitor video status|off|<res> <fps>, QEMU scenario"
```

---

### Task 8: Docs, seed, full verification, and the G2 acceptance run

**Files:**
- Modify: `docs/gui/nxui.md` (video widget row and a "Demo video stream" paragraph with the scenario key), `README.md` and `HANDBOOK.md` (console reference for `monitor video`; HANDBOOK is at its RAG budget limit — replace wording, do not grow it), `AGENTS.md` (one entry under the GUI language block naming `demo_stream_fmt.rs`, `demo_stream_hd.rs`, the verb, the test target and "board-verify pending"), `docs/python_api/` only if a shim changed (none expected)
- Create: `docs/evidence/board/2026-11-21-demo-video-g2.md`

- [ ] **Step 1: Write the docs.** State plainly in each: content is a scripted demonstration; the rate shown is measured; path names `overlay`, `rga`, `simulated`.

- [ ] **Step 2: Full local verification, once**

```bash
cargo fmt --check
cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness
cargo clippy --target host-tuple --tests -- -D clippy::correctness
cargo check --target aarch64-unknown-none --no-default-features
cargo check --target aarch64-unknown-none --features board-orangepi-5b
cargo test --locked --target host-tuple --tests
make lint-agentic
make test-medical-gui test-monitor-video test-nxui
python3 tools/ci/check_tree_hygiene.py
```

Expected: all pass. `main` carries known pre-existing failures (4 planner-prompt tests and the rknpu pair); list any failure and whether it is one of those, do not hide it.

- [ ] **Step 3: Re-bake the KV seed** (scenario data changed; the image build refuses a stale seed):

Run: `make gen-kv-seed-mac` (about 25 minutes). Expected: `.state/kv-region.bin` and its `.meta.json` rewritten.

- [ ] **Step 4: Commit**

```bash
git add docs README.md HANDBOOK.md AGENTS.md
git commit -m "demo video stream: docs and board evidence template"
```

- [ ] **Step 5: BOARD GATE G2 — stop and hand to the operator.** Build `make image-orangepi-5b-moe-smp`. The evidence file holds this table to fill, on a 3840x2160 @ 60 Hz panel, `monitor endoscopy_gi demo`, each format run five minutes, values from `monitor video status`:

| format | path | measured fps | dropped | rga us | waveform sweep smooth | alarm bar ok |
|---|---|---|---|---|---|---|
| 1080p30 | | | | | | |
| 1080p60 | | | | | | |
| 2K30 | | | | | | |
| 2K60 | | | | | | |
| 4K30 | | | | | | |
| 4K60 | | | | | | |

Also: open a menu over the video (it must be fully visible, video continues underneath on the blit path, overlay returns after closing); close the monitor window (no picture left behind); switch 1080p30 → 4K60 → 1080p30 live.

Goal 7 passes only if the 4K60 row reads 60.0 fps, 0 dropped, path `overlay`, with both vitals columns ok. Anything else is reported as measured, with the stage timings, and the follow-ups in the spec's "Later" section are the next step.

---

## Self-review notes

- Spec coverage: goals 1–2 → Tasks 1, 3, 5; goal 3 → Tasks 1, 6; goal 4 → Tasks 2, 6; goal 5 → Tasks 5–7; goal 6 → Task 6 step 4; goal 7 → Tasks 3–4 gates and Task 8 G2. Fallback 2c is carried by `source_1080` (Tasks 1, 5) and decided at the G0 stop.
- Not covered by a desk test, by nature: anything that needs RGA2 or VOP2 silicon. Those are the three board stops.
