# `medimage` — medical image processing with audit logging and encryption

- **Source:** `micropython_port/medimage.py`
- **Import:** `import medimage`
- **Native FFI:** `_medimg` (MicroPython native module bridging the kernel `nexusai_medimg_*` FFI in `src/kernel/python.rs` / `src/kernel/medimg.rs`)
- **Category:** Medical protocols

## Overview

High-level Python facade over the kernel medical-image service: blank-image creation, grayscale conversion, Gaussian blur, Sobel edge detection, DICOM parsing, and encryption/decryption at rest, with every operation audit-logged against a `user_id`. Images are single-channel grayscale. A filter never changes the image it reads: it returns a new image marked `derived` (source-image integrity, 2026-12-10). dimensions are capped at 4096×4096 pixels. The class wraps an opaque integer image handle returned by the native `_medimg` module. Two members — `encrypt()` and `get_hash()` — are stubs in this shim and always return `None`, even though the underlying kernel FFI (`nexusai_medimg_encrypt` / `nexusai_medimg_hash`) exists.

## Constants and module variables

None.

## Functions

### `image_info(image)`

- **Signature:** `image_info(image)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `image` | `MedicalImage` or `None` | — | Image to describe. |

- **Returns:** `None` (prints to the console).
- **Errors:** Prints `Image: None` if `image` is `None`; prints `Image: 0x0 (0 bytes)` if `dims()` fails. Otherwise prints `Image: <w>x<h> (<w*h> bytes)`.
- Debug helper; output reflects the single-channel grayscale size (`w*h` bytes).

## Classes

### `MedicalImage`

High-level medical image object wrapping a low-level kernel image handle. Not constructed directly — use the `create()` / `from_dicom()` / `decrypt()` static factories.

#### `__init__(handle, derived=False)`

- **Signature:** `__init__(handle, derived=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `handle` | `int` | — | Low-level image handle from `_medimg` (≥ 0). |
  | `derived` | `bool` | `False` | `True` for an image a filter made from another one; kept as the `derived` attribute. |

- **Returns:** `MedicalImage` instance.
- **Errors:** None (no handle validation).

#### `create(width, height)` — static

- **Signature:** `create(width, height)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `width` | `int` | — | Image width in pixels (max 4096). |
  | `height` | `int` | — | Image height in pixels (max 4096). |

- **Returns:** `MedicalImage` on success, `None` on error.
- **Errors:** Returns `None` when the native `_medimg.create()` returns a negative handle.
- Factory; FFI bridge to `_medimg.create`.

#### `from_dicom(data, user_id=0)` — static

- **Signature:** `from_dicom(data, user_id=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `data` | `bytes` | — | DICOM file bytes. |
  | `user_id` | `int` | `0` | User ID recorded in the audit log for this operation. |

- **Returns:** `MedicalImage` on success, `None` on error.
- **Errors:** Returns `None` when `_medimg.dicom_parse()` returns a negative handle.
- Factory; FFI bridge to `_medimg.dicom_parse`.
- **Behaviour since 2026-12-12.** A Part 10 file whose transfer syntax is Implicit VR Little Endian (what the DICOM listener writes to `/rec/dicom/`) is decoded by the bounded decoder `dicom_file::decode_image`:
  - accepted: one frame, uncompressed, unsigned samples, up to 4096×4096; MONOCHROME2 or MONOCHROME1 at 8 or 16 bits allocated, RGB at 8 bits;
  - the result is still one byte per pixel: MONOCHROME1 is inverted so larger is brighter, 8-bit values are scaled from Bits Stored to 0..255, 16-bit values are stretched linearly from the image's own minimum to its maximum (a display mapping; the stored values are not available from this API), RGB becomes BT.601 luma;
  - stricter than before for these files: anything the decoder refuses (multi-frame, signed samples, PALETTE COLOR / YBR, pixel data of the wrong length, damaged structure) now returns `None`. The older scan used to hand some of these back as an image (RGB as noise, MONOCHROME1 not inverted). The refusal code (DC01..DC11, see `docs/medical-protocols.md` section 7.3) is not passed to Python.
  - Files in other transfer syntaxes go through the older scan, unchanged. Compressed pixel data is not decoded.
  - The decoder is host-tested; this Python path through it has not been run on a device.

#### `grayscale(user_id=0)`

- **Signature:** `grayscale(user_id=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `user_id` | `int` | `0` | User ID recorded in the audit log for this operation. |

- **Returns:** `MedicalImage` — a NEW image with `derived=True`; the image it was called on is not changed.
- **Errors:** Returns `None` when `_medimg.grayscale()` fails (or the 64-image registry is full).

#### `blur(user_id=0)`

- **Signature:** `blur(user_id=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `user_id` | `int` | `0` | User ID recorded in the audit log for this operation. |

- **Returns:** `MedicalImage` — a NEW image with `derived=True`; the image it was called on is not changed.
- **Errors:** Returns `None` when `_medimg.blur()` fails (or the 64-image registry is full).

#### `sobel_edges(user_id=0)`

- **Signature:** `sobel_edges(user_id=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `user_id` | `int` | `0` | User ID recorded in the audit log for this operation. |

- **Returns:** `MedicalImage` — a NEW image with `derived=True`; the image it was called on is not changed.
- **Errors:** Returns `None` when `_medimg.sobel_edges()` fails (or the 64-image registry is full).

#### `close()`

- Frees the image's registry slot. Filters make new images, so a script that filters in a loop should close the ones it no longer needs (the registry holds 64).

#### `encrypt(user_id=0)`

- **Signature:** `encrypt(user_id=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `user_id` | `int` | `0` | User ID that would be recorded in the audit log. |

- **Returns:** Always `None`.
- **Errors:** Always fails (returns `None`).
- **STUB.** The docstring promises encrypted `bytes`, but the body ignores `user_id` and returns `None`; the in-code comment notes that production should call `_medimg.encrypt()` and return the bytes. The kernel FFI (`nexusai_medimg_encrypt`) exists but is not wired through this shim.

#### `decrypt(encrypted_data, user_id=0)` — static

- **Signature:** `decrypt(encrypted_data, user_id=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `encrypted_data` | `bytes` | — | Encrypted image bytes (as produced by a working `encrypt()`). |
  | `user_id` | `int` | `0` | User ID recorded in the audit log for this operation. |

- **Returns:** `MedicalImage` on success, `None` on error.
- **Errors:** Returns `None` when `_medimg.decrypt()` returns a negative handle.
- Factory; FFI bridge to `_medimg.decrypt`.

#### `get_hash(user_id=0)`

- **Signature:** `get_hash(user_id=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `user_id` | `int` | `0` | User ID that would be recorded in the audit log. |

- **Returns:** Always `None`.
- **Errors:** Always fails (returns `None`).
- **STUB.** The docstring promises a 32-byte HMAC-SHA256 hash, but the body ignores `user_id` and returns `None`; the in-code comment notes that production should call `_medimg.hash()`.

#### `dims()`

- **Signature:** `dims()`
- **Parameters:** None.
- **Returns:** `tuple` — `(width, height)` in pixels, or `None` on error.
- **Errors:** Returns `None` when `_medimg.dims()` fails.

#### `width` — property

- **Signature:** `width` (read-only property)
- **Returns:** `int` — image width in pixels, or `0` if `dims()` returns `None`.
- Derived from `dims()`; not stored state.

#### `height` — property

- **Signature:** `height` (read-only property)
- **Returns:** `int` — image height in pixels, or `0` if `dims()` returns `None`.
- Derived from `dims()`; not stored state.

#### `size_bytes` — property

- **Signature:** `size_bytes` (read-only property)
- **Returns:** `int` — image size in bytes (`width * height`), assuming single-channel grayscale (1 byte per pixel).
- Derived from `width * height`; falls to `0` if `dims()` failed.

## Example

```python
import medimage

# Create a blank 512x512 grayscale medical image.
img = medimage.MedicalImage.create(512, 512)
if img is None:
    print("create failed")
else:
    print("dims:", img.dims(), "size:", img.size_bytes)
    # Filters never change the source: each returns a NEW derived image.
    gray = img.grayscale(user_id=1)
    edges = gray.blur(user_id=1).sobel_edges(user_id=1)
    print(edges.derived, img.derived)   # True False
    medimage.image_info(edges)

# Parse a DICOM file with audit attribution.
dcm_img = medimage.MedicalImage.from_dicom(dicom_bytes, user_id=1)

# NOTE: encrypt() and get_hash() are stubs — they return None today.
```

## Availability (2026-12-12)

`import medimage` works on the device since this date; the module was
documented before but was not embedded in the MicroPython image. Its
natives still need a signed-in sandbox user: from the plain console
`create()` and `from_dicom()` return `None`.
