# `skimage` — lightweight scikit-image-style image processing for MicroPython

- **Source:** `micropython_port/skimage.py`
- **Import:** `import skimage`
- **Native FFI:** `_skaccel` (optional, try-import; hot paths: `gauss_blur_u8`, `sobel_u8`, `otsu_from_hist`, `warp_bilinear_u8`, `canny_nms_hyst`, `watershed`, `slic_step`, `fft2_real`/`ifft2_real`) — falls back to pure Python with identical numerical results when absent
- **Category:** Scientific & ML

## Overview

A pure-Python re-implementation of a scikit-image subset, organised as flat
namespace classes (`filters`, `morphology`, `measure`, `exposure`, `color`,
`transform`, `feature`, `segmentation`, `registration`) so both
`skimage.filters.gaussian(...)` and `from skimage import filters` styles work.
When running inside the NexusAI OS kernel, the native `_skaccel` module
accelerates hot loops (Gaussian blur, Sobel, Otsu, bilinear warp, Canny
NMS/hysteresis, watershed, SLIC, 2-D FFT); the pure-Python fallback used on
the host CPython test runner produces identical numerical results.

The module is written for MicroPython constraints: 32-bit float
(`MICROPY_FLOAT_IMPL_FLOAT`), no long-int, no `@property`, no `set()`, no
`collections`, no NumPy. All images are list-of-lists (never ndarrays), which
is the main intentional difference from CPython scikit-image. The accelerator
path additionally requires the `array` module (`_HAS_ARRAY`); individual
accelerated calls degrade to the pure-Python path when it is missing.

Image conventions (from the module header):

- 2D images are `list`-of-`list`, `image[row][col]`, uint8 (0..255) or float.
- RGB images are `image[row][col][channel]`, channel in {0,1,2}, uint8.
- HSV images are `image[row][col][channel]`, H/S/V each in [0.0, 1.0].
- Footprints (structuring elements) are list-of-lists of 0/1, the centre at
  `(rows//2, cols//2)`; a 3x3 square is the implicit default.

## Constants and module variables

None at module level for public use. (`__all__` lists the nine submodule
classes: `filters`, `morphology`, `measure`, `exposure`, `color`,
`transform`, `feature`, `segmentation`, `registration`. The capability flags
`_HAS_SKACCEL` / `_HAS_ARRAY` are private but determine which code paths run;
there is no runtime API to query them.)

## Functions

There are no module-level public functions; all public API is static methods
on the submodule classes below.

## Classes

### `filters`

Image filtering: gaussian, sobel, threshold_*, median. All methods are
`@staticmethod`s (MicroPython constraint: no instance state).

#### `gaussian(image, sigma)`
- **Signature:** `gaussian(image, sigma)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image, uint8 (0..255) or float |
  | sigma | float | — | Gaussian sigma; kernel radius is 3-sigma truncation (scikit-image default); `sigma <= 0` yields a `[1.0]` kernel (no-op) |

- **Returns:** same-shape image — uint8 list-of-list if the input spot-checks
  as uint8 (via pixel (0,0)), otherwise a float image.
- **Errors:** `ValueError("non-rectangular image")` from the shape check on
  ragged input.
- Reflect (mirror) padding at borders. On device with `_skaccel` + `array`,
  the uint8 path is offloaded to `_skacc.gauss_blur_u8`.

#### `sobel(image)`
- **Signature:** `sobel(image)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image, uint8 or float |

- **Returns:** float image of the Sobel gradient magnitude, normalised by /4
  so a full-range step edge maps to ~255 (same scale as a uint8 input).
- **Errors:** `ValueError("non-rectangular image")` on ragged input.
- Accelerated via `_skacc.sobel_u8` for uint8 input when available; the
  accelerator result is returned as floats (skimage convention). Pure-Python
  path uses reflect padding.

#### `threshold_otsu(image)`
- **Signature:** `threshold_otsu(image)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image (values clamped into 0..255 for the histogram) |

- **Returns:** `float` — the threshold (0..255) maximising between-class
  variance.
- **Errors:** none (returns `0.0` for an empty histogram).
- Histogram path offloaded to `_skacc.otsu_from_hist` on device.

#### `threshold_li(image)`
- **Signature:** `threshold_li(image)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image (uint8 or float) |

- **Returns:** `float` — Li's iterative cross-entropy-minimising threshold.
- **Errors:** none (returns `0.0` for an empty image).
- Pure Python only (no accelerator path). Initial guess is the image mean;
  up to 64 iterations, converging when the update changes `t` by < 0.5.

#### `threshold_mean(image)`
- **Signature:** `threshold_mean(image)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image |

- **Returns:** `float` — the image mean, as a trivial baseline threshold.
- **Errors:** none (returns `0.0` for an empty image).

#### `median(image, footprint=None)`
- **Signature:** `median(image, footprint=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image |
  | footprint | list-of-list of 0/1 | `None` → 3x3 all-ones | Structuring element; offsets where footprint == 1 participate |

- **Returns:** uint8 list-of-list (values clamped to 0..255).
- **Errors:** `ValueError("non-rectangular image")` on ragged input.
- Median of the footprint-sampled neighbourhood per pixel, reflect padding.

### `morphology`

Binary morphology + skeletonisation. Footprints follow the module-wide
convention (0/1 list-of-lists, centre at `(rows//2, cols//2)`, 3x3 square
default). For `binary_erosion`, out-of-bounds counts as 0 (boundary
foreground shrinks); for `binary_dilation`, out-of-bounds is skipped.

#### `binary_erosion(image, footprint=None)`
- **Signature:** `binary_erosion(image, footprint=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Binary image (truthy = foreground) |
  | footprint | list-of-list of 0/1 | `None` → 3x3 all-ones | Structuring element |

- **Returns:** list-of-list of 0/1 — pixel is 1 iff ALL footprint=1 neighbours are foreground.
- **Errors:** `ValueError("non-rectangular image")` on ragged input.

#### `binary_dilation(image, footprint=None)`
- **Signature:** `binary_dilation(image, footprint=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Binary image (truthy = foreground) |
  | footprint | list-of-list of 0/1 | `None` → 3x3 all-ones | Structuring element |

- **Returns:** list-of-list of 0/1 — pixel is 1 iff ANY footprint=1 neighbour is foreground.
- **Errors:** `ValueError("non-rectangular image")` on ragged input.

#### `binary_opening(image, footprint=None)`
- **Signature:** `binary_opening(image, footprint=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Binary image |
  | footprint | list-of-list of 0/1 | `None` → 3x3 all-ones | Structuring element |

- **Returns:** list-of-list of 0/1 — erosion followed by dilation.
- **Errors:** `ValueError("non-rectangular image")` on ragged input.

#### `binary_closing(image, footprint=None)`
- **Signature:** `binary_closing(image, footprint=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Binary image |
  | footprint | list-of-list of 0/1 | `None` → 3x3 all-ones | Structuring element |

- **Returns:** list-of-list of 0/1 — dilation followed by erosion.
- **Errors:** `ValueError("non-rectangular image")` on ragged input.

#### `skeletonize(image)`
- **Signature:** `skeletonize(image)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Binary image |

- **Returns:** list-of-list of 0/1 — one-pixel-wide skeleton.
- **Errors:** `ValueError("non-rectangular image")` on ragged input.
- Zhang-Suen iterative thinning (steps 1 and 2 repeated until stable).

### `measure`

Connected-components labelling and region properties.

#### `label(binary_image, connectivity=1)`
- **Signature:** `label(binary_image, connectivity=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | binary_image | list-of-list (2D) | — | Binary image (truthy = foreground) |
  | connectivity | int | `1` | `1` = 4-connected (N,S,E,W); `2` = 8-connected (also diagonals) |

- **Returns:** `(label_image, count)` tuple — `label_image` is a list-of-list
  where 0 = background and foreground carries 1-based integer labels;
  `count` is the number of distinct components.
- **Errors:** `ValueError("connectivity must be 1 or 2")` for other values;
  `ValueError("non-rectangular image")` on ragged input.
- Two-pass union-find with path compression. **Differs from CPython
  scikit-image**, where `measure.label` returns only the label image.

#### `regionprops(label_image)`
- **Signature:** `regionprops(label_image)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | label_image | list-of-list (2D) | — | Integer label image (as returned by `label`) |

- **Returns:** list of `_RegionProps` objects (see below), sorted by ascending
  label. Empty list for an empty image.
- **Errors:** `ValueError("non-rectangular image")` on ragged input.
- **Differs from CPython scikit-image**: only a minimal property set is
  computed (no intensity-weighted moments, no perimeter, etc.).

### `_RegionProps`

Plain data holder returned by `measure.regionprops`. Despite the leading
underscore it is part of the observable API (users read its attributes).
Constructor: `_RegionProps(label, area, centroid, bbox, eccentricity)` —
normally constructed only by `regionprops`, not by user code.

Public attributes:

| Name | Type | Meaning |
|---|---|---|
| `label` | int | The region's label value |
| `area` | int | Number of pixels in the region |
| `centroid` | (float, float) | `(row, col)` of the region centroid |
| `bbox` | (int, int, int, int) | `(min_row, min_col, max_row + 1, max_col + 1)` bounding box |
| `eccentricity` | float | `sqrt(1 - lambda_min/lambda_max)` from the 2x2 covariance eigenvalues (0 for a round region, →1 for elongated) |

### `exposure`

Histogram equalization, intensity rescaling, gamma adjustment.

#### `equalize_hist(image)`
- **Signature:** `equalize_hist(image)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | 8-bit grayscale image (values clamped to 0..255) |

- **Returns:** uint8 list-of-list — histogram-equalised image via the CDF
  lookup table with first-nonzero-CDF normalisation.
- **Errors:** none (empty image returns an empty/zeroed image).

#### `rescale_intensity(image, in_range=None, out_range=None)`
- **Signature:** `rescale_intensity(image, in_range=None, out_range=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image, float or int |
  | in_range | None, 'image', 'uint8', or (min, max) tuple | `None` (= 'image') | Input intensity range; 'image' auto-detects min/max from the data, 'uint8' = (0, 255) |
  | out_range | None, 'image', 'uint8', 'float', or (min, max) tuple | `None` (= 'uint8') | Output range; 'float' = (0.0, 1.0), 'image' copies the resolved in_range |

- **Returns:** float list-of-list — linearly rescaled image (input values
  clamped to `in_range` first).
- **Errors:** `ValueError("non-rectangular image")` on ragged input.
- Degenerate zero-span input range fills the output with `out_lo`.

#### `adjust_gamma(image, gamma)`
- **Signature:** `adjust_gamma(image, gamma)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Image with intensities in [0, 255] (values clamped) |
  | gamma | float | — | Exponent applied to (v/255); < 1 brightens, > 1 darkens |

- **Returns:** uint8 list-of-list — gamma-corrected image (256-entry LUT).
- **Errors:** none.
- **Differs from CPython scikit-image**: no `gain` parameter, output always
  uint8 in [0, 255].

### `color`

Colour-space conversions.

#### `rgb2gray(image)`
- **Signature:** `rgb2gray(image)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list of (r, g, b) | — | RGB image, uint8 or float |

- **Returns:** 2D float list-of-list — ITU-R BT.601 luma
  (`0.299 R + 0.587 G + 0.114 B`), same scale as the input.

#### `rgb2hsv(image)`
- **Signature:** `rgb2hsv(image)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list of (r, g, b) | — | RGB image; uint8 (0..255) or float (0..1). Auto-detected: any channel > 1.0 is treated as uint8 and scaled by 1/255 |

- **Returns:** list-of-list of `(h, s, v)` float tuples, each in [0.0, 1.0].

#### `hsv2rgb(image)`
- **Signature:** `hsv2rgb(image)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list of (h, s, v) | — | HSV image, floats in [0, 1]^3 (hue is taken modulo 1) |

- **Returns:** list-of-list of `(r, g, b)` float tuples in [0.0, 1.0]^3.

### `transform`

Geometric transforms: resize, rescale, rotate, warp. Warping uses bilinear
sampling with reflect padding; uint8 images go through `_skacc.warp_bilinear_u8`
when input and output dimensions match (the accelerator only supports
same-sized in/out — differing shapes fall back to pure Python).

#### `resize(image, output_shape)`
- **Signature:** `resize(image, output_shape)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image, uint8 or float |
  | output_shape | (rows, cols) tuple | — | Target dimensions; must be positive |

- **Returns:** resized list-of-list — uint8 if input is uint8, else float.
- **Errors:** `ValueError("output_shape must be positive")` for
  non-positive dimensions; `ValueError("non-rectangular image")` on ragged input.
- **Differs from CPython scikit-image**: bilinear-only (no `order`,
  `anti_aliasing`, `preserve_range` parameters), and `output_shape` is
  `(rows, cols)` — scikit-image uses `(rows, cols)` too, but note there is no
  channel-axis handling.

#### `rescale(image, scale)`
- **Signature:** `rescale(image, scale)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image |
  | scale | float or (sy, sx) tuple/list | — | Scale factor(s); output size is `int(dim * scale + 0.5)`, clamped to ≥ 1 |

- **Returns:** resized image (delegates to `transform.resize`).
- **Errors:** as for `resize`.

#### `rotate(image, angle, resize=False, center=None)`
- **Signature:** `rotate(image, angle, resize=False, center=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image |
  | angle | float | — | Rotation in degrees (positive = counter-clockwise, per the radian conversion) |
  | resize | bool | `False` | If True, output is grown to fit the rotated bounds |
  | center | (x, y) tuple or None | `None` → image centre `((cols-1)/2, (rows-1)/2)` | Rotation centre as `(col, row)` float coordinates |

- **Returns:** rotated image, uint8 or float matching the input.
- **Errors:** `ValueError("non-rectangular image")` on ragged input.

#### `warp(image, matrix)`
- **Signature:** `warp(image, matrix)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image |
  | matrix | flat list of 9 floats or 3x3 nested list | — | 3x3 inverse-affine mapping (output → input), row-major |

- **Returns:** warped image, same shape as input; uint8 or float matching input.
- **Errors:** `ValueError("non-rectangular image")` on ragged input.
- **Differs from CPython scikit-image**: the matrix is the inverse mapping
  (output→input) directly, and there is no `order`/`mode`/`preserve_range`.

### `feature`

Edge + corner features: canny, corner_harris, corner_peaks.

#### `canny(image, sigma=1.0, low_threshold=None, high_threshold=None)`
- **Signature:** `canny(image, sigma=1.0, low_threshold=None, high_threshold=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | uint8 grayscale image |
  | sigma | float | `1.0` | Gaussian smoothing sigma (0 or negative skips smoothing) |
  | low_threshold | float or None | `None` → `int(0.4 * max_gradient)` | Lower hysteresis threshold on the uint8-scaled gradient magnitude |
  | high_threshold | float or None | `None` → `int(0.8 * max_gradient)` | Upper hysteresis threshold |

- **Returns:** uint8 binary image (0 or 255).
- **Errors:** `ValueError("low > high")` (only reachable on the pure-Python
  path; the main entry clamps `low` to `high` first); empty image returns an
  empty/zeroed image.
- Gradient direction is quantised into 4 bins (22.5° boundaries, matching
  skimage's Canny) via sign comparisons without atan2. NMS + hysteresis are
  offloaded to `_skacc.canny_nms_hyst` on device.

#### `corner_harris(image, sigma=1.0, k=0.05)`
- **Signature:** `corner_harris(image, sigma=1.0, k=0.05)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image |
  | sigma | float | `1.0` | Gaussian smoothing sigma for the structure tensor |
  | k | float | `0.05` | Harris free parameter in `R = det(M) - k * tr(M)^2` |

- **Returns:** float 2D image of the same shape — Harris response per pixel.

#### `corner_peaks(harris_response, min_distance=1, threshold_rel=0.1)`
- **Signature:** `corner_peaks(harris_response, min_distance=1, threshold_rel=0.1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | harris_response | list-of-list (2D float) | — | Harris response image (e.g. from `corner_harris`) |
  | min_distance | int | `1` | Suppression radius: Chebyshev distance to an already-accepted peak |
  | threshold_rel | float | `0.1` | Peaks must exceed `threshold_rel * max(response)` |

- **Returns:** list of `(row, col)` tuples, sorted by descending response.
  Empty list if the maximum response is ≤ 0.
- Candidates are strict local maxima in a 3x3 neighbourhood, greedily accepted
  in descending-response order with `min_distance` suppression.

### `segmentation`

Image segmentation algorithms. (Phase 8 of the module.)

#### `watershed(image, markers, mask=None)`
- **Signature:** `watershed(image, markers, mask=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image (uint8 or 0..255 numeric); pixel intensity is the flood priority |
  | markers | list-of-list of int | — | `> 0` = seeded label, `0` = unassigned |
  | mask | list-of-list of bool/0-1 or None | `None` | If given, only mask-true pixels are labelled; others stay 0 |

- **Returns:** list-of-list of int labels; unlabelled pixels stay 0.
- **Errors:** none (empty image returns `[]`).
- Marker-based priority flood, 8-connectivity, 256-bucket FIFO queue. On
  device the whole flood is offloaded to `_skacc.watershed`; the pure-Python
  path has identical semantics.

#### `felzenszwalb(image, scale=100, sigma=0.5, min_size=20)`
- **Signature:** `felzenszwalb(image, scale=100, sigma=0.5, min_size=20)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list of (r, g, b) | — | RGB image |
  | scale | float | `100` | Controls cluster size; larger scale ⇒ fewer regions |
  | sigma | float | `0.5` | Pre-blur Gaussian sigma (0 disables blurring) |
  | min_size | int | `20` | Components smaller than this are merged into their neighbour via the smallest connecting edge |

- **Returns:** list-of-list of int labels (0..k-1).
- **Errors:** none.
- Felzenszwalb-Huttenlocher graph-based agglomerative segmentation
  (8-connectivity edge list, union-find with MInt threshold). Pure Python
  only — no accelerator path.

#### `slic(image, n_segments=100, compactness=10.0, max_num_iter=10)`
- **Signature:** `slic(image, n_segments=100, compactness=10.0, max_num_iter=10)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list of (r, g, b) | — | RGB image |
  | n_segments | int | `100` | Approximate number of superpixels (centroids are placed on a grid with step `sqrt(N/K)`) |
  | compactness | float | `10.0` | Balance between colour and spatial distance in the SLIC distance |
  | max_num_iter | int | `10` | Number of k-means iterations |

- **Returns:** list-of-list of int cluster indices.
- **Errors:** none.
- **Differs from CPython scikit-image**: operates in joint (R, G, B, x, y)
  feature space — the LAB conversion is deliberately skipped to keep CPU
  usage low. On device the assignment/update inner loop is offloaded to
  `_skacc.slic_step` (which takes 5-feature vectors, so a caller could
  pre-convert to LAB themselves); falls back to pure Python without `array`.

#### `chan_vese(image, mu=0.25, lambda1=1, lambda2=1, max_num_iter=200, tol=1e-3, init_level_set='checkerboard')`
- **Signature:** `chan_vese(image, mu=0.25, lambda1=1, lambda2=1, max_num_iter=200, tol=1e-3, init_level_set='checkerboard')`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | image | list-of-list (2D) | — | Grayscale image (uint8 or float); normalised to [0, 1] internally |
  | mu | float | `0.25` | Length/curvature regularisation weight |
  | lambda1 | float | `1` | Interior (foreground) data-fidelity weight |
  | lambda2 | float | `1` | Exterior (background) data-fidelity weight |
  | max_num_iter | int | `200` | Maximum level-set iterations (dt = 0.5) |
  | tol | float | `1e-3` | Convergence tolerance on the max per-iteration phi change |
  | init_level_set | str | `'checkerboard'` | `'checkerboard'` (alternating 5x5 ±1 blocks) or `'disk'` (centred disk of radius min(rows,cols)/4); anything else acts as checkerboard |

- **Returns:** binary list-of-list mask (0/1); `phi >= 0` → 1.
- **Errors:** `ValueError("chan_vese: image too large (>256 in either dim)")`
  if rows or cols exceed 256.
- Level-set update uses smoothed Heaviside/Dirac (eps = 1) with a polynomial
  atan approximation so motion is confined near the zero contour. Pure Python
  only — small images only, by design.

### `registration`

Image-registration primitives mirroring `skimage.registration`'s API.
(Phase 9 of the module.) Images are zero-padded to the next power of two in
each dimension before the FFT. The 2-D FFT is offloaded to
`_skacc.fft2_real` / `_skacc.ifft2_real` on device when available (with
silent fallback to a pure-Python Cooley-Tukey radix-2 FFT on any exception);
without `array`, the pure-Python FFT is used directly.

#### `phase_cross_correlation(reference, moving, upsample_factor=1)`
- **Signature:** `phase_cross_correlation(reference, moving, upsample_factor=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | reference | list-of-list (2D) | — | Reference image |
  | moving | list-of-list (2D) | — | Image to register; must have the same shape as `reference` |
  | upsample_factor | int | `1` | `1` returns the integer pixel shift; `> 1` zooms into a 1.5/upsample_factor neighbourhood of the peak via a matrix-form upsampled DFT (Guizar-Sicairos sub-pixel refinement) |

- **Returns:** `(shift_yx, error, phasediff)` where `shift_yx` is a
  `(dy, dx)` tuple of floats, `error` is `1 - normalised_peak_amplitude`, and
  `phasediff` is 0.0 (the peak is real for the normalised cross-power
  spectrum).
- **Errors:** `ValueError("phase_cross_correlation: shapes differ")` for
  mismatched shapes; `ValueError("phase_cross_correlation: empty image")` for
  empty input.

#### `optical_flow_tvl1(reference, moving, num_warp=5, num_iter=10, lambda_=0.15, tau=0.25)`
- **Signature:** `optical_flow_tvl1(reference, moving, num_warp=5, num_iter=10, lambda_=0.15, tau=0.25)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | reference | list-of-list (2D) | — | Reference frame |
  | moving | list-of-list (2D) | — | Frame to warp; must match `reference`'s shape |
  | num_warp | int | `5` | Number of outer warping rounds |
  | num_iter | int | `10` | Inner primal-dual iterations per warp |
  | lambda_ | float | `0.15` | Data-term weight |
  | tau | float | `0.25` | Dual-variable step size |

- **Returns:** `(flow_y, flow_x)` — two 2-D float lists of per-pixel
  displacement on the y and x axes, same shape as the input.
- **Errors:** `ValueError("optical_flow_tvl1: shapes differ")` for mismatched
  shapes; `ValueError("optical_flow_tvl1: empty image")` for empty input.
- TV-L1 dense optical flow (Zach-Pock-Bischof 2007, Chambolle-Pock loop,
  tightness theta = 0.3). Images are normalised to [0, 1] internally (caller
  data unchanged). Pure Python inner loops are O(rows·cols·num_warp·num_iter)
  — intended for small images and unit testing, not real-time use.

## Example

```python
import skimage
from skimage import filters, measure, transform, feature

# Load a grayscale image as a list-of-lists (uint8, image[row][col]).
img = [[0, 0, 255, 255],
       [0, 0, 255, 255],
       [0, 0, 0,   0  ],
       [0, 0, 0,   0  ]]

# Blur, then pick an Otsu threshold (accelerated via _skaccel on device).
smooth = filters.gaussian(img, sigma=1.0)
t = filters.threshold_otsu(smooth)
binary = [[1 if smooth[r][c] >= t else 0 for c in range(4)] for r in range(4)]

# Label connected components and inspect region properties.
labels, count = measure.label(binary, connectivity=1)
for props in measure.regionprops(labels):
    print(props.label, props.area, props.centroid, props.bbox)

# Geometric transforms and edges.
big = transform.rescale(img, 2.0)
edges = feature.canny(big, sigma=1.0)
```

Accelerator use is automatic and transparent: when the `_skaccel` native
module (and the `array` module) are present inside the NexusAI OS kernel, the
hot paths (gaussian, sobel, otsu, warp, canny, watershed, slic, FFT) run in
native code; on the host CPython test runner the pure-Python fallbacks
produce identical numerical results.
