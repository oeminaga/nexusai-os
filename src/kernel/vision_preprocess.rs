//! Image preprocessing for multimodal LLMs (`MedGemma` 4B's `SigLIP` vision
//! tower, future Gemma 3 vision-conditioning, et al.).
//!
//! Pipeline: `raw RGB uint8 bytes (H × W × 3, row-major) → resize bilinear
//! → ImageNet-style or SigLIP-specific mean/std normalisation →
//! FP32 (target_size × target_size × 3) row-major`.
//!
//! This module deliberately does NOT decode JPEG / PNG / BMP — callers
//! pass already-decoded RGB.  Python pipelines typically decode with
//! Pillow / `OpenCV` on the host or with our existing
//! `kernel::bmp` / future JPEG decoder on the kernel side, then hand
//! the raw RGB array to `image_preprocess_rgb_to_f32` for resize +
//! normalisation in a single fast pass.
//!
//! Why these specific normalisation constants:
//! * `SigLIP` family (`MedGemma` 4B's vision tower): mean = 0.5,0.5,0.5 ;
//!   std = 0.5,0.5,0.5.  Maps uint8 0..=255 → FP32 −1..=1.
//! * ImageNet-CLIP-style (other `ViTs` you might bolt on later): mean =
//!   0.48145466, 0.4578275, 0.40821073 ; std = 0.26862954, 0.26130258,
//!   0.27577711.  Provide both as named consts so the caller doesn't
//!   bake them into Python.

#![allow(dead_code)]

use alloc::vec::Vec;

/// `SigLIP` / `MedGemma` vision-tower normalisation.  Maps uint8 0..=255 →
/// FP32 in `[-1, +1]`.  Per-channel `mean = 0.5`, `std = 0.5`.
pub const SIGLIP_MEAN: [f32; 3] = [0.5, 0.5, 0.5];
pub const SIGLIP_STD: [f32; 3] = [0.5, 0.5, 0.5];

/// CLIP-style `ImageNet` normalisation (kept here so callers don't have
/// to know which preprocessing the underlying `ViT` was trained with).
pub const IMAGENET_CLIP_MEAN: [f32; 3] = [0.481_454_66, 0.457_827_5, 0.408_210_73];
pub const IMAGENET_CLIP_STD: [f32; 3] = [0.268_629_54, 0.261_302_6, 0.275_777_1];

/// Cap on input image dimensions so attacker-controlled payloads can't
/// pre-allocate gigabytes.  16 megapixels = 4096 × 4096 covers every
/// medical-imaging modality we care about (DICOM rarely > 4k square).
pub const MAX_IMAGE_DIM: usize = 4096;
/// Cap on output (resized) dimensions.  SigLIP-So400m uses 896; the
/// largest current `ViT` target is 1024.  2048 leaves plenty of headroom.
pub const MAX_TARGET_DIM: usize = 2048;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PreprocessError {
    InvalidDimensions,
    InputSizeMismatch,
    TargetTooLarge,
    OutOfMemory,
}

/// Bilinear resize of an RGB image (H × W × 3, row-major uint8) to a
/// new size.  Output is the same RGB-uint8 layout at `(dst_h, dst_w)`.
/// Used as the resize stage before normalisation; kept as a separate
/// function so callers can plug in a different resampling algorithm
/// (nearest-neighbour for masks, bicubic for higher quality) without
/// touching the rest of the pipeline.
pub fn image_resize_rgb_bilinear(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Result<Vec<u8>, PreprocessError> {
    if src_w == 0 || src_h == 0 || src_w > MAX_IMAGE_DIM || src_h > MAX_IMAGE_DIM {
        return Err(PreprocessError::InvalidDimensions);
    }
    if dst_w == 0 || dst_h == 0 || dst_w > MAX_TARGET_DIM || dst_h > MAX_TARGET_DIM {
        return Err(PreprocessError::TargetTooLarge);
    }
    if src.len() != src_w * src_h * 3 {
        return Err(PreprocessError::InputSizeMismatch);
    }

    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(dst_w * dst_h * 3)
        .map_err(|_| PreprocessError::OutOfMemory)?;
    out.resize(dst_w * dst_h * 3, 0);

    // Map dst pixel center (x + 0.5) in the dst coordinate frame back to
    // src coordinates: src_coord = (x + 0.5) * src_size / dst_size - 0.5.
    // Standard "align corners = False" (PyTorch / Pillow default).
    let sx = src_w as f32 / dst_w as f32;
    let sy = src_h as f32 / dst_h as f32;
    for y in 0..dst_h {
        let src_y = ((y as f32 + 0.5) * sy - 0.5).max(0.0);
        let y0 = src_y as usize;
        let y1 = (y0 + 1).min(src_h - 1);
        let dy = src_y - y0 as f32;
        for x in 0..dst_w {
            let src_x = ((x as f32 + 0.5) * sx - 0.5).max(0.0);
            let x0 = src_x as usize;
            let x1 = (x0 + 1).min(src_w - 1);
            let dx = src_x - x0 as f32;
            let w00 = (1.0 - dx) * (1.0 - dy);
            let w01 = dx * (1.0 - dy);
            let w10 = (1.0 - dx) * dy;
            let w11 = dx * dy;
            let p00 = (y0 * src_w + x0) * 3;
            let p01 = (y0 * src_w + x1) * 3;
            let p10 = (y1 * src_w + x0) * 3;
            let p11 = (y1 * src_w + x1) * 3;
            let dst_p = (y * dst_w + x) * 3;
            for c in 0..3 {
                let v = f32::from(src[p00 + c]) * w00
                    + f32::from(src[p01 + c]) * w01
                    + f32::from(src[p10 + c]) * w10
                    + f32::from(src[p11 + c]) * w11;
                out[dst_p + c] = v.clamp(0.0, 255.0) as u8;
            }
        }
    }
    Ok(out)
}

/// Convert uint8 RGB to FP32 with per-channel `(pixel/255 - mean) / std`.
/// Output layout is row-major HWC FP32 — the same shape `SigLIP` / CLIP
/// expect on input.  Length = `width * height * 3`.
pub fn image_normalize_rgb_f32(
    rgb: &[u8],
    width: usize,
    height: usize,
    mean: [f32; 3],
    std: [f32; 3],
) -> Result<Vec<f32>, PreprocessError> {
    if rgb.len() != width * height * 3 {
        return Err(PreprocessError::InputSizeMismatch);
    }
    let mut out: Vec<f32> = Vec::new();
    out.try_reserve_exact(rgb.len())
        .map_err(|_| PreprocessError::OutOfMemory)?;
    let inv_std = [1.0 / std[0], 1.0 / std[1], 1.0 / std[2]];
    for chunk in rgb.chunks_exact(3) {
        let r = (f32::from(chunk[0]) / 255.0 - mean[0]) * inv_std[0];
        let g = (f32::from(chunk[1]) / 255.0 - mean[1]) * inv_std[1];
        let b = (f32::from(chunk[2]) / 255.0 - mean[2]) * inv_std[2];
        out.push(r);
        out.push(g);
        out.push(b);
    }
    Ok(out)
}

/// One-shot resize + normalise.  Convenience wrapper for the common
/// path: `raw RGB uint8 → SigLIP-ready FP32`.  Returns
/// `(target_size, target_size, 3)` row-major FP32 (`target_size² * 3`
/// floats).
pub fn image_preprocess_rgb_to_f32(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    target_size: usize,
    mean: [f32; 3],
    std: [f32; 3],
) -> Result<Vec<f32>, PreprocessError> {
    let resized = image_resize_rgb_bilinear(src, src_w, src_h, target_size, target_size)?;
    image_normalize_rgb_f32(&resized, target_size, target_size, mean, std)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_preserves_constant_image() {
        // Solid color image should map to the same color after resize.
        let src = vec![128u8; 4 * 4 * 3];
        let dst = image_resize_rgb_bilinear(&src, 4, 4, 8, 8).unwrap();
        for &p in &dst {
            assert_eq!(p, 128, "bilinear resize of constant image leaked");
        }
    }

    #[test]
    fn siglip_normalize_maps_uint8_to_signed_unit() {
        // 0 -> -1, 255 -> +1 with SigLIP mean/std (0.5, 0.5).
        let rgb = vec![0u8, 0, 0, 255, 255, 255];
        let out = image_normalize_rgb_f32(&rgb, 2, 1, SIGLIP_MEAN, SIGLIP_STD).unwrap();
        assert!((out[0] - -1.0).abs() < 1e-6);
        assert!((out[1] - -1.0).abs() < 1e-6);
        assert!((out[2] - -1.0).abs() < 1e-6);
        assert!((out[3] - 1.0).abs() < 1e-6);
        assert!((out[4] - 1.0).abs() < 1e-6);
        assert!((out[5] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn preprocess_rejects_size_mismatch() {
        let rgb = vec![0u8; 10]; // not a valid 2x2x3 (would need 12 bytes)
        assert_eq!(
            image_resize_rgb_bilinear(&rgb, 2, 2, 4, 4).unwrap_err(),
            PreprocessError::InputSizeMismatch,
        );
    }

    #[test]
    fn preprocess_rejects_huge_target() {
        let rgb = vec![0u8; 3];
        assert_eq!(
            image_resize_rgb_bilinear(&rgb, 1, 1, MAX_TARGET_DIM + 1, 1).unwrap_err(),
            PreprocessError::TargetTooLarge,
        );
    }
}
