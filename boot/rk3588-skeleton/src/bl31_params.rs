//! TF-A v2 `bl_params` handoff builder. PURE: no `crate::` refs.
//! Source: TF-A include/export/common/bl_common_exp.h (param_header, entry_point_info,
//! bl_params, bl_params_node). Field offsets fixed by that ABI.

// Confirmed against TF-A v2.12.0: param_header_exp.h, ep_info_exp.h,
// tbbr_img_def_exp.h (on-silicon boot-loop fix 2026-06-19).
pub const PARAM_EP: u8 = 0x01; // param_header_exp.h: PARAM_EP U(0x01)
pub const PARAM_BL_PARAMS: u8 = 0x05; // param_header_exp.h: PARAM_BL_PARAMS U(0x05)
pub const VERSION_2: u8 = 0x02;
// ep_info_exp.h: EP_SECURE=0x0, EP_NON_SECURE=0x1 (attr bit0; mask EP_SECURITY_MASK=0x21)
pub const EP_NON_SECURE: u32 = 0x1;
// tbbr_img_def_exp.h: BL33_IMAGE_ID U(5) — BL31 scans the bl_params list for this
// image_id to find the next (BL33) image. Was 33 → BL31 found no BL33 → boot loop.
pub const BL33_IMAGE_ID: u32 = 5;

// SPSR_64(MODE_EL2, MODE_SP_ELX, DISABLE_ALL_EXCEPTIONS): M[3:0]=EL2h(0x9), DAIF=0x3C0.
const SPSR_EL2H_MASKED: u32 = 0x3C9;

// Layout sizes (bytes):
const BL_PARAMS_SIZE: usize = 16; // param_header(8) + head ptr(8)
const NODE_SIZE: usize = 32; // image_id(4)+pad(4) + image_info(8) + ep_info(8) + next(8)
const EP_SIZE: usize = 88; // param_header(8)+pc(8)+spsr(4)+pad(4)+args[8]u64(64)
pub const TOTAL_SIZE: usize = BL_PARAMS_SIZE + NODE_SIZE + EP_SIZE; // 136

fn wr_u32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn wr_u64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}
fn param_header(b: &mut [u8], o: usize, ptype: u8, attr: u32, size: u16) {
    b[o] = ptype;
    b[o + 1] = VERSION_2;
    b[o + 2..o + 4].copy_from_slice(&size.to_le_bytes());
    wr_u32(b, o + 4, attr);
}

/// Build the handoff in `buf`. The internal pointers are absolute and computed
/// from `buf.as_ptr()`, so the buffer MUST live at the address BL31 will read
/// (identity-mapped DRAM in the skeleton — true here, MMU off). Returns the
/// offset of the `bl_params` head (always 0) for loading into x0.
pub fn build(buf: &mut [u8], bl33_entry: u64, mpidr: u64) -> usize {
    for x in buf.iter_mut() {
        *x = 0;
    }
    let base = buf.as_ptr() as u64;
    let node_off = BL_PARAMS_SIZE; // 16
    let ep_off = BL_PARAMS_SIZE + NODE_SIZE; // 48

    // bl_params (offset 0)
    param_header(buf, 0, PARAM_BL_PARAMS, 0, BL_PARAMS_SIZE as u16);
    wr_u64(buf, 8, base + node_off as u64); // head -> node

    // bl_params_node (offset 16)
    wr_u32(buf, node_off, BL33_IMAGE_ID); // image_id
                                          // image_info ptr (node_off+8) = 0
    wr_u64(buf, node_off + 16, base + ep_off as u64); // ep_info -> ep
                                                      // next_params_info (node_off+24) = 0 (NULL)

    // entry_point_info (offset 48)
    param_header(buf, ep_off, PARAM_EP, EP_NON_SECURE, EP_SIZE as u16);
    wr_u64(buf, ep_off + 8, bl33_entry); // pc
    wr_u32(buf, ep_off + 16, SPSR_EL2H_MASKED); // spsr
                                                // pad (ep_off+20) = 0
    wr_u64(buf, ep_off + 24, mpidr & 0xffff); // args.arg0 -> x0 to kernel

    0
}
