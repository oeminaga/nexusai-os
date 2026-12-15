# Mali-G610 Fixed Scanout Clear Diagnostic — Design

**Date:** 2026-06-25
**Status:** Hardware-disproved for clear-only `RUN_FRAGMENT`; next path is
fullscreen/draw state or IDVS/tiler-backed rendering.
**Target:** RK3588 Mali-G610 CSF with the live VOP2 framebuffer at physical
`0xE0000000`

## Goal

Make the Mali write the requested solid color directly into the framebuffer
already scanned by VOP2. The CPU must not fill the framebuffer, and the VOP2
plane address must not change.

This is a diagnostic milestone for the existing clear-only `RUN_FRAGMENT` path.
Hardware now demonstrates that this path does not produce color writeback on the
RK3588 Mali-G610 even when the CSF stream drains cleanly and the live VOP2
framebuffer is mapped correctly.

## Current evidence

- The CSF group and stream start successfully.
- The command ring drains to `QIF_OUT_EXTRACT=0x80` and the sync object is
  signalled.
- No GPU or address-space fault is reported.
- The live VOP2 render target at physical `0xE0000000` remains at the diagnostic
  sentinel value.
- CPU writes to physical `0xE0000000` are visible through the inherited VOP2
  plane.
- Adding `FINISH_FRAGMENT` with opcode `0x0B` faults immediately at
  `QIF_OUT_EXTRACT=0x28` with `CS_FATAL=0x0B49`, so it is not valid in this
  no-tiler/no-heap clear-only stream.

This proves queue transport and display scanout independently, but not GPU color
writeback. It also rules out further descriptor-bit iteration as the productive
next step.

## Architecture

Use a fixed GPU virtual address for the scanout surface and map it to physical
`0xE0000000` in the group address space. The framebuffer and render-target
descriptors reference that GPU virtual address. Descriptor, ring, synchronization,
and suspend buffers remain dynamically allocated.

The final clear-only diagnostic command stream is:

1. Load framebuffer pointer and bounds.
2. Request the fragment endpoint.
3. Run the clear-only fragment job.
4. Wait for completion and signal the sync object.

This stream is retained only as a transport/display diagnostic. It is not a
working GPU clear implementation on RK3588/G610.

The CPU clears only a small diagnostic sentinel before submission, never the
whole surface. After completion it invalidates the scanout range and reads
diagnostic pixels. VOP2 continues scanning `0xE0000000` throughout.

## Components

### Fixed physical BO mapping

Add a non-owning buffer-object constructor for a caller-provided physical range.
It allocates only GPU virtual address space; it does not allocate, free, or leak
physical memory. The resulting BO is accepted by the existing group page-table
builder.

The scanout BO must use:

- CPU virtual address: `0xE0000000` under the kernel identity map
- Physical address: `0xE0000000`
- Length: `stride_bytes * height`, rounded as required by page-table mapping
- GPU virtual address: fixed by the graphics path’s GPU-VA allocator

### Graphics submission

`clear_to_color` receives the physical scanout address instead of allocating a
separate render-target BO. It packs the render-target descriptor with the fixed
scanout BO’s GPU virtual address and includes the fixed BO in the group address
space.

The existing diagnostic FBD dump and page-table walk are retained. The walk must
show the render-target GPU VA resolving to physical `0xE0000000`.

### Display entry point

`gpu_clear` reads and validates the inherited VOP2 address. For this milestone it
requires the live plane to point at `0xE0000000`; a different address aborts
without modifying display memory.

The existing full-frame CPU fill is removed. No VOP2 register write or plane flip
is performed.

### Diagnostics

Before submission, write sentinel values to the first pixel and one pixel near
the center, then clean those cache lines. After GPU completion, invalidate and
read them back.

Success requires:

- sync object signalled;
- no CS fatal event or MMU fault;
- group page-table walk resolves the RT to `0xE0000000`;
- at least both diagnostic pixels equal the expected packed clear value;
- the visible display changes to the requested solid color.

The command reports failure if completion occurs but diagnostic pixels remain at
their sentinel values. A signalled sync object alone is not a successful render.

## Error handling

- Reject zero dimensions, overflowed surface size, or a surface larger than the
  reserved scanout window.
- Reject a live VOP2 framebuffer address other than `0xE0000000`.
- Reject an unaligned fixed physical range.
- On submission timeout or a CS/MMU fault, preserve the existing fault dump.
- Never CPU-fill the frame as a fallback; failure must remain observable.

## Testing

Host tests cover:

- construction and alignment validation of a fixed physical BO;
- GPU-VA allocation without physical allocation;
- render-target descriptor points at the fixed BO GPU VA;
- fixed-RT clear command construction remains unchanged;
- success classification requires pixel mutation, not only sync completion.

Hardware validation:

1. Boot with VOP2 scanning `0xE0000000`.
2. Run `gpu clear 0xff0000`.
3. Confirm the page-table walk ends at `PA=0xe0000000`.
4. Confirm diagnostic pixels contain the expected packed red value.
5. Confirm the display becomes solid red without a CPU-fill message or VOP2
   address change.

## Required next implementation path

One of these must replace the clear-only path:

- `RUN_FULLSCREEN` with a valid DCD register pointing at a packed `Draw`
  descriptor plus fragment shader environment/program state.
- Minimal IDVS/tiler-backed rendering with valid tiler heap/context, tile list,
  draw descriptor, and fragment shader state.

Official Mesa v10 genxml shows `RUN_FULLSCREEN` requires:

- opcode `0x08`;
- `Flags override` bits `[31:0]`;
- `Progress increment` bit `32`;
- `DCD` register selector bits `[47:40]`;
- a `Draw` descriptor containing render-target mask, blend pointer/count, and
  `Shader Environment` entries.

Until those descriptors and a real Valhall fragment shader are available, a
CSF sync signal only proves command-stream execution, not render writeback.

## Deferred work

- General support for arbitrary inherited framebuffer physical addresses.
- Double buffering and synchronization to vertical blank.
