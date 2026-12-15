# GUI readiness — resolutions, 2D/3D acceleration

Status tracker for the display/GUI stack: what works at which resolution, which
acceleration path carries it, and what evidence backs each claim. Wording
follows the project convention: **QEMU-verified** (a `make test-*` gate proves
it in emulation), **board-verified** (run on silicon, evidence under
`docs/evidence/board/`), **board-pending** (gate written, not yet run on
hardware). This document is not a release claim — `docs/PRODUCTION_READINESS.md`
remains the release gate.

## Resolution support

The compositor accepts any mode up to 3840×2160 (`VGA_MAX_*` in
`src/drivers/vga.rs`); the RK3588 native backend is bounded by the VOP2 caps
instead (8K accepted, `make test-vga-cli-rk3588`). Boot-time selection follows
`display_resolution_policy` / `display_resolution_preference` in
`branding.yaml` (default `max_available`, FHD-first). The WM scales widgets by
an integer factor derived from the panel height (`wm::set_scale`: <720p→1,
720p/1080p→2, 4K→3, 5K→4, 8K→5; override `dpi_scale_override`). Presents are
paced to the EDID-derived panel refresh.

| Mode | Mode-set | Full WM render | Evidence |
|---|---|---|---|
| 640×480 (scale 1) | QEMU-verified | QEMU-verified | `make test-gui-resolutions` |
| 1280×720 / 1366×768 (scale 2) | QEMU-verified | QEMU-verified (720p) | `make test-gui-resolutions` |
| 1920×1080 / 1920×1200 (scale 2) | QEMU-verified | QEMU-verified (1080p) | `make test-gui-resolutions` |
| 2560×1440 | QEMU-verified | — (mode-set arm only) | `make test-gui-resolutions` |
| 3840×2160 (scale 3) | QEMU-verified | QEMU-verified | `make test-gui-resolutions`, `make test-hvf-4k` |
| 7680×4320 (scale 5) | QEMU-verified as accepted on native-rk3588 caps, rejected on virtio/RPi | — | `make test-vga-cli-all` |

Board status: 4K rendering ran on the Orange Pi 5B (direct-scanout experiment,
2026-07-16, noted in `src/drivers/vga.rs`); the tear-free page-flip chain is
the default present path on RK3588. 8K has **no board evidence** (needs an
8K panel on the 5B's HDMI 2.1 port). Per-resolution widget layout on real
panels is covered by the scale ladder but not separately gated per panel.

## 2D hardware acceleration (RK3588)

| Path | What it does | Status |
|---|---|---|
| RGA2 (`src/drivers/rga_rk3588.rs`) | Solid fills ≥64×64 px, large-rect blits, scaled blits (video panes), NV12→RGB CSC | Board-verified (knob sweeps `rga csc-test`; in the default present path) |
| Page-flip double buffer (`vga_scanout::FlipChain`) | Tear-free presents; copy-into-back + plane repoint at frame boundary | Default-on on RK3588; `gpu flip off` reverts to the legacy path |
| Mali compute present (`glaccel::present_compose`) | GUI compose→scanout copy on the Mali-G610 compute path (~0.7 ms/frame on silicon) | Board-verified in `mali-csf` builds; falls back RGA2 → CPU |
| Zero-copy direct scanout | VOP2 scans the compose buffer (no copy) | Opt-in experiment (`gpu scanout on`): single-buffered, known click-site artifacts |
| SMP row fan-out | Large fills/blends split across worker cores | QEMU-verified (pool paths) |

QEMU builds get dirty-row DMA transfers on virtio-gpu instead of the above.
Fixed defect (2026-11-22): re-creating the virtio scanout resource after the
grow-only pixel store moved used to fail (`RESOURCE_CREATE_2D` on a live
resource id) and silently degrade the session to the software backend; the
old resource is now unref'd first (`display_virtio_gpu::setup_scanout`), and
`make test-gui-resolutions` gates the backend surviving every mode switch.

## 3D acceleration

| Path | Where | Status |
|---|---|---|
| VirGL host GPU (`gles2.rs` backend) | QEMU with `virtio-gpu-gl-pci` | Implemented; manual `make run-virgl` only — host-setup dependent (macOS deliberately defaults to the non-GL device, see README) |
| Software rasterizer (`glsw.rs`) | Every target incl. boards | QEMU-verified: `make test-gl-software` (GLSL→TGSI compile, indexed draw + depth, textured quad, `glReadPixels`, `gl_error=0x0`, `accel=cpu`) |
| Mali-G610 tiler/IDVS triangles | RK3588 | **Blocked on silicon** — MCU boot + compute verified (2026-06-29), the graphics pipeline is not; triangle rasterization is CPU in every shipping config |
| Mali compute fill/present (`glaccel.rs`) | RK3588 `mali-csf` | Board-verified for `glClear` + present only |
| Mali compute shade step of the NXUI `view3d` textured models (`glaccel::shade_view3d`, shader `view3d_shade_cs`) | RK3588 `mali-csf` | **Board-untested** (2026-12-13). Per-pixel colour only; triangles stay on the CPU. Host: the shader text is interpreted against the CPU colour definition. Off at boot; after `gpu view3d on` it arms only when a 61x64 block matches the CPU bit for bit, else CPU. Gate `docs/evidence/board/2026-12-13-view3d-gpu-g1.md` |

Net: 3D content renders everywhere through the same GLES2 API, but hardware
triangle acceleration exists nowhere today. `vga 3d-status` /
`cv2.gpu_3d_probe()` report what a boot actually negotiated.

## Test gates

```sh
make test-gui-resolutions   # resolution matrix: all tiers mode-set, WM renders
                            # at scale tiers, frames increase, invalid rejected
make test-gl-software       # GLES software backend end to end (no host GPU)
make test-vga-cli-all       # native-rk3588/native-rpi mode acceptance (4K/8K caps)
make test-hvf-4k            # 4K virtio-gpu under Apple HVF
make test-nxui              # NXUI window + Python handlers (QMP keyboard)
make test-gui-chat-badge    # console-requested GUI, barcode, file append
make test-monitor-video     # demo video stream (simulated path)
```

Like the other GUI gates, the two 2026-11-22 additions are deliberately not in
`test-qemu-ci` (runtime cost); run them before display-related releases.

## Board runs still owed (do these on an Orange Pi 5B)

Record results per `docs/evidence/board/` conventions (see the run sheet
`2026-11-17-board-session-runsheet.md`):

1. **Video stream gates G0–G2** — `docs/evidence/board/2026-11-21-demo-video-g0-g1.md`,
   `2026-11-21-demo-video-g2.md`: RGA2 480×360→2880×2160 scale bench, 1080p/2K/4K
   `monitor video` at 30/60 fps with the VP2 Esmart overlay (`monitor video
   overlay on` once G1 passes).
2. **8K mode** — on an 8K panel: `vga status` (expect `8k=1`), `vga mode
   7680x4320`, `gui demo`; confirm the flip chain latches (no `flip timeout`
   UART notes) and the panel holds sync.
3. **Mali present under load** — `mali-csf` image: `gpu blit-loop 300 async`,
   then a `gui demo` cycle at 1080p and 4K watching `vga status` flush
   counters; confirms the compute present keeps up at panel rate.
4. **Resolution spot-check on real panels** — one 1080p and one 4K monitor:
   `vga mode` through the tier list with `gui demo` after each; the QEMU gate
   proves the logic, this proves the panels.
5. **Font library** (2026-11-28, `docs/gui/fonts.md`) — QEMU gate `make
   test-fonts` passes; on a board: `font list` (expect `inter  ... built-in`
   on an image built after `make font-packs`), `font sample inter`, `font
   default inter`, then an NXUI template at 1080p and 4K. Watch for text draw
   cost (4-bit blends, no glyph cache yet) and confirm a monitor screen with
   vitals is unchanged. Inter is the UI font by default since 2026-11-28
   (owner decision) on images built after `make font-packs`; this board check
   has NOT been done — `font default builtin` is the fallback.
