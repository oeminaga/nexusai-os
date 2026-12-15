//! RK3588 RKVDEC2 (VDPU381) video decoder.
//!
//! Phase 0: power/clock/reset bring-up + HW-ID probe (no decode, no DMA, no
//! IOMMU). Kernel-only (MMIO). Reuses the cru_rk3588 PMU/CRU bring-up pattern.
#![allow(dead_code)]

pub mod cabac;
pub mod h264;
pub mod regs;
pub mod vdpu381;

#[inline(always)]
unsafe fn rd(off: usize) -> u32 {
    ((regs::FUNCTION_BASE + off) as *const u32).read_volatile()
}

#[inline(always)]
unsafe fn wr(off: usize, val: u32) {
    ((regs::FUNCTION_BASE + off) as *mut u32).write_volatile(val);
}

/// Write a register-block image as ascending 32-bit stores to `FUNCTION_BASE + base_off`.
unsafe fn write_block(base_off: usize, words: &[u32]) {
    for (i, &w) in words.iter().enumerate() {
        wr(base_off + i * 4, w);
    }
}

/// The bundled golden Constrained-Baseline IDR + its expected NV12 CRC
/// (`tools/rkvdec_golden.py`: 320×240 baseline CAVLC IDR, zlib/IEEE CRC32).
const GOLDEN_IDR: &[u8] = include_bytes!("../../../tests/fixtures/rkvdec/idr.h264");
const GOLDEN_NV12_CRC: u32 = 0x5865_7d78;

/// Allocate a physically-contiguous, 4K-aligned, zeroed DMA buffer of at least
/// `bytes`. Returns its identity-mapped phys/virt base, or `None` if allocation
/// failed or the buffer would sit at/above 4 GiB (the HW address registers are
/// u32, IOMMU-bypass).
fn alloc_dma(bytes: usize) -> Option<usize> {
    let pages = bytes.div_ceil(crate::kernel::memory::PAGE_SIZE_4K).max(1);
    let addr = crate::kernel::frame_allocator::PAGE_FRAMES.alloc_frames(pages)?;
    let end = addr.checked_add(pages * crate::kernel::memory::PAGE_SIZE_4K)?;
    if end > 0x1_0000_0000 {
        return None;
    }
    Some(addr)
}

/// Phase 1c: decode the bundled golden IDR on the RKVDEC2 (VDPU381) with the
/// IOMMU bypassed (physical DMA), poll for completion, and CRC the NV12 output
/// against the golden vector. Logs each step. Returns `true` iff the engine
/// signalled DEC_RDY and the CRC matches. Board-only (MMIO + DMA).
pub fn decode_golden_idr(uart: &mut crate::drivers::uart::Uart) -> bool {
    // 1. Parse the headers (host-tested parser).
    let mut scratch = [0u8; 8192];
    let frame = match h264::parse(GOLDEN_IDR, &mut scratch) {
        Some(f) => f,
        None => {
            uart.write_line("rkvdec0: decode: header parse FAILED");
            return false;
        }
    };
    // MB-aligned geometry (= display dims for the 320×240 golden).
    let bytesperline = (frame.width + 15) & !15u32;
    let height_px = (frame.height + 15) & !15u32;
    let layout = vdpu381::decode_output_layout(bytesperline, height_px);
    let rcb_sz = vdpu381::rcb_sizes(bytesperline, height_px);

    // 2. Allocate the DMA buffers (< 4 GiB phys, 4K-aligned, IOMMU-bypass).
    let fail = |u: &mut crate::drivers::uart::Uart, msg: &str| -> bool {
        u.write_line(msg);
        false
    };
    let input = match alloc_dma(GOLDEN_IDR.len()) {
        Some(a) => a,
        None => return fail(uart, "rkvdec0: decode: input alloc FAILED (>4GiB?)"),
    };
    let out = match alloc_dma(layout.total_size as usize) {
        Some(a) => a,
        None => return fail(uart, "rkvdec0: decode: output alloc FAILED"),
    };
    let priv_buf = match alloc_dma(vdpu381::PRIV_TABLE_BYTES) {
        Some(a) => a,
        None => return fail(uart, "rkvdec0: decode: priv alloc FAILED"),
    };
    let mut rcb = [0usize; 10];
    for (i, slot) in rcb.iter_mut().enumerate() {
        *slot = match alloc_dma(rcb_sz[i] as usize) {
            Some(a) => a,
            None => return fail(uart, "rkvdec0: decode: rcb alloc FAILED"),
        };
    }
    let rcb_u32: [u32; 10] = core::array::from_fn(|i| rcb[i] as u32);

    // 3. Load the bitstream into the input buffer.
    unsafe {
        core::ptr::copy_nonoverlapping(GOLDEN_IDR.as_ptr(), input as *mut u8, GOLDEN_IDR.len());
    }

    // 4. Assemble the priv table (CABAC + zeroed scaling/RPS + param_set[pps_id]).
    let (sps, pps) = vdpu381::map_priv(&frame);
    let priv_slice =
        unsafe { core::slice::from_raw_parts_mut(priv_buf as *mut u8, vdpu381::PRIV_TABLE_BYTES) };
    if !vdpu381::assemble_priv_table(priv_slice, priv_buf as u32, &sps, &pps) {
        return fail(uart, "rkvdec0: decode: assemble_priv_table FAILED");
    }
    let pa = vdpu381::priv_addrs(priv_buf as u32);

    // 5. Build the register-block images.
    let img = vdpu381::build_idr_image(
        vdpu381::FrameGeom {
            bytesperline,
            height_px,
        },
        GOLDEN_IDR.len() as u32,
    );
    let common_addr =
        vdpu381::build_common_addr_block(input as u32, out as u32, layout.colmv_offset, &rcb_u32);
    let h26x_addr = vdpu381::build_h26x_addr_block_idr(&pa, out as u32, layout.colmv_offset);

    // 6. Clean caches so the engine's DMA reads observe our writes (and the
    //    freshly-zeroed output reaches DRAM before the HW overwrites it).
    crate::arch::aarch64::flush_data_cache_range(input, input + GOLDEN_IDR.len());
    crate::arch::aarch64::flush_data_cache_range(priv_buf, priv_buf + vdpu381::PRIV_TABLE_BYTES);
    crate::arch::aarch64::flush_data_cache_range(out, out + layout.total_size as usize);
    for (i, &base) in rcb.iter().enumerate() {
        crate::arch::aarch64::flush_data_cache_range(base, base + rcb_sz[i] as usize);
    }

    // 7. Write the 5 register blocks (ascending) then strobe DEC_E.
    unsafe {
        write_block(vdpu381::OFFSET_COMMON, &img.common);
        write_block(vdpu381::OFFSET_H264_PARAMS, &img.h264_params);
        write_block(vdpu381::OFFSET_COMMON_ADDR, &common_addr);
        write_block(vdpu381::OFFSET_H26X_ADDR, &h26x_addr);
        write_block(vdpu381::OFFSET_POC_HIGHBIT, &img.poc_highbit);
        core::arch::asm!("dsb sy", options(nostack));
        wr(vdpu381::REG_DEC_E, vdpu381::DEC_E_BIT);
        core::arch::asm!("dsb sy", options(nostack));
    }

    // 8. Poll the status register for completion (bounded; no IRQ).
    let mut sta = 0u32;
    let mut done = false;
    for _ in 0..50_000_000u32 {
        sta = unsafe { rd(vdpu381::REG_STA_INT) };
        if sta & (vdpu381::STA_INT_DEC_RDY | vdpu381::STA_INT_ERROR | vdpu381::STA_INT_TIMEOUT) != 0
        {
            done = true;
            break;
        }
    }
    unsafe {
        wr(vdpu381::REG_STA_INT, 0);
    } // ack
    uart.write(b"rkvdec0: decode STA_INT=0x");
    uart.write_hex_u64(sta as u64);
    uart.write_line("");
    if !done || sta & vdpu381::STA_INT_DEC_RDY == 0 {
        return fail(uart, "rkvdec0: decode: no DEC_RDY (error/timeout/hang)");
    }

    // 9. Invalidate the output, then CRC the NV12 plane against the golden.
    crate::arch::aarch64::flush_data_cache_range(out, out + layout.nv12_size as usize);
    let nv12 = unsafe { core::slice::from_raw_parts(out as *const u8, layout.nv12_size as usize) };
    let crc = crate::kernel::crypto::crc32(nv12);
    uart.write(b"rkvdec0: decode NV12 crc=0x");
    uart.write_hex_u64(crc as u64);
    uart.write(b" (expect 0x");
    uart.write_hex_u64(GOLDEN_NV12_CRC as u64);
    uart.write_line(")");
    let pass = crc == GOLDEN_NV12_CRC;
    uart.write_line(if pass {
        "rkvdec0: decode: PASS - first HW-decoded frame!"
    } else {
        "rkvdec0: decode: CRC MISMATCH"
    });
    pass
}

/// Bring up RKVDEC0 (power + clocks + reset) and read its HW-ID. Returns
/// `Some(id)` if the core responds (id != 0xFFFFFFFF and product[31:16] != 0),
/// else `None`. Phase 0 only: no decode, no DMA, IOMMU untouched.
pub fn init() -> Option<u32> {
    unsafe {
        if !crate::drivers::cru_rk3588::power_on_pd_rkvdec0() {
            return None;
        }
        crate::drivers::cru_rk3588::reset_rkvdec0();
        // Domain confirmed up, so this MMIO read is safe (won't external-abort).
        let id = rd(regs::REG_HW_ID);
        if id == 0xFFFF_FFFF || (id >> 16) == 0 {
            return None;
        }
        Some(id)
    }
}
