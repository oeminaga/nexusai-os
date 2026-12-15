# `gl` — OpenGL ES 2.0 / 3.0 / 3.2 graphics API

- **Source:** `micropython_port/gl.py`
- **Import:** `import gl`
- **Native FFI:** `import _camera` (accessed as `_cam`; provides both the legacy `nexusai_gl_*` and full `nexusai_gles_*` native entry points)
- **Category:** Multimedia

## Overview

`gl` exposes a Python-level OpenGL ES 2.0-compatible API backed by the kernel's
GLES implementation (`src/kernel/gles2.rs`), targeting the VirGL
hardware-accelerated pipeline (virtio-gpu-gl) on QEMU and the software
rasterizer (`glsw.rs`) as fallback. Two native back-ends are used: a legacy
minimal one (`gl_init`/`gl_clear`/`gl_draw_arrays`/`gl_swap_buffers`, used by
the colour-cube demo) and the full GLES one (`gles_*`: shaders, buffers,
textures, FBOs, compute). The full API is only available when the kernel
`gles2.rs` module is linked; capability is probed at import time by
`hasattr()` checks on the `_camera` native module. Functions that mutate state
silently no-op when the required native binding is absent; object-creation and
query entry points raise `OSError` instead. Unlike CPython GL bindings there
is no implicit error state surfaced on every call — check `get_error()`
explicitly.

## Constants and module variables

All GL constants are plain ints matching the GLES enum values, unless noted.

| Name | Value / Type | Meaning |
|---|---|---|
| `COLOR_BUFFER_BIT` | `0x01` | Clear mask: colour buffer |
| `DEPTH_BUFFER_BIT` | `0x02` | Clear mask: depth buffer |
| `STENCIL_BUFFER_BIT` | `0x04` | Clear mask: stencil buffer |
| `POINTS` | `0` | Primitive type |
| `LINES` | `1` | Primitive type |
| `LINE_STRIP` | `2` | Primitive type |
| `LINE_LOOP` | `3` | Primitive type |
| `TRIANGLES` | `4` | Primitive type |
| `TRIANGLE_STRIP` | `5` | Primitive type |
| `TRIANGLE_FAN` | `6` | Primitive type |
| `TRUE` | `1` | GL boolean true |
| `FALSE` | `0` | GL boolean false |
| `BYTE` | `0x1400` | Data type |
| `UNSIGNED_BYTE` | `0x1401` | Data type |
| `SHORT` | `0x1402` | Data type |
| `UNSIGNED_SHORT` | `0x1403` | Data type |
| `INT` | `0x1404` | Data type |
| `UNSIGNED_INT` | `0x1405` | Data type |
| `FLOAT` | `0x1406` | Data type |
| `TEXTURE_2D` | `0x0DE1` | Texture target / enable cap |
| `CULL_FACE` | `0x0B44` | Enable cap |
| `BLEND` | `0x0BE2` | Enable cap |
| `DEPTH_TEST` | `0x0B71` | Enable cap |
| `STENCIL_TEST` | `0x0B90` | Enable cap |
| `SCISSOR_TEST` | `0x0C11` | Enable cap |
| `POLYGON_OFFSET_FILL` | `0x8037` | Enable cap |
| `SAMPLE_ALPHA_TO_COVERAGE` | `0x809E` | Enable cap |
| `SAMPLE_COVERAGE` | `0x80A0` | Enable cap |
| `DITHER` | `0x0BD0` | Enable cap |
| `ZERO`, `ONE` | `0`, `1` | Blend factors |
| `SRC_COLOR` | `0x0300` | Blend factor |
| `ONE_MINUS_SRC_COLOR` | `0x0301` | Blend factor |
| `SRC_ALPHA` | `0x0302` | Blend factor |
| `ONE_MINUS_SRC_ALPHA` | `0x0303` | Blend factor |
| `DST_ALPHA` | `0x0304` | Blend factor |
| `ONE_MINUS_DST_ALPHA` | `0x0305` | Blend factor |
| `DST_COLOR` | `0x0306` | Blend factor |
| `ONE_MINUS_DST_COLOR` | `0x0307` | Blend factor |
| `SRC_ALPHA_SATURATE` | `0x0308` | Blend factor |
| `FUNC_ADD` | `0x8006` | Blend equation |
| `FUNC_SUBTRACT` | `0x800A` | Blend equation |
| `FUNC_REVERSE_SUBTRACT` | `0x800B` | Blend equation |
| `MIN`, `MAX` | `0x8007`, `0x8008` | Blend equations (EXT_blend_minmax values) |
| `NEVER` | `0x0200` | Depth/stencil function |
| `LESS` | `0x0201` | Depth/stencil function |
| `EQUAL` | `0x0202` | Depth/stencil function |
| `LEQUAL` | `0x0203` | Depth/stencil function |
| `GREATER` | `0x0204` | Depth/stencil function |
| `NOTEQUAL` | `0x0205` | Depth/stencil function |
| `GEQUAL` | `0x0206` | Depth/stencil function |
| `ALWAYS` | `0x0207` | Depth/stencil function |
| `KEEP` | `0x1E00` | Stencil op |
| `REPLACE` | `0x1E01` | Stencil op |
| `INCR` | `0x1E02` | Stencil op |
| `DECR` | `0x1E03` | Stencil op |
| `INVERT` | `0x150A` | Stencil op |
| `INCR_WRAP` | `0x8507` | Stencil op |
| `DECR_WRAP` | `0x8508` | Stencil op |
| `CW` | `0x0900` | Face winding |
| `CCW` | `0x0901` | Face winding |
| `FRONT` | `0x0404` | Face selector |
| `BACK` | `0x0405` | Face selector |
| `FRONT_AND_BACK` | `0x0408` | Face selector |
| `TEXTURE_MIN_FILTER` | `0x2801` | Texture parameter |
| `TEXTURE_MAG_FILTER` | `0x2800` | Texture parameter |
| `TEXTURE_WRAP_S` | `0x2802` | Texture parameter |
| `TEXTURE_WRAP_T` | `0x2803` | Texture parameter |
| `NEAREST` | `0x2600` | Texture filter |
| `LINEAR` | `0x2601` | Texture filter |
| `NEAREST_MIPMAP_NEAREST` | `0x2700` | Texture filter |
| `LINEAR_MIPMAP_NEAREST` | `0x2701` | Texture filter |
| `NEAREST_MIPMAP_LINEAR` | `0x2702` | Texture filter |
| `LINEAR_MIPMAP_LINEAR` | `0x2703` | Texture filter |
| `REPEAT` | `0x2901` | Texture wrap mode |
| `CLAMP_TO_EDGE` | `0x812F` | Texture wrap mode |
| `MIRRORED_REPEAT` | `0x8370` | Texture wrap mode |
| `TEXTURE0`–`TEXTURE7` | `0x84C0`–`0x84C7` | Texture units |
| `ALPHA` | `0x1906` | Pixel format |
| `LUMINANCE` | `0x1909` | Pixel format |
| `LUMINANCE_ALPHA` | `0x190A` | Pixel format |
| `RGB` | `0x1907` | Pixel format |
| `RGBA` | `0x1908` | Pixel format |
| `DEPTH_COMPONENT` | `0x1902` | Pixel/attachment format |
| `DEPTH_COMPONENT16` | `0x81A5` | Depth renderbuffer format |
| `DEPTH_COMPONENT24` | `0x81A6` | Depth renderbuffer format |
| `DEPTH_COMPONENT32F` | `0x8CAC` | Depth renderbuffer format |
| `DEPTH24_STENCIL8` | `0x88F0` | Depth-stencil format |
| `R8` | `0x8229` | Internal format |
| `RG8` | `0x822B` | Internal format |
| `RGB8` | `0x8051` | Internal format |
| `RGBA8` | `0x8058` | Internal format |
| `RGBA4` | `0x8056` | Internal format |
| `RGB565` | `0x8D62` | Internal format |
| `RGB5_A1` | `0x8057` | Internal format |
| `SRGB8` | `0x8C41` | Internal format |
| `SRGB8_ALPHA8` | `0x8C43` | Internal format |
| `VERTEX_SHADER` | `0x8B31` | Shader type |
| `FRAGMENT_SHADER` | `0x8B30` | Shader type |
| `COMPUTE_SHADER` | `0x91B9` | Shader type (ES 3.1+); also assigned a second time later in the file (same value) |
| `COMPILE_STATUS` | `0x8B81` | Shader query param |
| `LINK_STATUS` | `0x8B82` | Program query param |
| `DELETE_STATUS` | `0x8B80` | Shader/program query param |
| `SHADER_TYPE` | `0x8B4F` | Shader query param |
| `INFO_LOG_LENGTH` | `0x8B84` | Shader/program query param |
| `ACTIVE_UNIFORMS` | `0x8B86` | Program query param |
| `ACTIVE_ATTRIBUTES` | `0x8B89` | Program query param |
| `ARRAY_BUFFER` | `0x8892` | Buffer target |
| `ELEMENT_ARRAY_BUFFER` | `0x8893` | Buffer target |
| `UNIFORM_BUFFER` | `0x8A11` | Buffer target |
| `STATIC_DRAW` | `0x88E4` | Buffer usage hint |
| `DYNAMIC_DRAW` | `0x88E8` | Buffer usage hint |
| `STREAM_DRAW` | `0x88E0` | Buffer usage hint |
| `FRAMEBUFFER` | `0x8D40` | FBO target |
| `READ_FRAMEBUFFER` | `0x8CA8` | FBO target |
| `DRAW_FRAMEBUFFER` | `0x8CA9` | FBO target |
| `RENDERBUFFER` | `0x8D41` | Renderbuffer target |
| `COLOR_ATTACHMENT0` | `0x8CE0` | FBO attachment point |
| `DEPTH_ATTACHMENT` | `0x8D00` | FBO attachment point |
| `STENCIL_ATTACHMENT` | `0x8D20` | FBO attachment point |
| `DEPTH_STENCIL_ATTACHMENT` | `0x821A` | FBO attachment point |
| `FRAMEBUFFER_COMPLETE` | `0x8CD5` | FBO status |
| `NO_ERROR` | `0` | GL error code |
| `INVALID_ENUM` | `0x0500` | GL error code |
| `INVALID_VALUE` | `0x0501` | GL error code |
| `INVALID_OPERATION` | `0x0502` | GL error code |
| `OUT_OF_MEMORY` | `0x0505` | GL error code |
| `PACK_ALIGNMENT` | `0x0D05` | Pixel store parameter |
| `UNPACK_ALIGNMENT` | `0x0CF5` | Pixel store parameter |
| `SHADER_STORAGE_BUFFER` | `0x90D2` | Buffer target (ES 3.1+) |
| `SHADER_STORAGE_BARRIER_BIT` | `0x00002000` | Memory barrier bit |
| `BUFFER_UPDATE_BARRIER_BIT` | `0x00000200` | Memory barrier bit |
| `ALL_BARRIER_BITS` | `0xFFFFFFFF` | Memory barrier mask |
| `VERSION` | `'VERSION'` (str) | String-query selector for `get_string()` |
| `RENDERER` | `'RENDERER'` (str) | String-query selector for `get_string()` |
| `VENDOR` | `'VENDOR'` (str) | String-query selector for `get_string()` |
| `GL_VERSION` | `'OpenGL ES 2.0 (NexusAI VirGL)'` (str) | Reported version string |
| `GL_RENDERER` | `'NexusAI VirGL'` (str) | Reported renderer string |
| `GL_VENDOR` | `'NexusAI'` (str) | Reported vendor string |

Module-level private state (informational): `_HAS_NATIVE`, `_HAS_GPU_3D`,
`_HAS_GL`, `_HAS_GLES` (booleans probing `_camera` for `sw_render_cube`,
`gpu_3d_status`, `gl_init`, `gles_init` respectively; all `False` if
`import _camera` fails).

## Functions

Unless noted otherwise, state-mutating functions silently do nothing when the
required native back-end is absent (legacy functions check `_HAS_GL`, full-GLES
functions check `_HAS_GLES`); creation/query functions raise `OSError` via the
internal `_require_gles()` guard.

### `array(fmt, data)`

- **Signature:** `array(fmt, data)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `fmt` | str | — | Pack format; only `'f'` (little-endian float32) is supported |
  | `data` | list/tuple of numbers | — | Values to pack |

- **Returns:** `bytes` — packed binary buffer suitable for `draw_arrays()`/`buffer_data()`.
- **Errors:** `ValueError` if `fmt != 'f'`.
- Pure-Python helper around `struct.pack('<%df', ...)`; no FFI involved.

### `init()`

- **Signature:** `init()`
- **Parameters:** none.
- **Returns:** `None`.
- **Errors:** `OSError('GL native bindings not available')` if the legacy GL back-end is missing.
- Legacy back-end: initialises the hardware GL context at the current display resolution. Raises if VirGL is not available.

### `shutdown()`

- **Signature:** `shutdown()`
- **Parameters:** none.
- **Returns:** `None`.
- **Errors:** none (no-op if back-end absent).
- Legacy back-end: releases the GL context and frees GPU resources.

### `is_active()`

- **Signature:** `is_active()`
- **Parameters:** none.
- **Returns:** `bool` — `True` if the legacy GL context is currently initialised; `False` if the back-end is absent.
- Legacy back-end.

### `clear_color(r, g, b, a=1.0)`

- **Signature:** `clear_color(r, g, b, a=1.0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `r` | number | — | Red component, 0.0–1.0 (coerced via `float()`) |
  | `g` | number | — | Green component, 0.0–1.0 |
  | `b` | number | — | Blue component, 0.0–1.0 |
  | `a` | number | `1.0` | Alpha component, 0.0–1.0 |

- **Returns:** `None` (no-op if back-end absent).
- Legacy back-end: sets the colour used by `clear()`.

### `clear(mask=COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT)`

- **Signature:** `clear(mask=COLOR_BUFFER_BIT | DEPTH_BUFFER_BIT)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `mask` | int | `COLOR_BUFFER_BIT \| DEPTH_BUFFER_BIT` (`0x03`) | Bitmask of `COLOR_BUFFER_BIT` / `DEPTH_BUFFER_BIT` (and/or `STENCIL_BUFFER_BIT`) |

- **Returns:** `None` (no-op if back-end absent).
- Legacy back-end.

### `viewport(x, y, width, height)`

- **Signature:** `viewport(x, y, width, height)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `x`, `y` | number | — | Lower-left corner in pixels (coerced via `int()`) |
  | `width`, `height` | number | — | Size in pixels |

- **Returns:** `None` (no-op if back-end absent).
- Legacy back-end.

### `draw_arrays(mode, vertex_data)`

- **Signature:** `draw_arrays(mode, vertex_data)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `mode` | int | — | Primitive type: one of `POINTS`, `LINES`, `TRIANGLES`, etc. |
  | `vertex_data` | bytes | — | Packed f32 buffer, 8 floats per vertex: `x, y, z, w, r, g, b, a` |

- **Returns:** `int` — number of vertices drawn.
- **Errors:** `OSError('GL not available')` if the legacy back-end is absent.
- Legacy back-end; fixed interleaved vertex layout, unlike the full `draw_arrays_gles()`.

### `swap_buffers()`

- **Signature:** `swap_buffers()`
- **Parameters:** none.
- **Returns:** `None` (no-op if back-end absent).
- Legacy back-end: presents the rendered frame to the display.

### `get_size()`

- **Signature:** `get_size()`
- **Parameters:** none.
- **Returns:** `(width, height)` tuple of the current GL framebuffer; `(0, 0)` if the back-end is absent.
- Legacy back-end.

### `is_available()`

- **Signature:** `is_available()`
- **Parameters:** none.
- **Returns:** `bool` — `True` when the legacy GL native bindings are present (regardless of hardware readiness).
- Pure capability probe; does not touch the GPU.

### `get_string(name)`

- **Signature:** `get_string(name)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `name` | str | — | One of `VERSION`, `RENDERER`, `VENDOR` |

- **Returns:** `str` — `GL_VERSION` / `GL_RENDERER` / `GL_VENDOR` respectively; `''` for any other name.
- Returns fixed strings, not driver-queried values.

### `get_status()`

- **Signature:** `get_status()`
- **Parameters:** none.
- **Returns:** `dict` with keys:
  - `available` (bool): legacy GL bindings present,
  - `active` (bool): context initialised (`is_active()`),
  - `mode` (`'hardware'` or `'software'`),
  - `renderer`, `version` (str): the fixed `GL_RENDERER`/`GL_VERSION` strings,
  - `hardware_ready` (bool): VirGL feature available **and** guest submit working,
  - `hardware_feature` (str): feature string from `_cam.gpu_3d_status()`,
  - `hardware_probe_ok` (bool): guest-submit probe result.
- If the GPU-3D probe is unavailable or raises, reports `ready=False`, `feature='unavailable'`, `guest_submit=False`.

### `render_cube_demo(frames=30, fps=30)`

- **Signature:** `render_cube_demo(frames=30, fps=30)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `frames` | int | `30` | Number of animation frames (documented range 1–600) |
  | `fps` | int | `30` | Target frame rate (documented range 1–60) |

- **Returns:** `int` — number of frames actually rendered; `0` if the native demo (`_cam.sw_render_cube`) is unavailable.
- Legacy/demo back-end: renders a spinning colour cube directly to the framebuffer.

### `gles_init()`

- **Signature:** `gles_init()`
- **Parameters:** none.
- **Returns:** nothing on this image — `_camera` exports no GLES bindings, so the call always raises (below).
- **Errors:** `OSError('Full GLES native bindings not available')` if the full back-end is absent.
- Full back-end: initialises the GLES 2.0 context.

### `gles_shutdown()`

- **Signature:** `gles_shutdown()`
- **Parameters:** none.
- **Returns:** `None` (no-op if back-end absent).
- Full back-end: releases the GLES context.

### `enable(cap)`

- **Signature:** `enable(cap)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `cap` | int | — | Capability: `BLEND`, `DEPTH_TEST`, `CULL_FACE`, `TEXTURE_2D`, etc. |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glEnable`.

### `disable(cap)`

- **Signature:** `disable(cap)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `cap` | int | — | Capability constant (see `enable`) |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glDisable`.

### `blend_func(sfactor, dfactor)`

- **Signature:** `blend_func(sfactor, dfactor)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `sfactor` | int | — | Source blend factor (`SRC_ALPHA`, `ONE`, …) |
  | `dfactor` | int | — | Destination blend factor (`ONE_MINUS_SRC_ALPHA`, …) |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glBlendFunc`.

### `blend_func_separate(src_rgb, dst_rgb, src_a, dst_a)`

- **Signature:** `blend_func_separate(src_rgb, dst_rgb, src_a, dst_a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `src_rgb` | int | — | Source factor for RGB |
  | `dst_rgb` | int | — | Destination factor for RGB |
  | `src_a` | int | — | Source factor for alpha |
  | `dst_a` | int | — | Destination factor for alpha |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glBlendFuncSeparate`.

### `blend_equation(mode)`

- **Signature:** `blend_equation(mode)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `mode` | int | — | `FUNC_ADD`, `FUNC_SUBTRACT`, `FUNC_REVERSE_SUBTRACT`, `MIN`, `MAX` |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glBlendEquation`.

### `blend_color(r, g, b, a)`

- **Signature:** `blend_color(r, g, b, a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `r`, `g`, `b`, `a` | number | — | Blend colour, 0.0–1.0 (coerced via `float()`) |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glBlendColor`.

### `color_mask(r, g, b, a)`

- **Signature:** `color_mask(r, g, b, a)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `r`, `g`, `b`, `a` | number | — | Per-channel write enable (coerced via `int()`; use `TRUE`/`FALSE`) |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glColorMask`.

### `depth_func(func)`

- **Signature:** `depth_func(func)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `func` | int | — | Depth test function: `LESS`, `LEQUAL`, `ALWAYS`, etc. |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glDepthFunc`.

### `depth_mask(flag)`

- **Signature:** `depth_mask(flag)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `flag` | number | — | Depth write enable (`TRUE`/`FALSE`, coerced via `int()`) |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glDepthMask`.

### `depth_rangef(n, f)`

- **Signature:** `depth_rangef(n, f)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n` | number | — | Near mapping, 0.0–1.0 (coerced via `float()`) |
  | `f` | number | — | Far mapping, 0.0–1.0 |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glDepthRangef`.

### `stencil_func(func, ref, mask)`

- **Signature:** `stencil_func(func, ref, mask)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `func` | int | — | Stencil test function (`ALWAYS`, `NOTEQUAL`, …) |
  | `ref` | int | — | Reference value |
  | `mask` | int | — | Comparison mask |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glStencilFunc`.

### `stencil_op(sfail, dpfail, dppass)`

- **Signature:** `stencil_op(sfail, dpfail, dppass)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `sfail` | int | — | Op when stencil test fails (`KEEP`, `REPLACE`, `INCR`, …) |
  | `dpfail` | int | — | Op when stencil passes but depth fails |
  | `dppass` | int | — | Op when both pass |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glStencilOp`.

### `stencil_mask(mask)`

- **Signature:** `stencil_mask(mask)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `mask` | int | — | Stencil write mask |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glStencilMask`.

### `cull_face(mode)`

- **Signature:** `cull_face(mode)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `mode` | int | — | `FRONT`, `BACK`, or `FRONT_AND_BACK` |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glCullFace`.

### `front_face(mode)`

- **Signature:** `front_face(mode)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `mode` | int | — | Winding: `CW` or `CCW` |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glFrontFace`.

### `line_width(w)`

- **Signature:** `line_width(w)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `w` | number | — | Line width in pixels (coerced via `float()`) |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glLineWidth`.

### `polygon_offset(factor, units)`

- **Signature:** `polygon_offset(factor, units)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `factor` | number | — | Scale factor for depth offset (coerced via `float()`) |
  | `units` | number | — | Constant depth offset in units |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glPolygonOffset`; pairs with `POLYGON_OFFSET_FILL` cap.

### `clear_depthf(d)`

- **Signature:** `clear_depthf(d)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `d` | number | — | Clear value for the depth buffer, 0.0–1.0 |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glClearDepthf`.

### `clear_stencil(s)`

- **Signature:** `clear_stencil(s)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `s` | int | — | Clear value for the stencil buffer |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glClearStencil`.

### `create_shader(shader_type)`

- **Signature:** `create_shader(shader_type)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `shader_type` | int | — | `VERTEX_SHADER`, `FRAGMENT_SHADER`, or `COMPUTE_SHADER` |

- **Returns:** `int` — shader object id.
- **Errors:** `OSError` if the full back-end is absent.

### `delete_shader(shader)`

- **Signature:** `delete_shader(shader)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `shader` | int | — | Shader id from `create_shader()` |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glDeleteShader`.

### `shader_source(shader, source)`

- **Signature:** `shader_source(shader, source)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `shader` | int | — | Shader id |
  | `source` | str or bytes | — | GLSL source; a `str` is UTF-8 encoded before passing to the native side |

- **Returns:** `None`.
- **Errors:** `OSError` if the full back-end is absent.

### `compile_shader(shader)`

- **Signature:** `compile_shader(shader)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `shader` | int | — | Shader id |

- **Returns:** `None`.
- **Errors:** `OSError` if the full back-end is absent.
- Compile success is queried afterwards via `get_shaderiv(shader, COMPILE_STATUS)`.

### `get_shaderiv(shader, pname)`

- **Signature:** `get_shaderiv(shader, pname)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `shader` | int | — | Shader id |
  | `pname` | int | — | Query: `COMPILE_STATUS`, `SHADER_TYPE`, `DELETE_STATUS`, `INFO_LOG_LENGTH`, … |

- **Returns:** `int` — parameter value (`TRUE`/`FALSE` for status queries).
- **Errors:** `OSError` if the full back-end is absent.

### `create_program()`

- **Signature:** `create_program()`
- **Parameters:** none.
- **Returns:** `int` — program object id.
- **Errors:** `OSError` if the full back-end is absent.

### `delete_program(program)`

- **Signature:** `delete_program(program)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `program` | int | — | Program id from `create_program()` |

- **Returns:** `None` (no-op if back-end absent).

### `attach_shader(program, shader)`

- **Signature:** `attach_shader(program, shader)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `program` | int | — | Program id |
  | `shader` | int | — | Compiled shader id to attach |

- **Returns:** `None`.
- **Errors:** `OSError` if the full back-end is absent.

### `link_program(program)`

- **Signature:** `link_program(program)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `program` | int | — | Program id |

- **Returns:** `None`.
- **Errors:** `OSError` if the full back-end is absent.
- Link success is queried via `get_programiv(program, LINK_STATUS)`.

### `use_program(program)`

- **Signature:** `use_program(program)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `program` | int | — | Linked program id (0 for none) |

- **Returns:** `None` (no-op if back-end absent).

### `get_programiv(program, pname)`

- **Signature:** `get_programiv(program, pname)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `program` | int | — | Program id |
  | `pname` | int | — | Query: `LINK_STATUS`, `ACTIVE_UNIFORMS`, `ACTIVE_ATTRIBUTES`, … |

- **Returns:** `int` — parameter value.
- **Errors:** `OSError` if the full back-end is absent.

### `get_attrib_location(program, name)`

- **Signature:** `get_attrib_location(program, name)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `program` | int | — | Linked program id |
  | `name` | str or bytes | — | Attribute name; a `str` is UTF-8 encoded first |

- **Returns:** `int` — attribute location, or `-1` if not found.
- **Errors:** `OSError` if the full back-end is absent.

### `get_uniform_location(program, name)`

- **Signature:** `get_uniform_location(program, name)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `program` | int | — | Linked program id |
  | `name` | str or bytes | — | Uniform name; a `str` is UTF-8 encoded first |

- **Returns:** `int` — uniform location, or `-1` if not found/inactive.
- **Errors:** `OSError` if the full back-end is absent.

### `uniform1f(loc, v0)`

- **Signature:** `uniform1f(loc, v0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `loc` | int | — | Uniform location from `get_uniform_location()` |
  | `v0` | number | — | Value (coerced via `float()`) |

- **Returns:** `None` (no-op if back-end absent).

### `uniform2f(loc, v0, v1)`

- **Signature:** `uniform2f(loc, v0, v1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `loc` | int | — | Uniform location |
  | `v0`, `v1` | number | — | Components (coerced via `float()`) |

- **Returns:** `None` (no-op if back-end absent).

### `uniform3f(loc, v0, v1, v2)`

- **Signature:** `uniform3f(loc, v0, v1, v2)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `loc` | int | — | Uniform location |
  | `v0`, `v1`, `v2` | number | — | Components (coerced via `float()`) |

- **Returns:** `None` (no-op if back-end absent).

### `uniform4f(loc, v0, v1, v2, v3)`

- **Signature:** `uniform4f(loc, v0, v1, v2, v3)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `loc` | int | — | Uniform location |
  | `v0`–`v3` | number | — | Components (coerced via `float()`) |

- **Returns:** `None` (no-op if back-end absent).

### `uniform1i(loc, v0)`

- **Signature:** `uniform1i(loc, v0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `loc` | int | — | Uniform location |
  | `v0` | number | — | Integer value / texture unit (coerced via `int()`) |

- **Returns:** `None` (no-op if back-end absent).

### `uniform_matrix4fv(loc, count, transpose, data)`

- **Signature:** `uniform_matrix4fv(loc, count, transpose, data)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `loc` | int | — | Uniform location |
  | `count` | int | — | Number of matrices |
  | `transpose` | number | — | Non-zero to transpose (GL ES spec requires `FALSE`) |
  | `data` | list/tuple of floats or bytes | — | 16·`count` f32 values; lists/tuples are packed little-endian via `struct` |

- **Returns:** `None`.
- **Errors:** `OSError` if the full back-end is absent.

### `gen_buffers(n=1)`

- **Signature:** `gen_buffers(n=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n` | int | `1` | Number of buffer ids to generate |

- **Returns:** `list[int]` — buffer ids (unpacked from the native u32 array).
- **Errors:** `OSError` if the full back-end is absent.

### `delete_buffers(ids)`

- **Signature:** `delete_buffers(ids)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `ids` | int or list[int] | — | Buffer id(s); a bare int is wrapped in a list |

- **Returns:** `None` (no-op if back-end absent).

### `bind_buffer(target, buffer)`

- **Signature:** `bind_buffer(target, buffer)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | — | `ARRAY_BUFFER`, `ELEMENT_ARRAY_BUFFER`, `UNIFORM_BUFFER`, … |
  | `buffer` | int | — | Buffer id (0 to unbind) |

- **Returns:** `None` (no-op if back-end absent).

### `buffer_data(target, data, usage=STATIC_DRAW)`

- **Signature:** `buffer_data(target, data, usage=STATIC_DRAW)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | — | Buffer target (must match the bound buffer) |
  | `data` | bytes, list, or tuple | — | Payload; lists/tuples are packed as little-endian f32 |
  | `usage` | int | `STATIC_DRAW` | Usage hint: `STATIC_DRAW`, `DYNAMIC_DRAW`, `STREAM_DRAW` |

- **Returns:** `None`.
- **Errors:** `OSError` if the full back-end is absent.

### `buffer_sub_data(target, offset, data)`

- **Signature:** `buffer_sub_data(target, offset, data)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | — | Buffer target |
  | `offset` | int | — | Byte offset into the buffer |
  | `data` | bytes, list, or tuple | — | Replacement data; lists/tuples are packed as f32 |

- **Returns:** `None`.
- **Errors:** `OSError` if the full back-end is absent.

### `enable_vertex_attrib_array(index)`

- **Signature:** `enable_vertex_attrib_array(index)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `index` | int | — | Attribute location from `get_attrib_location()` |

- **Returns:** `None` (no-op if back-end absent).

### `disable_vertex_attrib_array(index)`

- **Signature:** `disable_vertex_attrib_array(index)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `index` | int | — | Attribute location |

- **Returns:** `None` (no-op if back-end absent).

### `vertex_attrib_pointer(index, size, type_, normalized, stride, offset)`

- **Signature:** `vertex_attrib_pointer(index, size, type_, normalized, stride, offset)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `index` | int | — | Attribute location |
  | `size` | int | — | Components per attribute (1–4) |
  | `type_` | int | — | Component type (`FLOAT`, `UNSIGNED_BYTE`, …) |
  | `normalized` | number | — | Normalize fixed-point values (`TRUE`/`FALSE`) |
  | `stride` | int | — | Byte stride between vertices (0 = tightly packed) |
  | `offset` | int | — | Byte offset of the first component in the bound buffer |

- **Returns:** `None`.
- **Errors:** `OSError` if the full back-end is absent.
- Note: named `type_` (with underscore) in Python to avoid the `type` builtin.

### `gen_textures(n=1)`

- **Signature:** `gen_textures(n=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n` | int | `1` | Number of texture ids to generate |

- **Returns:** `list[int]` — texture ids.
- **Errors:** `OSError` if the full back-end is absent.

### `delete_textures(ids)`

- **Signature:** `delete_textures(ids)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `ids` | int or list[int] | — | Texture id(s); a bare int is wrapped in a list |

- **Returns:** `None` (no-op if back-end absent).

### `bind_texture(target, texture)`

- **Signature:** `bind_texture(target, texture)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | — | `TEXTURE_2D` |
  | `texture` | int | — | Texture id (0 to unbind) |

- **Returns:** `None` (no-op if back-end absent).

### `active_texture(unit)`

- **Signature:** `active_texture(unit)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `unit` | int | — | Texture unit: `TEXTURE0` + n |

- **Returns:** `None` (no-op if back-end absent).

### `tex_image_2d(target, level, internal_format, width, height, border, format_, type_, data=None)`

- **Signature:** `tex_image_2d(target, level, internal_format, width, height, border, format_, type_, data=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | — | `TEXTURE_2D` |
  | `level` | int | — | Mipmap level (0 = base) |
  | `internal_format` | int | — | `RGBA8`, `RGB565`, `DEPTH_COMPONENT16`, … |
  | `width`, `height` | int | — | Texture size in pixels |
  | `border` | int | — | Must be 0 in GLES |
  | `format_` | int | — | Pixel data format (`RGBA`, `RGB`, …) |
  | `type_` | int | — | Pixel data type (`UNSIGNED_BYTE`, …) |
  | `data` | bytes, list, tuple, or None | `None` | Pixel payload; lists/tuples are converted via `bytes()`; `None`/empty uploads no data (allocation only) |

- **Returns:** `None`.
- **Errors:** `OSError` if the full back-end is absent.

### `tex_parameteri(target, pname, param)`

- **Signature:** `tex_parameteri(target, pname, param)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | — | `TEXTURE_2D` |
  | `pname` | int | — | `TEXTURE_MIN_FILTER`, `TEXTURE_MAG_FILTER`, `TEXTURE_WRAP_S`, `TEXTURE_WRAP_T` |
  | `param` | int | — | Filter (`NEAREST`, `LINEAR`, mipmap modes) or wrap (`REPEAT`, `CLAMP_TO_EDGE`, `MIRRORED_REPEAT`) |

- **Returns:** `None` (no-op if back-end absent).

### `generate_mipmap(target)`

- **Signature:** `generate_mipmap(target)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | — | `TEXTURE_2D` |

- **Returns:** `None` (no-op if back-end absent).

### `pixel_storei(pname, param)`

- **Signature:** `pixel_storei(pname, param)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `pname` | int | — | `PACK_ALIGNMENT` or `UNPACK_ALIGNMENT` |
  | `param` | int | — | Alignment: 1, 2, 4, or 8 |

- **Returns:** `None` (no-op if back-end absent).

### `read_pixels(x, y, w, h, format_=None, type_=None)`

- **Signature:** `read_pixels(x, y, w, h, format_=None, type_=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `x`, `y` | number | — | Lower-left corner of the read rectangle |
  | `w`, `h` | number | — | Rectangle size in pixels |
  | `format_` | int or None | `RGBA` | Pixel format; buffer is sized as RGBA8 regardless |
  | `type_` | int or None | `UNSIGNED_BYTE` | Pixel type |

- **Returns:** `bytearray` — `w*h*4` bytes of RGBA8 pixel data.
- **Errors:** `OSError` if the full back-end is absent.

### `bind_buffer_base(target, index, buffer)`

- **Signature:** `bind_buffer_base(target, index, buffer)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | — | e.g. `SHADER_STORAGE_BUFFER` |
  | `index` | int | — | Binding point index |
  | `buffer` | int | — | Buffer id |

- **Returns:** `None` (no-op if back-end absent).
- ES 3.1+ indexed binding, used with compute shaders.

### `dispatch_compute(num_groups_x, num_groups_y=1, num_groups_z=1)`

- **Signature:** `dispatch_compute(num_groups_x, num_groups_y=1, num_groups_z=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `num_groups_x` | int | — | Work groups in X |
  | `num_groups_y` | int | `1` | Work groups in Y |
  | `num_groups_z` | int | `1` | Work groups in Z |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glDispatchCompute` (ES 3.1+ compute shaders).

### `memory_barrier(barriers)`

- **Signature:** `memory_barrier(barriers)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `barriers` | int | — | Bitmask: `SHADER_STORAGE_BARRIER_BIT`, `BUFFER_UPDATE_BARRIER_BIT`, `ALL_BARRIER_BITS`, … |

- **Returns:** `None` (no-op if back-end absent).
- Maps to `glMemoryBarrier`.

### `gen_framebuffers(n=1)`

- **Signature:** `gen_framebuffers(n=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n` | int | `1` | Number of FBO ids to generate |

- **Returns:** `list[int]` — framebuffer ids.
- **Errors:** `OSError` if the full back-end is absent.

### `bind_framebuffer(target, fb)`

- **Signature:** `bind_framebuffer(target, fb)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | — | `FRAMEBUFFER`, `READ_FRAMEBUFFER`, or `DRAW_FRAMEBUFFER` |
  | `fb` | int | — | FBO id (0 for the default framebuffer) |

- **Returns:** `None` (no-op if back-end absent).

### `framebuffer_texture_2d(target, attachment, tex_target, texture, level=0)`

- **Signature:** `framebuffer_texture_2d(target, attachment, tex_target, texture, level=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | — | `FRAMEBUFFER` |
  | `attachment` | int | — | `COLOR_ATTACHMENT0`, `DEPTH_ATTACHMENT`, … |
  | `tex_target` | int | — | `TEXTURE_2D` |
  | `texture` | int | — | Texture id |
  | `level` | int | `0` | Mipmap level |

- **Returns:** `None`.
- **Errors:** `OSError` if the full back-end is absent.

### `check_framebuffer_status(target=FRAMEBUFFER)`

- **Signature:** `check_framebuffer_status(target=FRAMEBUFFER)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | `FRAMEBUFFER` | FBO target to check |

- **Returns:** `int` — status; `FRAMEBUFFER_COMPLETE` (`0x8CD5`) when ready.
- **Errors:** `OSError` if the full back-end is absent.

### `gen_renderbuffers(n=1)`

- **Signature:** `gen_renderbuffers(n=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n` | int | `1` | Number of renderbuffer ids to generate |

- **Returns:** `list[int]` — renderbuffer ids.
- **Errors:** `OSError` if the full back-end is absent.

### `bind_renderbuffer(target, rbo)`

- **Signature:** `bind_renderbuffer(target, rbo)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | — | `RENDERBUFFER` |
  | `rbo` | int | — | Renderbuffer id (0 to unbind) |

- **Returns:** `None` (no-op if back-end absent).

### `renderbuffer_storage(target, internal_format, width, height)`

- **Signature:** `renderbuffer_storage(target, internal_format, width, height)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | int | — | `RENDERBUFFER` |
  | `internal_format` | int | — | `RGBA8`, `DEPTH_COMPONENT16`, `DEPTH24_STENCIL8`, … |
  | `width`, `height` | int | — | Storage size in pixels |

- **Returns:** `None`.
- **Errors:** `OSError` if the full back-end is absent.

### `draw_arrays_gles(mode, first, count)`

- **Signature:** `draw_arrays_gles(mode, first, count)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `mode` | int | — | Primitive type (`TRIANGLES`, …) |
  | `first` | int | — | Index of the first vertex |
  | `count` | int | — | Number of vertices to draw |

- **Returns:** `None` (no-op if back-end absent).
- Full-API `glDrawArrays` with explicit `first`/`count`, using attribute state set by `vertex_attrib_pointer()` (contrast with the legacy `draw_arrays()`).

### `draw_elements(mode, count, type_, offset=0)`

- **Signature:** `draw_elements(mode, count, type_, offset=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `mode` | int | — | Primitive type |
  | `count` | int | — | Number of indices to draw |
  | `type_` | int | — | Index type: `UNSIGNED_BYTE` or `UNSIGNED_SHORT` |
  | `offset` | int | `0` | Byte offset into the bound `ELEMENT_ARRAY_BUFFER` |

- **Returns:** `None` (no-op if back-end absent).

### `draw_arrays_instanced(mode, first, count, instance_count)`

- **Signature:** `draw_arrays_instanced(mode, first, count, instance_count)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `mode` | int | — | Primitive type |
  | `first` | int | — | First vertex |
  | `count` | int | — | Vertices per instance |
  | `instance_count` | int | — | Number of instances |

- **Returns:** `None` (no-op if back-end absent).
- ES 3.0 `glDrawArraysInstanced`.

### `gen_vertex_arrays(n=1)`

- **Signature:** `gen_vertex_arrays(n=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `n` | int | `1` | Number of VAO ids to generate |

- **Returns:** `list[int]` — vertex array ids.
- **Errors:** `OSError` if the full back-end is absent.
- ES 3.0 `glGenVertexArrays`.

### `bind_vertex_array(vao)`

- **Signature:** `bind_vertex_array(vao)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `vao` | int | — | VAO id (0 for the default vertex array) |

- **Returns:** `None` (no-op if back-end absent).

### `flush()`

- **Signature:** `flush()`
- **Parameters:** none.
- **Returns:** `None` (no-op if back-end absent).
- Maps to `glFlush`.

### `finish()`

- **Signature:** `finish()`
- **Parameters:** none.
- **Returns:** `None` (no-op if back-end absent).
- Maps to `glFinish` — blocks until all queued commands complete.

### `get_error()`

- **Signature:** `get_error()`
- **Parameters:** none.
- **Returns:** `int` — current GL error code (`NO_ERROR`, `INVALID_ENUM`, …); `NO_ERROR` (0) if the back-end is absent.
- The module does not raise on GL errors; poll this after suspect calls.

### `get_integerv(pname)`

- **Signature:** `get_integerv(pname)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `pname` | int | — | Integer state variable to query |

- **Returns:** `int` — the queried value; `0` if the back-end is absent.

## Classes

None. The module is function-only; GL objects (shaders, programs, buffers,
textures, framebuffers, renderbuffers, VAOs) are represented as integer ids,
matching C GLES rather than an object-oriented binding.

## Example

Short shader-based triangle using the full GLES back-end (adapted from the
module docstring):

```python
import gl

gl.gles_init()
vs = gl.create_shader(gl.VERTEX_SHADER)
gl.shader_source(vs, "attribute vec4 p; void main(){ gl_Position = p; }")
gl.compile_shader(vs)

fs = gl.create_shader(gl.FRAGMENT_SHADER)
gl.shader_source(fs, "void main(){ gl_FragColor = vec4(1.0, 0.5, 0.2, 1.0); }")
gl.compile_shader(fs)

prog = gl.create_program()
gl.attach_shader(prog, vs)
gl.attach_shader(prog, fs)
gl.link_program(prog)
gl.use_program(prog)

vbo = gl.gen_buffers()[0]
gl.bind_buffer(gl.ARRAY_BUFFER, vbo)
verts = [-0.5, -0.5, 0.0,  0.5, -0.5, 0.0,  0.0, 0.5, 0.0]
gl.buffer_data(gl.ARRAY_BUFFER, verts, gl.STATIC_DRAW)

loc = gl.get_attrib_location(prog, b"p")
gl.enable_vertex_attrib_array(loc)
gl.vertex_attrib_pointer(loc, 3, gl.FLOAT, gl.FALSE, 0, 0)

gl.clear_color(0.1, 0.1, 0.3, 1.0)
gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT)
gl.draw_arrays_gles(gl.TRIANGLES, 0, 3)
gl.finish()
```

Minimal legacy-backend clear-and-swap, also from the docstring:

```python
import gl

gl.init()
gl.clear_color(0.1, 0.1, 0.3, 1.0)
gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT)
gl.swap_buffers()
gl.shutdown()
```
