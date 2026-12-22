//! RK3588 memory-bus priority (QoS) settings — pure leaf (2026-12-18).
//!
//! Every block that moves bytes to or from DRAM on the RK3588 (display,
//! GPU, NPU, RGA2 blitter, HDMI input) shares one LPDDR through the SoC
//! interconnect.  None has memory of its own, so nothing here ADDS
//! bandwidth: the interconnect only decides who waits while the bus is
//! contended.  This file holds what is known about those settings and the
//! rule for applying an operator's values around a local inference; the MMIO
//! is in `noc_qos_rk3588.rs`.
//!
//! Sources, and what each one covers:
//!  - RK3588 TRM Part 1, address map (p. 16): `INTERCONNECT` at
//!    `0xFDF3_0000`, 896 KiB.  The TRM gives NO register description for
//!    this block.
//!  - Mainline device tree (`assets/boards/*.dtb`, `rockchip,rk3588-qos`
//!    nodes, each 0x20 bytes): the per-master base addresses in [`MASTERS`]
//!    and which power domain holds each (`pm_qos` of the power-domain
//!    nodes).
//!  - Mainline `drivers/pmdomain/rockchip/pm-domains.c`: the five words it
//!    saves and restores per master (`QOS_PRIORITY` 0x08, `QOS_MODE` 0x0c,
//!    `QOS_BANDWIDTH` 0x10, `QOS_SATURATION` 0x14, `QOS_EXTCONTROL` 0x18).
//!    Linux never interprets them.
//!  - RK3588 TRM Part 1 §6.12 (p. 769): `NPU_GRF_NPU_WQOS_CON` at NPU GRF
//!    + 0x48, three bits of write QoS per NPU core, reset 0.  This one IS
//!    documented, so [`wqos_word`] encodes it.
//!
//! Because the field layout of the five interconnect words is in neither
//! document, this file does not decode or invent one: the console shows and
//! takes the raw words (`qos status`, `qos set`).  What a value does is
//! found on the board, by reading what the boot firmware left and measuring.
//!
//! Only masters in domains this kernel itself powers and clocks are listed:
//! reading a master whose domain is off does not fault, it stalls the bus
//! (the NPU core incident, `cru_rk3588::power_on_pd_npu_mask`).  There is no
//! entry for the CPU cores: the device tree has no QoS node for them, so
//! the CPU can only gain by another master being lowered.

/// Word offsets inside one master's 0x20-byte block (mainline
/// `pm-domains.c`; meaning of the bits not documented, see the file head).
pub const REG_PRIORITY: usize = 0x08;
pub const REG_MODE: usize = 0x0c;
pub const REG_BANDWIDTH: usize = 0x10;
pub const REG_SATURATION: usize = 0x14;
pub const REG_EXTCONTROL: usize = 0x18;

/// The five words in the order `qos status` prints them.
pub const WORDS: [usize; 5] = [
    REG_PRIORITY,
    REG_MODE,
    REG_BANDWIDTH,
    REG_SATURATION,
    REG_EXTCONTROL,
];

/// Power domain a master's settings live in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Domain {
    Gpu,
    /// RGA2 sits in `PD_VDPU`.
    Vdpu,
    NpuTop,
    Npu1,
    Npu2,
    /// HDMI input sits in `PD_VO1`.
    Vo1,
    Vop,
}

/// PMU words the up-check reads: `repair` = PMU 0x290 (1 = on), `pwr` =
/// PMU 0x180 `pwr_gate_sts` (1 = down).  Bits as already used by the
/// bring-up code in `cru_rk3588.rs` (mainline `rk3588_pm_domains`):
/// GPU `r_status` bit 1, VDPU bit 9, NPUTOP bit 2, NPU1 bit 3, NPU2 bit 4,
/// VO1 bit 18; `PD_VOP` has no repair bit and is read from `pwr` bit 17.
pub fn domain_up(d: Domain, repair: u32, pwr: u32) -> bool {
    match d {
        Domain::Gpu => repair & (1 << 1) != 0,
        Domain::Vdpu => repair & (1 << 9) != 0,
        Domain::NpuTop => repair & (1 << 2) != 0,
        // NPU1 / NPU2 sit under NPUTOP.
        Domain::Npu1 => repair & (1 << 2) != 0 && repair & (1 << 3) != 0,
        Domain::Npu2 => repair & (1 << 2) != 0 && repair & (1 << 4) != 0,
        Domain::Vo1 => repair & (1 << 18) != 0,
        Domain::Vop => pwr & (1 << 17) == 0,
    }
}

pub struct Master {
    pub name: &'static str,
    pub base: usize,
    pub domain: Domain,
}

const fn m(name: &'static str, base: usize, domain: Domain) -> Master {
    Master { name, base, domain }
}

/// Masters by device-tree label (without the `qos_` prefix) and address.
pub const MASTERS: [Master; 13] = [
    m("gpu_m0", 0xFDF3_5000, Domain::Gpu),
    m("gpu_m1", 0xFDF3_5200, Domain::Gpu),
    m("gpu_m2", 0xFDF3_5400, Domain::Gpu),
    m("gpu_m3", 0xFDF3_5600, Domain::Gpu),
    m("rga2_mro", 0xFDF6_6C00, Domain::Vdpu),
    m("rga2_mwo", 0xFDF6_6E00, Domain::Vdpu),
    m("npu1", 0xFDF7_0000, Domain::Npu1),
    m("npu2", 0xFDF7_1000, Domain::Npu2),
    m("npu0_mwr", 0xFDF7_2000, Domain::NpuTop),
    m("npu0_mro", 0xFDF7_2200, Domain::NpuTop),
    m("hdmirx", 0xFDF8_1200, Domain::Vo1),
    m("vop_m0", 0xFDF8_2000, Domain::Vop),
    m("vop_m1", 0xFDF8_2200, Domain::Vop),
];

pub const N: usize = MASTERS.len();

pub fn find(name: &str) -> Option<usize> {
    MASTERS.iter().position(|x| x.name == name)
}

/// The display's own read cannot wait: starved, it shows as a broken
/// picture, and the screen may be a patient monitor.  A write to one of its
/// masters needs the operator's typed `CONFIRM`.
pub fn needs_confirm(index: usize) -> bool {
    index < N && MASTERS[index].domain == Domain::Vop
}

/// `NPU_GRF_NPU_WQOS_CON` (TRM Part 1 p. 769): bits 2:0 core 0, 5:3 core 1,
/// 8:6 core 2, upper half = write enable per bit.  One level for all cores.
pub fn wqos_word(level: u8) -> Option<u32> {
    if level > 7 {
        return None;
    }
    let l = u32::from(level);
    Some((0x01ff << 16) | l | (l << 3) | (l << 6))
}

/// Per-core levels of a read `NPU_GRF_NPU_WQOS_CON` word.
pub fn wqos_levels(word: u32) -> [u8; 3] {
    [
        (word & 7) as u8,
        ((word >> 3) & 7) as u8,
        ((word >> 6) & 7) as u8,
    ]
}

/// Values held only while a local inference runs.
///
/// `enter` at the outermost inference writes each wanted priority word and
/// remembers what was there; `leave` at the end of that same inference puts
/// it back.  A master that cannot be read (domain off) is skipped, one whose
/// write did not read back is not remembered, and a master that went off in
/// between is skipped on the way back (its domain reset the word anyway).
pub struct Scope {
    depth: u32,
    saved: [Option<u32>; N],
    applied: u32,
}

impl Scope {
    pub const fn new() -> Self {
        Self {
            depth: 0,
            saved: [None; N],
            applied: 0,
        }
    }

    /// How many times a value was put in place for an inference.
    pub fn applied(&self) -> u32 {
        self.applied
    }

    pub fn held(&self, index: usize) -> bool {
        index < N && self.saved[index].is_some()
    }

    pub fn enter(
        &mut self,
        wanted: &[Option<u32>; N],
        mut read: impl FnMut(usize) -> Option<u32>,
        mut write: impl FnMut(usize, u32) -> bool,
    ) {
        self.depth = self.depth.saturating_add(1);
        if self.depth != 1 {
            return;
        }
        for i in 0..N {
            let Some(v) = wanted[i] else { continue };
            let Some(cur) = read(i) else { continue };
            if cur != v && write(i, v) {
                self.saved[i] = Some(cur);
                self.applied = self.applied.saturating_add(1);
            }
        }
    }

    pub fn leave(&mut self, mut write: impl FnMut(usize, u32) -> bool) {
        if self.depth == 0 {
            return;
        }
        self.depth -= 1;
        if self.depth != 0 {
            return;
        }
        for i in 0..N {
            if let Some(old) = self.saved[i].take() {
                let _ = write(i, old);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_matches_the_device_tree() {
        // Addresses inside the TRM's INTERCONNECT range, 0x20-byte blocks
        // that do not overlap, names unique.
        for (i, a) in MASTERS.iter().enumerate() {
            assert!(a.base >= 0xFDF3_0000 && a.base + 0x20 <= 0xFDF3_0000 + 896 * 1024);
            assert_eq!(find(a.name), Some(i));
            for b in &MASTERS[i + 1..] {
                assert!(a.base + 0x20 <= b.base, "{} / {}", a.name, b.name);
            }
        }
        assert_eq!(MASTERS[find("vop_m0").unwrap()].base, 0xFDF8_2000);
        assert_eq!(MASTERS[find("gpu_m0").unwrap()].base, 0xFDF3_5000);
        assert_eq!(MASTERS[find("rga2_mwo").unwrap()].base, 0xFDF6_6E00);
        assert_eq!(find("cpu"), None);
    }

    #[test]
    fn a_domain_that_is_off_is_never_read() {
        // Nothing on: only "pwr bit 17 clear" would say VOP is up.
        assert!(!domain_up(Domain::Gpu, 0, 1 << 17));
        assert!(!domain_up(Domain::Vop, 0, 1 << 17));
        assert!(domain_up(Domain::Vop, 0, 0));
        assert!(domain_up(Domain::Gpu, 1 << 1, 0));
        assert!(domain_up(Domain::Vdpu, 1 << 9, 0));
        assert!(domain_up(Domain::Vo1, 1 << 18, 0));
        // An NPU core without NPUTOP is not reachable.
        assert!(!domain_up(Domain::Npu1, 1 << 3, 0));
        assert!(domain_up(Domain::Npu1, (1 << 2) | (1 << 3), 0));
        assert!(!domain_up(Domain::Npu2, (1 << 2) | (1 << 3), 0));
        assert!(domain_up(Domain::Npu2, (1 << 2) | (1 << 4), 0));
    }

    #[test]
    fn only_the_display_needs_confirm() {
        for i in 0..N {
            assert_eq!(needs_confirm(i), MASTERS[i].name.starts_with("vop_"));
        }
        assert!(!needs_confirm(N));
    }

    #[test]
    fn npu_write_qos_word() {
        assert_eq!(wqos_word(8), None);
        assert_eq!(wqos_word(0), Some(0x01ff_0000));
        let w = wqos_word(5).unwrap();
        assert_eq!(w >> 16, 0x01ff);
        assert_eq!(wqos_levels(w), [5, 5, 5]);
        assert_eq!(wqos_levels(0b111_000_010), [2, 0, 7]);
    }

    #[test]
    fn values_are_held_for_the_outermost_inference_only() {
        let mut regs = [0x11u32; N];
        let gpu = find("gpu_m0").unwrap();
        let rga = find("rga2_mro").unwrap();
        let npu = find("npu1").unwrap();
        let mut wanted = [None; N];
        wanted[gpu] = Some(0x22);
        wanted[rga] = Some(0x11); // already there: nothing to do
        wanted[npu] = Some(0x33); // domain off: skipped
        let mut s = Scope::new();
        let mut writes = 0;

        let r = regs;
        s.enter(
            &wanted,
            |i| if i == npu { None } else { Some(r[i]) },
            |i, v| {
                regs[i] = v;
                writes += 1;
                true
            },
        );
        assert_eq!(regs[gpu], 0x22);
        assert_eq!(writes, 1);
        assert!(s.held(gpu) && !s.held(rga) && !s.held(npu));

        // A nested inference changes nothing, and its end restores nothing.
        s.enter(&wanted, |_| panic!("read"), |_, _| panic!("write"));
        s.leave(|_, _| panic!("write"));
        assert_eq!(regs[gpu], 0x22);

        s.leave(|i, v| {
            regs[i] = v;
            true
        });
        assert_eq!(regs, [0x11; N]);
        assert!(!s.held(gpu));
        assert_eq!(s.applied(), 1);
        // An end without a start is ignored.
        s.leave(|_, _| panic!("write"));
    }

    #[test]
    fn a_write_that_did_not_take_is_not_restored() {
        let mut wanted = [None; N];
        wanted[0] = Some(7);
        let mut s = Scope::new();
        s.enter(&wanted, |_| Some(1), |_, _| false);
        assert!(!s.held(0));
        s.leave(|_, _| panic!("write"));
    }
}
