pub const NPU_PARENT_GPLL: u32 = 0;
pub const NPU_PARENT_CPLL: u32 = 1;
pub const NPU_PARENT_AUPLL: u32 = 2;
pub const NPU_PARENT_NPLL: u32 = 3;
pub const NPU_PARENT_SPLL: u32 = 4;

pub const CPLL_RATE_HZ: u64 = 1_500_000_000;
pub const AUPLL_RATE_HZ: u64 = 786_431_952;
pub const NPLL_RATE_HZ: u64 = 850_000_000;
pub const SPLL_RATE_HZ: u64 = 702_000_000;

pub const NPU_PVTPLL_TABLE: [(u32, u32, u32); 8] = [
    (1000, 1, 12),
    (900, 1, 12),
    (800, 1, 12),
    (700, 1, 13),
    (600, 1, 17),
    (500, 1, 25),
    (400, 1, 38),
    (300, 1, 55),
];

pub fn npu_normal_parent_rate_hz(mux: u32, live_gpll_hz: u64) -> Option<u64> {
    match mux {
        NPU_PARENT_GPLL => Some(live_gpll_hz),
        NPU_PARENT_CPLL => Some(CPLL_RATE_HZ),
        NPU_PARENT_AUPLL => Some(AUPLL_RATE_HZ),
        NPU_PARENT_NPLL => Some(NPLL_RATE_HZ),
        NPU_PARENT_SPLL => Some(SPLL_RATE_HZ),
        _ => None,
    }
}

pub fn npu_pvtpll_table_entry(request_mhz: u32) -> Option<(u32, u32, u32)> {
    NPU_PVTPLL_TABLE
        .iter()
        .copied()
        .find(|(mhz, _, _)| *mhz <= request_mhz)
}

pub fn npu_should_preserve_selected_pvtpll(selected_mhz: u32, mux_is_pvtpll: bool) -> bool {
    mux_is_pvtpll && selected_mhz >= 300
}

pub fn npu_pvtpll_fallback_mhz(request_mhz: u32, live_gpll_hz: u64) -> (u32, u32, u32) {
    let target_hz = u64::from(request_mhz.max(1)) * 1_000_000;
    let div = live_gpll_hz.div_ceil(target_hz).clamp(1, 32) as u32;
    (
        NPU_PARENT_GPLL,
        div,
        (live_gpll_hz / u64::from(div) / 1_000_000) as u32,
    )
}
