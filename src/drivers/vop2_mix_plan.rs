//! Pure VOP2 overlay-routing planner: move ONE window onto (or off) a video
//! port without disturbing the layers the other video ports already own.
//!
//! 2026-12-16 (Orange Pi 5 Plus second HDMI output, BOARD-UNVERIFIED): HDMI
//! TX1 mirrors the console by scanning the SAME framebuffer through a second
//! window on VP1. A VOP2 window belongs to exactly one video port, and the
//! RK3588 layer mixer is ONE chain of 8 positions cut into consecutive spans
//! per video port (mainline `rockchip_vop2_reg.c` `rk3568_vop2_setup_layer_mixer`):
//!
//! * `OVL_LAYER_SEL` nibble `i` = the window (layer_sel_id) at chain position i;
//! * `OVL_PORT_SEL[15:0]` nibble `vp` = PORTn_MUX = the LAST chain position that
//!   VP `vp` owns (spans are consecutive VP0 → VP1 → VP2 → VP3); 8 = no layers;
//! * `OVL_PORT_SEL[31:16]` = per-window 2-bit SEL_PORT (which VP it feeds).
//!
//! Inserting a VP1 span therefore shifts every VP2/VP3 position by one. The
//! planner rebuilds the chain from the decoded spans so the live plane's VP
//! keeps its windows in order. Leftover positions are filled with the ids no
//! span uses, keeping LAYER_SEL a permutation like mainline does.
//!
//! Only the moved window's SEL_PORT field is written; every other SEL_PORT is
//! left exactly as found. No MMIO here: the glue is
//! `vop2_rk3588::hdmi1_clone_on/off`; host tests in `tests/kernel_unit_tests.rs`.

/// `PORTn_MUX` value meaning "this VP owns no layer".
pub const PORT_IDLE: u32 = 8;

/// `SEL_PORT` field shift (in `OVL_PORT_SEL`) of a window, by its RK3588 mainline
/// `layer_sel_id` (`rk3588_vop_win_data[]`): Cluster0..1 = 0..1, Esmart0..1 =
/// 2..3, Cluster2..3 = 4..5, Esmart2..3 = 6..7; `SEL_PORT` fields are laid out
/// Cluster0..3 at 16/18/20/22, Esmart0..3 at 24/26/28/30
/// (`RK3568_OVL_PORT_SEL__*`).
pub const fn sel_port_shift(layer_id: u32) -> u32 {
    match layer_id & 7 {
        0 => 16,
        1 => 18,
        4 => 20,
        5 => 22,
        2 => 24,
        3 => 26,
        6 => 28,
        _ => 30,
    }
}

/// Decoded chain spans: `(start, count)` per VP, in chain-position units.
pub fn vp_spans(port_sel: u32) -> [(u32, u32); 4] {
    let mut out = [(0u32, 0u32); 4];
    let mut ofs = 0u32;
    let mut vp = 0usize;
    while vp < 4 {
        let v = (port_sel >> (vp * 4)) & 0xf;
        if v < PORT_IDLE && v + 1 > ofs {
            out[vp] = (ofs, v + 1 - ofs);
            ofs = v + 1;
        } else {
            out[vp] = (ofs, 0);
        }
        vp += 1;
    }
    out
}

/// New `(layer_sel, port_sel)` with window `win` (its `layer_sel_id`, 0..7) moved
/// to be the ONLY layer of video port `target`, or removed from every span when
/// `target` is `None`. Returns `None` when `target` already owns another window
/// (we never steal a port that is in use) or `target > 3`.
pub fn plan_move(
    layer_sel: u32,
    port_sel: u32,
    win: u32,
    target: Option<u32>,
) -> Option<(u32, u32)> {
    let win = win & 7;
    let spans = vp_spans(port_sel);
    let mut lists = [[0u32; 8]; 4];
    let mut lens = [0usize; 4];
    let mut used = [false; 8];
    let mut vp = 0usize;
    while vp < 4 {
        let (start, count) = spans[vp];
        let mut i = 0u32;
        while i < count {
            let pos = start + i;
            if pos < 8 {
                let id = (layer_sel >> (pos * 4)) & 0xf;
                if id != win {
                    if lens[vp] < 8 {
                        lists[vp][lens[vp]] = id;
                        lens[vp] += 1;
                    }
                    if id < 8 {
                        used[id as usize] = true;
                    }
                }
            }
            i += 1;
        }
        vp += 1;
    }
    if let Some(t) = target {
        if t > 3 || lens[t as usize] != 0 {
            return None;
        }
        lists[t as usize][0] = win;
        lens[t as usize] = 1;
        used[win as usize] = true;
    }

    let mut ls = 0u32;
    let mut ps = port_sel & 0xffff_0000;
    let mut pos = 0u32;
    let mut vp = 0usize;
    while vp < 4 {
        let mut i = 0usize;
        while i < lens[vp] {
            if pos >= 8 {
                return None;
            }
            ls |= (lists[vp][i] & 0xf) << (pos * 4);
            pos += 1;
            i += 1;
        }
        let mux = if lens[vp] == 0 {
            if vp == 3 && pos >= 8 {
                // VP3 empty behind a full chain: keep what was there (7 = vendor
                // "terminate the cascade", written by set_mode /
                // setup_layer_mixer) — no position is left for it to claim.
                (port_sel >> 12) & 0xf
            } else {
                // Mainline writes 8 for every empty VP; a vendor-style 7 here
                // with a short chain would hand VP3 the tail position.
                PORT_IDLE
            }
        } else {
            pos - 1
        };
        ps |= (mux & 0xf) << (vp * 4);
        vp += 1;
    }
    // Fill the unused tail positions with the ids no span uses: first the ones
    // the old tail held (in order), then any still missing — LAYER_SEL stays a
    // permutation of 0..7.
    let mut tail = spans[3].0 + spans[3].1;
    while pos < 8 {
        let mut placed = false;
        while tail < 8 && !placed {
            let id = (layer_sel >> (tail * 4)) & 0xf;
            tail += 1;
            if id < 8 && !used[id as usize] {
                used[id as usize] = true;
                ls |= id << (pos * 4);
                placed = true;
            }
        }
        if !placed {
            let mut id = 0u32;
            while id < 8 && used[id as usize] {
                id += 1;
            }
            if id >= 8 {
                return None;
            }
            used[id as usize] = true;
            ls |= id << (pos * 4);
        }
        pos += 1;
    }
    if let Some(t) = target {
        let sh = sel_port_shift(win);
        ps &= !(0x3 << sh);
        ps |= (t & 0x3) << sh;
    }
    Some((ls, ps))
}
