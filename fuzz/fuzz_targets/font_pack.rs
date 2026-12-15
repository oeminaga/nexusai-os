#![no_main]

//! Fuzz the real `NXFP0001` font pack parser (2026-11-28).  A pack is
//! operator-addable data (`font install`), so any byte string may be
//! refused, but none may panic or read outside the slice — including every
//! lookup a draw would make on a pack that `parse` accepted.

use libfuzzer_sys::fuzz_target;

#[allow(dead_code)]
#[path = "../../src/kernel/font_pack.rs"]
mod font_pack;

fuzz_target!(|data: &[u8]| {
    // The raw bytes first (the length and CRC gates themselves)...
    exercise(data);
    // ...then with the length and CRC fields made right, so the fuzzer
    // reaches the table validation behind them instead of stalling on a
    // checksum it cannot guess (cov stayed at 20 edges without this).
    if data.len() >= 16 {
        let mut fixed = data.to_vec();
        let len = u32::try_from(fixed.len()).unwrap_or(u32::MAX);
        fixed[8..12].copy_from_slice(&len.to_le_bytes());
        fixed[12..16].copy_from_slice(&[0; 4]);
        let crc = font_pack::crc32c(&fixed);
        fixed[12..16].copy_from_slice(&crc.to_le_bytes());
        exercise(&fixed);
    }
});

fn exercise(data: &[u8]) {
    let Ok(pack) = font_pack::parse(data) else {
        return;
    };
    let _ = pack.family();
    let _ = pack.bold();
    for box_h in font_pack::BOX_HEIGHTS {
        let Some(strike) = pack.strike_for(usize::from(box_h)) else {
            continue;
        };
        let mut prev = 0u32;
        for cp in 0x20u32..0x180 {
            if let Some(g) = strike.glyph(cp) {
                let (w, h) = (usize::from(g.w), usize::from(g.h));
                let _ = g.alpha(0, 0);
                let _ = g.alpha(w.saturating_sub(1), 0);
                let _ = g.alpha(0, h.saturating_sub(1));
                let _ = g.alpha(w.saturating_sub(1), h.saturating_sub(1));
            }
            let _ = strike.kern(prev, cp);
            prev = cp;
        }
    }
}
