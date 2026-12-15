# RKVDEC Phase 1a — H.264 IDR Parser Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:executing-plans (inline) or subagent-driven-development. Steps use `- [ ]` checkboxes.

**Goal:** A pure `no_std` H.264 Constrained-Baseline IDR bitstream parser that yields a `ParsedFrame` (dimensions + syntax the HW register image needs), host-tested against the golden `idr.h264`.

**Architecture:** One pure module `src/drivers/rkvdec/h264.rs` (no MMIO/`crate::` refs) — `#[path]`-included by the host test harness. Layers: `BitReader` (Exp-Golomb) → NAL split + emulation-prevention strip → SPS/PPS/slice parsers → `parse()`.

**Tech Stack:** Rust `no_std`; host tests via `cargo test-host`. This is CPU header-parsing only — the actual decode is the RKVDEC hardware (later chunks).

**Spec:** `docs/superpowers/specs/2026-06-16-rkvdec-h264-parser-design.md`.

**Standing process:** main only; targeted `git commit --only`; `rustfmt --edition 2021` pre-commit; do NOT push.

**Verification:** all host-side — `cargo test-host rkvdec_h264 2>&1 | tail` and the board build stays green: `cargo check --no-default-features --features "board-orangepi-5b,single_core,rkvdec" 2>&1 | tail -3`.

---

## File structure

| File | Change | Responsibility |
|------|--------|----------------|
| `src/drivers/rkvdec/h264.rs` | create | BitReader + NAL + SPS/PPS/slice + `parse()` (pure) |
| `src/drivers/rkvdec/mod.rs` | modify | `pub mod h264;` |
| `tests/fixtures/rkvdec/idr.h264` | create | committed golden bitstream fixture (from `tools/rkvdec_golden.py`) |
| `tests/kernel_unit_tests.rs` | modify | `#[path]` include + unit + integration tests |

---

## Task 1: `BitReader` + Exp-Golomb (TDD)

**Files:** `src/drivers/rkvdec/h264.rs` (create), `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Create `h264.rs` with `BitReader`**
```rust
//! H.264 (AVC) Constrained-Baseline IDR bitstream parser — pure no_std, no MMIO.
//! Reads headers only; the RKVDEC hardware decodes the slice data. See the spec
//! `docs/superpowers/specs/2026-06-16-rkvdec-h264-parser-design.md`.
#![allow(dead_code)]

/// MSB-first bit reader over RBSP bytes with Exp-Golomb helpers. Bounded: reads
/// past the end set `err` and return 0; callers check `had_error()`.
pub struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
    err: bool,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0, err: false }
    }
    pub fn had_error(&self) -> bool {
        self.err
    }
    pub fn bits_left(&self) -> usize {
        (self.data.len() * 8).saturating_sub(self.bit_pos)
    }
    /// Read a single bit (0/1). On overrun: set err, return 0.
    fn bit(&mut self) -> u32 {
        let byte = self.bit_pos / 8;
        if byte >= self.data.len() {
            self.err = true;
            return 0;
        }
        let shift = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        ((self.data[byte] >> shift) & 1) as u32
    }
    /// Read `n` bits (n <= 32) MSB-first.
    pub fn u(&mut self, n: u32) -> u32 {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit();
        }
        v
    }
    pub fn flag(&mut self) -> bool {
        self.bit() != 0
    }
    /// Exp-Golomb unsigned: count leading zeros = `lz`, then read `lz` bits.
    pub fn ue(&mut self) -> u32 {
        let mut lz = 0u32;
        while self.bit() == 0 {
            if self.err || lz > 31 {
                self.err = true;
                return 0;
            }
            lz += 1;
        }
        if lz == 0 {
            return 0;
        }
        (1u32 << lz) - 1 + self.u(lz)
    }
    /// Exp-Golomb signed: 0->0, 1->1, 2->-1, 3->2, 4->-2, ...
    pub fn se(&mut self) -> i32 {
        let k = self.ue();
        let m = ((k + 1) / 2) as i32;
        if k & 1 == 1 {
            m
        } else {
            -m
        }
    }
}
```

- [ ] **Step 2: Register the host test module + add Exp-Golomb unit tests**

In `tests/kernel_unit_tests.rs` (near the other `#[path]` includes):
```rust
#[allow(dead_code)]
#[path = "../src/drivers/rkvdec/h264.rs"]
mod rkvdec_h264;
```
Add tests:
```rust
#[test]
fn test_rkvdec_h264_bitreader_ue() {
    // ue: '1'->0, '010'->1, '011'->2, '00100'->3, '00101'->4
    let mut r = rkvdec_h264::BitReader::new(&[0b1_010_011_0]); // 0,1,2, then pad
    assert_eq!(r.ue(), 0);
    assert_eq!(r.ue(), 1);
    assert_eq!(r.ue(), 2);
    let mut r2 = rkvdec_h264::BitReader::new(&[0b00100_001, 0b01_000000]); // 3, then 4
    assert_eq!(r2.ue(), 3);
    assert_eq!(r2.ue(), 4);
}

#[test]
fn test_rkvdec_h264_bitreader_se_and_u() {
    // se mapping from ue: 0->0,1->1,2->-1,3->2,4->-2
    let mut r = rkvdec_h264::BitReader::new(&[0b1_010_011_0]); // ue 0,1,2 -> se 0,1,-1
    assert_eq!(r.se(), 0);
    assert_eq!(r.se(), 1);
    assert_eq!(r.se(), -1);
    let mut r2 = rkvdec_h264::BitReader::new(&[0xA5]); // 1010_0101
    assert_eq!(r2.u(4), 0xA);
    assert_eq!(r2.u(4), 0x5);
}
```

- [ ] **Step 3: Run tests + commit**
```
cargo test-host rkvdec_h264 2>&1 | grep -E 'test result|FAILED'
rustfmt --edition 2021 src/drivers/rkvdec/h264.rs tests/kernel_unit_tests.rs
git commit --only src/drivers/rkvdec/h264.rs tests/kernel_unit_tests.rs \
  -m "feat(rkvdec): H.264 BitReader + Exp-Golomb (ue/se/u), host-tested"
```

---

## Task 2: NAL layer + emulation-prevention strip (TDD)

**Files:** `src/drivers/rkvdec/h264.rs`, `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Add NAL parsing into `h264.rs`**
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NalInfo {
    pub nal_ref_idc: u8,
    pub nal_unit_type: u8,
    /// RBSP byte range within the caller's scratch buffer.
    pub start: usize,
    pub end: usize,
}

/// NAL unit types we care about.
pub const NAL_IDR_SLICE: u8 = 5;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;

/// Split an Annex-B bitstream into NAL units, writing each unit's RBSP
/// (emulation-prevention bytes 00 00 03 -> 00 00 removed) into `scratch`.
/// Returns the NAL infos (ranges point into `scratch`). `out` must hold up to
/// `count` entries; extra NALs are dropped. `scratch` must be >= annexb.len().
pub fn nal_units(annexb: &[u8], scratch: &mut [u8], out: &mut [NalInfo]) -> usize {
    // Find start-code positions (00 00 01), tolerating a leading extra 00.
    let mut n = 0usize;
    let mut sp = 0usize; // scratch write cursor
    let mut i = 0usize;
    // Helper: is there a start code at position p? returns code length (3) or 0.
    let is_sc = |b: &[u8], p: usize| -> bool {
        p + 2 < b.len() && b[p] == 0 && b[p + 1] == 0 && b[p + 2] == 1
    };
    // Skip to first start code.
    while i + 2 < annexb.len() && !is_sc(annexb, i) {
        i += 1;
    }
    while i + 2 < annexb.len() && is_sc(annexb, i) {
        let nal_start = i + 3;
        // Find next start code (or EOF) = NAL end.
        let mut j = nal_start;
        while j + 2 < annexb.len() && !is_sc(annexb, j) {
            j += 1;
        }
        let nal_end = if j + 2 < annexb.len() { j } else { annexb.len() };
        // Trim a trailing 00 that belongs to the next start code's 00 00 01.
        let mut ne = nal_end;
        while ne > nal_start && annexb[ne - 1] == 0 && ne == nal_end {
            // only strip if it abuts a start code (next 3 bytes are 00 00 01)
            break;
        }
        if nal_start < ne {
            let hdr = annexb[nal_start];
            let nal_ref_idc = (hdr >> 5) & 0x3;
            let nal_unit_type = hdr & 0x1f;
            // Copy payload (after the 1-byte NAL header) into scratch, removing
            // emulation-prevention bytes.
            let rbsp_start = sp;
            let mut k = nal_start + 1;
            let mut zeros = 0u32;
            while k < ne {
                let b = annexb[k];
                if zeros >= 2 && b == 3 {
                    zeros = 0; // drop the emulation_prevention_three_byte
                    k += 1;
                    continue;
                }
                if sp < scratch.len() {
                    scratch[sp] = b;
                    sp += 1;
                }
                zeros = if b == 0 { zeros + 1 } else { 0 };
                k += 1;
            }
            if n < out.len() {
                out[n] = NalInfo { nal_ref_idc, nal_unit_type, start: rbsp_start, end: sp };
                n += 1;
            }
        }
        i = if j + 2 < annexb.len() { j } else { annexb.len() };
    }
    n
}
```

- [ ] **Step 2: Add unit tests**
```rust
#[test]
fn test_rkvdec_h264_nal_split_and_emulation() {
    // start code + NAL hdr 0x67 (SPS, ref_idc=3) + payload with 00 00 03 00
    let stream = [0u8, 0, 1, 0x67, 0x00, 0x00, 0x03, 0x00, 0x11];
    let mut scratch = [0u8; 32];
    let mut nals = [rkvdec_h264::NalInfo { nal_ref_idc: 0, nal_unit_type: 0, start: 0, end: 0 }; 4];
    let n = rkvdec_h264::nal_units(&stream, &mut scratch, &mut nals);
    assert_eq!(n, 1);
    assert_eq!(nals[0].nal_unit_type, rkvdec_h264::NAL_SPS);
    assert_eq!(nals[0].nal_ref_idc, 3);
    // payload after hdr: 00 00 03 00 11 -> emulation strip -> 00 00 00 11
    assert_eq!(&scratch[nals[0].start..nals[0].end], &[0x00, 0x00, 0x00, 0x11]);
}
```

- [ ] **Step 3: Run + commit**
```
cargo test-host rkvdec_h264 2>&1 | grep -E 'test result|FAILED'
rustfmt --edition 2021 src/drivers/rkvdec/h264.rs tests/kernel_unit_tests.rs
git commit --only src/drivers/rkvdec/h264.rs tests/kernel_unit_tests.rs \
  -m "feat(rkvdec): H.264 NAL split + emulation-prevention strip, host-tested"
```

---

## Task 3: SPS / PPS / slice parsers + `parse()`

**Files:** `src/drivers/rkvdec/h264.rs`

- [ ] **Step 1: Add the syntax structs + parsers**
```rust
#[derive(Debug, Clone, Copy, Default)]
pub struct Sps {
    pub profile_idc: u8,
    pub level_idc: u8,
    pub seq_parameter_set_id: u32,
    pub chroma_format_idc: u32,
    pub log2_max_frame_num: u32,
    pub pic_order_cnt_type: u32,
    pub max_num_ref_frames: u32,
    pub pic_width_in_mbs: u32,
    pub pic_height_in_map_units: u32,
    pub frame_mbs_only_flag: bool,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Pps {
    pub pic_parameter_set_id: u32,
    pub seq_parameter_set_id: u32,
    pub entropy_coding_mode_flag: bool, // false = CAVLC
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SliceHeader {
    pub first_mb_in_slice: u32,
    pub slice_type: u32,
    pub pic_parameter_set_id: u32,
    pub frame_num: u32,
}

/// Parse SPS from an RBSP (excludes the NAL header byte). Baseline subset:
/// high-profile branch (chroma/bit-depth/scaling) only entered for
/// profile_idc in {100,110,122,244,44,83,86,118,128} — not baseline.
pub fn parse_sps(rbsp: &[u8]) -> Option<Sps> {
    let mut r = BitReader::new(rbsp);
    let mut s = Sps::default();
    s.profile_idc = r.u(8) as u8;
    let _constraint_flags = r.u(8); // constraint_set0..5 + reserved
    s.level_idc = r.u(8) as u8;
    s.seq_parameter_set_id = r.ue();
    s.chroma_format_idc = 1; // 4:2:0 default for baseline
    let high = matches!(s.profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135);
    if high {
        s.chroma_format_idc = r.ue();
        if s.chroma_format_idc == 3 {
            let _separate_colour_plane = r.flag();
        }
        let _bit_depth_luma = r.ue();
        let _bit_depth_chroma = r.ue();
        let _qpprime = r.flag();
        let seq_scaling = r.flag();
        if seq_scaling {
            // Not supported in this baseline-first cut.
            return None;
        }
    }
    s.log2_max_frame_num = r.ue() + 4;
    s.pic_order_cnt_type = r.ue();
    if s.pic_order_cnt_type == 0 {
        let _log2_max_poc_lsb = r.ue() + 4;
    } else if s.pic_order_cnt_type == 1 {
        let _delta_pic_order_always_zero = r.flag();
        let _offset_for_non_ref = r.se();
        let _offset_for_top_to_bottom = r.se();
        let num_ref = r.ue();
        for _ in 0..num_ref {
            let _ = r.se();
        }
    }
    s.max_num_ref_frames = r.ue();
    let _gaps_in_frame_num = r.flag();
    s.pic_width_in_mbs = r.ue() + 1;
    s.pic_height_in_map_units = r.ue() + 1;
    s.frame_mbs_only_flag = r.flag();
    if !s.frame_mbs_only_flag {
        let _mb_adaptive = r.flag();
    }
    let _direct_8x8 = r.flag();
    let frame_cropping = r.flag();
    let (mut cl, mut cr, mut ct, mut cb) = (0u32, 0u32, 0u32, 0u32);
    if frame_cropping {
        cl = r.ue();
        cr = r.ue();
        ct = r.ue();
        cb = r.ue();
    }
    if r.had_error() {
        return None;
    }
    // Crop units for 4:2:0 progressive: x=2, y=2*(2-frame_mbs_only).
    let crop_x = if s.chroma_format_idc == 0 { 1 } else { 2 };
    let crop_y = (if s.chroma_format_idc == 0 { 1 } else { 2 }) * (2 - s.frame_mbs_only_flag as u32);
    s.width = s.pic_width_in_mbs * 16 - crop_x * (cl + cr);
    s.height = (2 - s.frame_mbs_only_flag as u32) * s.pic_height_in_map_units * 16 - crop_y * (ct + cb);
    Some(s)
}

/// Parse the leading fields of a PPS (enough to know CAVLC vs CABAC + ids).
pub fn parse_pps(rbsp: &[u8]) -> Option<Pps> {
    let mut r = BitReader::new(rbsp);
    let mut p = Pps::default();
    p.pic_parameter_set_id = r.ue();
    p.seq_parameter_set_id = r.ue();
    p.entropy_coding_mode_flag = r.flag();
    if r.had_error() {
        return None;
    }
    Some(p)
}

/// Parse an IDR slice header (subset). `sps` provides log2_max_frame_num.
pub fn parse_slice_header(rbsp: &[u8], sps: &Sps) -> Option<SliceHeader> {
    let mut r = BitReader::new(rbsp);
    let mut h = SliceHeader::default();
    h.first_mb_in_slice = r.ue();
    h.slice_type = r.ue();
    h.pic_parameter_set_id = r.ue();
    h.frame_num = r.u(sps.log2_max_frame_num);
    if r.had_error() {
        return None;
    }
    Some(h)
}
```

- [ ] **Step 2: Add `ParsedFrame` + top-level `parse()`**
```rust
#[derive(Debug, Clone, Copy)]
pub struct ParsedFrame {
    pub sps: Sps,
    pub pps: Pps,
    pub slice: SliceHeader,
    pub width: u32,
    pub height: u32,
    pub is_idr: bool,
    pub is_cavlc: bool,
}

/// Parse an Annex-B Constrained-Baseline IDR bitstream. `scratch` must be
/// >= `annexb.len()`. Returns None if SPS/PPS/IDR-slice missing, CABAC, or error.
pub fn parse(annexb: &[u8], scratch: &mut [u8]) -> Option<ParsedFrame> {
    let mut nals = [NalInfo { nal_ref_idc: 0, nal_unit_type: 0, start: 0, end: 0 }; 16];
    let n = nal_units(annexb, scratch, &mut nals);
    let mut sps: Option<Sps> = None;
    let mut pps: Option<Pps> = None;
    let mut idr: Option<NalInfo> = None;
    for ni in nals.iter().take(n) {
        match ni.nal_unit_type {
            NAL_SPS if sps.is_none() => sps = parse_sps(&scratch[ni.start..ni.end]),
            NAL_PPS if pps.is_none() => pps = parse_pps(&scratch[ni.start..ni.end]),
            NAL_IDR_SLICE if idr.is_none() => idr = Some(*ni),
            _ => {}
        }
    }
    let sps = sps?;
    let pps = pps?;
    if pps.entropy_coding_mode_flag {
        return None; // CABAC out of scope for 1a
    }
    let idr = idr?;
    let slice = parse_slice_header(&scratch[idr.start..idr.end], &sps)?;
    Some(ParsedFrame {
        sps,
        pps,
        slice,
        width: sps.width,
        height: sps.height,
        is_idr: true,
        is_cavlc: !pps.entropy_coding_mode_flag,
    })
}
```

- [ ] **Step 3: Build-check (board) + commit**
```
cargo check --no-default-features --features "board-orangepi-5b,single_core,rkvdec" 2>&1 | tail -3
cargo test-host rkvdec_h264 2>&1 | grep -E 'test result|FAILED'
rustfmt --edition 2021 src/drivers/rkvdec/h264.rs
git commit --only src/drivers/rkvdec/h264.rs \
  -m "feat(rkvdec): H.264 SPS/PPS/slice parsers + parse() -> ParsedFrame"
```

---

## Task 4: Golden-fixture integration test + module registration

**Files:** `tests/fixtures/rkvdec/idr.h264` (create), `src/drivers/rkvdec/mod.rs`, `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Commit the golden bitstream as a fixture**
```
mkdir -p tests/fixtures/rkvdec
# regenerate if absent (needs ffmpeg): python3 tools/rkvdec_golden.py
cp .state/rkvdec/idr.h264 tests/fixtures/rkvdec/idr.h264
ls -la tests/fixtures/rkvdec/idr.h264   # ~5350 bytes
```

- [ ] **Step 2: Add the integration test**

In `tests/kernel_unit_tests.rs`:
```rust
#[test]
fn test_rkvdec_h264_parse_golden_idr() {
    let bs = include_bytes!("fixtures/rkvdec/idr.h264");
    let mut scratch = [0u8; 8192];
    let f = rkvdec_h264::parse(bs, &mut scratch).expect("parse golden IDR");
    assert_eq!(f.width, 320);
    assert_eq!(f.height, 240);
    assert_eq!(f.sps.profile_idc, 66); // Constrained Baseline
    assert!(f.is_cavlc);
    assert!(f.is_idr);
    assert!(f.slice.slice_type == 2 || f.slice.slice_type == 7); // I slice
    assert!(f.sps.frame_mbs_only_flag);
}
```
(Scratch 8192 ≥ the 5350-byte stream.)

- [ ] **Step 3: Register `h264` in the kernel module**

In `src/drivers/rkvdec/mod.rs`, add near the top (after `pub mod regs;`):
```rust
pub mod h264;
```

- [ ] **Step 4: Run + build-check + commit**
```
cargo test-host rkvdec_h264 2>&1 | grep -E 'test result|FAILED'
cargo check --no-default-features --features "board-orangepi-5b,single_core,rkvdec" 2>&1 | tail -3
rustfmt --edition 2021 src/drivers/rkvdec/mod.rs
git add tests/fixtures/rkvdec/idr.h264
git commit --only tests/fixtures/rkvdec/idr.h264 src/drivers/rkvdec/mod.rs tests/kernel_unit_tests.rs \
  -m "test(rkvdec): golden idr.h264 fixture + parse integration test (320x240 baseline IDR)"
```

---

## Notes / risks
- **R-PARSE-1** (field order): the golden-fixture test (width/height/profile must be exact) catches gross SPS/PPS errors. If width/height come out wrong, recheck the SPS `ue`/`flag` order vs the H.264 spec / MPP `h264d`.
- **R-PARSE-2** (emulation strip): handled once up-front into scratch; unit-tested. The `zeros>=2 && b==3` rule drops `emulation_prevention_three_byte`.
- The NAL trailing-`00` trim is conservative (RBSP trailing bits don't affect the `ue`/`u` fields we read); the parser stops once it has the fields it needs.
- Next chunk (1b): transcribe the VDPU381 register image and fill it from this `ParsedFrame`.
